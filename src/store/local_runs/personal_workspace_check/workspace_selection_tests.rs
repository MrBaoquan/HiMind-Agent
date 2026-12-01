use super::*;

use crate::{
    capability::service::CapabilityGateway,
    channels::{
        contracts::ChannelAction,
        credentials::ChannelSecretStore,
        local_identity,
        personal_text_dispatch::{is_workspace_command, parse_check_command, parse_index_command},
        presentation::{ReplyTextLimit, TextUnits},
        providers::weixin::{
            UpdateBatch, WeixinContextToken, WeixinItem, WeixinMessage, WEIXIN_TEXT_LIMIT,
        },
        weixin_intake::WeixinIntake,
        weixin_work,
    },
    store::{
        local_runs::{
            activate_weixin_for_notification_fixture,
            channel_records::{
                ChannelDeliveryIntent, ChannelDeliveryOutcome, ChannelDeliveryState,
                ChannelInboxRecord,
            },
            channel_work_queue::ChannelInboxOutcome,
            personal_mission_request_store::{
                read_personal_mission_request_on, PersonalInboxPurpose,
            },
            personal_mission_response::PersonalMissionResponses,
        },
        paths,
        types::LocalWorkerStatus,
    },
    workspace_registry::{RegistryProject, RegistryWorkspace},
    Options,
};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn workspace_commands_accept_unicode_whitespace_and_require_an_exact_grant() {
    let grant = format!("workspace-grant-{}", "a".repeat(32));
    assert_eq!(
        parse_check_command(&format!("\u{3000}/check\u{3000}{grant}")),
        Some(grant.as_str())
    );
    assert_eq!(
        parse_index_command(&format!("/index\u{a0}{grant}\u{3000}")),
        Some(grant.as_str())
    );
    for invalid in [
        "\u{3000}/check",
        "/check\u{3000}workspace-a",
        &format!("/check {grant}\u{3000}{grant}"),
        &format!("/check {}", grant.to_uppercase()),
    ] {
        assert!(is_workspace_command(invalid));
        assert_eq!(parse_check_command(invalid), None);
    }
    assert!(!is_workspace_command("/checklist"));
}

#[test]
fn weixin_explicit_workspace_selection_preserves_the_waiting_attempt() -> Outcome<()> {
    const CHILD: &str = "HIMIND_A04_WORKSPACE_SELECTION_FIXTURE";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        assert_eq!(paths::agent_home(), path);
        assert!(path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("himind-a04-")));
        return exercise_selection(&path);
    }
    let scratch = Scratch(std::env::temp_dir().join(format!(
        "himind-a04-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>(),
    )));
    fs::create_dir(&scratch.0)?;
    let child = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "store::local_runs::personal_workspace_check::workspace_selection_tests::weixin_explicit_workspace_selection_preserves_the_waiting_attempt",
            "--nocapture",
        ])
        .env(CHILD, &scratch.0)
        .env("HIMIND_AGENT_HOME", &scratch.0)
        .env("HIMIND_WORKSPACE_REGISTRY_FILE", scratch.0.join("registry.json"))
        .env_remove("DASHBOARD_API_BASE")
        .env_remove("HIMIND_DEVELOPMENT_AGENT_API_BASE")
        .env_remove("HIMIND_AGENT_ENROLLMENT_TOKEN")
        .env_remove("HIMIND_EXPERT_DEVELOPMENT_DIR")
        .output()?;
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("A04 workspace selection verified"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&child.stderr),
    );
    print!("{stdout}");
    Ok(())
}

fn exercise_selection(root: &Path) -> Outcome<()> {
    let a = root.join("workspace-a");
    let b = root.join("workspace-b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    fs::write(a.join("a-marker.txt"), b"fixture A only")?;
    fs::write(b.join("b-marker.txt"), b"fixture B only")?;
    let source_hashes = || -> Outcome<_> {
        Ok((
            Sha256::digest(fs::read(a.join("a-marker.txt"))?),
            Sha256::digest(fs::read(b.join("b-marker.txt"))?),
        ))
    };
    let source_before = source_hashes()?;
    assert_ne!(source_before.0, source_before.1);
    let registry = Registry {
        projects: vec![RegistryProject {
            id: "fixture-project".into(),
            ..Default::default()
        }],
        workspaces: [("workspace-a", &a), ("workspace-b", &b)]
            .into_iter()
            .map(|(id, path)| RegistryWorkspace {
                id: id.into(),
                project_id: "fixture-project".into(),
                path: path.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    fs::write(root.join("registry.json"), serde_json::to_vec(&registry)?)?;
    let owner = local_identity::get_or_create(root)?;
    let secrets = ChannelSecretStore::default();
    let ledger = LocalRunLedger::open_default()?;
    let missions = MissionStore::open_default()?;
    let workflows = WorkflowStore::open_default()?;
    let instance = activate_weixin_for_notification_fixture(&ledger, &owner, &secrets)?;
    let route = ledger
        .weixin_active_route(
            &instance.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            instance.generation,
            &secrets,
        )?
        .ok_or("fixture endpoint unavailable")?;
    assert!(route.endpoint.workspace_ref.is_none());
    assert!(
        ledger
            .set_weixin_respond_grant(
                &owner.installation_id,
                &owner.local_principal_id,
                &instance.instance_id,
                instance.generation,
                0,
                true,
                &secrets,
            )?
            .enabled
    );
    let at = now();
    let lease = ledger.acquire_channel_receiver(
        &instance.instance_id,
        instance.generation,
        "fixture-a04-worker",
        at,
        30,
    )?;
    let grant = |workspace_id| -> Outcome<_> {
        let draft = ledger.prepare_channel_workspace_grant(
            &owner,
            &route.endpoint,
            instance.generation,
            &registry,
            "fixture-project",
            workspace_id,
            WorkspaceOperationClass::ReadOnly,
            at,
            at + 600,
        )?;
        Ok((
            ledger.issue_confirmed_channel_workspace_grant(&owner, &registry, &draft, at)?,
            draft.canonical_root().to_owned(),
        ))
    };
    let (grant_a, root_a) = grant("workspace-a")?;
    let (grant_b, root_b) = grant("workspace-b")?;
    assert_ne!(grant_a.grant_id, grant_b.grant_id);
    assert_ne!(root_a, root_b);

    let gateway = CapabilityGateway::new(
        Options::from_env(),
        Arc::new(Mutex::new(LocalWorkerStatus::default())),
    );
    let providers = weixin_work::personal_provider_registry()?;
    let worker = weixin_work::WeixinWork::new(&ledger, &secrets, &gateway, &owner)?;
    let intake = WeixinIntake::new(&ledger, &secrets);
    let message = |id: &str, text, sender: &str, conversation| -> Outcome<WeixinMessage> {
        Ok(WeixinMessage {
            message_id: id.into(),
            sequence: None,
            from_user_id: sender.into(),
            to_user_id: Some(instance.external_account_id.clone()),
            session_id: conversation,
            create_time_ms: None,
            message_type: 1,
            items: vec![WeixinItem {
                item_type: 1,
                text: Some(text),
            }],
            context_token: Some(WeixinContextToken::new("fixture-a04-context".into())?),
        })
    };
    let commit = |id: &str, messages| -> Outcome<_> {
        let batch = UpdateBatch {
            next_cursor: Some(format!("cursor-{id}")),
            long_poll_timeout_ms: 35_000,
            messages,
        };
        intake
            .commit_active_batch(
                &instance,
                &lease,
                &intake.load_cursor(&instance)?,
                &route,
                batch,
                || at,
            )?
            .ok_or_else(|| "fixture inbox did not advance".into())
    };
    let accept = |id: &str, text: String| -> Outcome<ChannelInboxRecord> {
        assert_eq!(
            commit(
                id,
                vec![message(id, text, &route.endpoint.external_sender_id, None)?],
            )?
            .inserted,
            1
        );
        // The receiver normally processes inbound work before checking whether
        // the lease has enough headroom for a network send. This fixture uses
        // that path with a deliberately shorter send lease.
        assert!(worker.step(&lease, || at, || false)?);
        ledger
            .channel_inbox_record(&instance.instance_id, id)?
            .ok_or_else(|| "fixture source inbox unavailable".into())
    };
    let request = |event: &ChannelInboxRecord| -> Outcome<PersonalMissionRequest> {
        let db = ledger.connection()?;
        read_personal_mission_request_on(&db, &event.request_id)?
            .ok_or_else(|| "fixture request unavailable".into())
    };
    let assert_binding = |event: &ChannelInboxRecord,
                          request: &PersonalMissionRequest,
                          expected_root: &str|
     -> Outcome<MissionView> {
        assert_eq!(request.operation, WorkspaceOperationClass::ReadOnly);
        assert_eq!(
            ledger.personal_inbox_purpose(&event.request_id)?,
            Some(PersonalInboxPurpose::PersonalMission),
        );
        let admission = ledger
            .channel_admission(&event.request_id)?
            .ok_or("missing admission")?;
        assert_eq!(
            admission.managed_session_id,
            route.endpoint.managed_session_id
        );
        let intent = request.frozen_intent()?.ok_or("missing frozen intent")?;
        assert_eq!(intent.workspace.root, expected_root);
        assert!(intent.workspace.write_scope.is_empty());
        assert!(intent.source_message_refs.is_empty() && intent.context_summary.is_empty());
        let mission = missions.get(request.mission_id.as_deref().ok_or("missing Mission")?)?;
        assert_eq!(mission.workspace, intent.workspace);
        Ok(mission)
    };

    let inbox_a = accept(
        "workspace-a-check",
        format!("/check\u{3000}{}", grant_a.grant_id),
    )?;
    let request_a = request(&inbox_a)?;
    assert_eq!(request_a.grant, grant_a);
    let mission_a = assert_binding(&inbox_a, &request_a, &root_a)?;
    assert_eq!(mission_a.status, MissionStatus::AwaitingConfirmation);
    let id = &mission_a.mission_id;
    missions.confirm_plan_from_desktop_with_store(
        &workflows,
        id,
        &mission_a.plan_sha256,
        &[TASK_ID.into()],
        &[],
        &[],
        &[],
        "desktop",
    )?;
    let runner = WorkflowRunner::with_ledger(ledger.clone());
    let dispatch = |start| {
        dispatch_with(
            &runner, &ledger, &missions, &workflows, &owner, &registry, id, start,
        )
    };
    assert_eq!(dispatch(true)?["run_status"], "waiting");
    let original = missions.get(id)?.tasks[0].attempt_run_id.clone();
    assert!(!original.is_empty());
    let responses = PersonalMissionResponses {
        ledger: &ledger,
        missions: &missions,
        owner: &owner,
        workspaces: &registry,
    };
    let question = responses.register(&request_a.request_id, TASK_ID, at)?;

    let inbox_b = accept(
        "workspace-b-index",
        format!("/index\u{a0}{}", grant_b.grant_id),
    )?;
    let request_b = request(&inbox_b)?;
    assert_eq!(request_b.grant, grant_b);
    let mission_b = assert_binding(&inbox_b, &request_b, &root_b)?;
    assert_ne!(&mission_b.mission_id, id);
    assert_eq!(mission_b.status, MissionStatus::AwaitingConfirmation);
    assert!(mission_b
        .tasks
        .iter()
        .all(|task| task.attempt_run_id.is_empty()));
    assert_eq!(
        ledger
            .queue_personal_mission_event(
                &providers,
                &lease,
                &inbox_a.event.external_event_id,
                &owner,
                &registry,
                &grant_b,
                WorkspaceOperationClass::ReadOnly,
                at,
            )
            .unwrap_err()
            .to_string(),
        "PERSONAL_MISSION_REQUEST_CONFLICT",
    );
    let run_count = ledger.list_runs(10)?.len();
    let unknown = format!("workspace-grant-{}", "f".repeat(32));
    assert_ne!(grant_a.grant_id, unknown);
    assert_ne!(grant_b.grant_id, unknown);
    let invalid = [
        "/check".to_owned(),
        "/index".to_owned(),
        "/check\u{3000}workspace-a".to_owned(),
        format!("/index {}\u{3000}{}", grant_a.grant_id, grant_b.grant_id),
        format!("/check {unknown}"),
        format!("/index\u{a0}{unknown}"),
        format!("/develop\u{3000}{}", grant_a.grant_id),
    ];
    let invalid_count = invalid.len();
    let missing_objective_id = format!("workspace-invalid-{}", invalid_count - 1);
    for (index, text) in invalid.into_iter().enumerate() {
        let inbox = accept(&format!("workspace-invalid-{index}"), text)?;
        assert_eq!(
            ledger.channel_inbox_outcome(&lease, at, &inbox.event.external_event_id)?,
            Some(ChannelInboxOutcome::Completed),
        );
        assert_eq!(
            ledger.personal_inbox_purpose(&inbox.request_id)?,
            Some(PersonalInboxPurpose::MissionQuery),
        );
        assert_eq!(
            ledger
                .channel_admission(&inbox.request_id)?
                .ok_or("missing refusal admission")?
                .action,
            ChannelAction::Query,
        );
        assert!(
            read_personal_mission_request_on(&ledger.connection()?, &inbox.request_id)?.is_none()
        );
    }
    let blocked = commit(
        "blocked",
        vec![
            message("wrong-sender", "/check".into(), "unpaired@fixture", None)?,
            message(
                "wrong-conversation",
                "/index".into(),
                &route.endpoint.external_sender_id,
                Some("other-conversation".into()),
            )?,
        ],
    )?;
    assert_eq!(blocked.inserted, 0);
    assert_eq!(blocked.skipped, 2);
    assert!(!worker.step(&lease, || at, || false)?);
    for id in ["wrong-sender", "wrong-conversation"] {
        assert!(ledger
            .channel_inbox_record(&instance.instance_id, id)?
            .is_none());
    }
    let notices = ledger
        .pending_channel_outbox(&lease, at, 32)?
        .into_iter()
        .filter(|r| r.intent.delivery_id.starts_with("imworkspace-"))
        .collect::<Vec<_>>();
    assert_eq!(notices.len(), invalid_count);
    for notice in notices {
        assert!(notice
            .intent
            .source_event_id
            .starts_with("workspace-invalid-"));
        assert_eq!(
            notice.intent.target.external_recipient_id,
            route.endpoint.external_sender_id
        );
        assert_eq!(
            notice.intent.target.external_conversation_id,
            route.endpoint.external_conversation_id
        );
        let expected = if notice.intent.source_event_id == missing_objective_id {
            "开发命令缺少任务描述。请在原命令后加一个空格和任务描述，然后整条重新发送。"
        } else {
            "请在 HiMind 桌面的个人消息设置中选择已授权目录，复制对应命令后重新发送。"
        };
        assert_eq!(notice.intent.text, expected);
        assert!(notice.intent.attachment_handles.is_empty());
    }

    let legacy_id = "old-develop-usage";
    assert_eq!(
        commit(
            legacy_id,
            vec![message(
                legacy_id,
                format!("/develop {}", grant_a.grant_id),
                &route.endpoint.external_sender_id,
                None,
            )?],
        )?
        .inserted,
        1
    );
    let legacy_inbox = ledger
        .channel_inbox_record(&instance.instance_id, legacy_id)?
        .ok_or("legacy inbox unavailable")?;
    let admission = ledger.admit_personal_mission_query_event(&providers, &lease, legacy_id, at)?;
    let bytes = serde_json::to_vec(&(&legacy_inbox.request_id, 0u32, &admission.reply_target))?;
    let delivery_id = format!("imworkspace-{:x}", Sha256::digest(bytes));
    let legacy = ChannelDeliveryIntent {
        delivery_id: delivery_id.clone(),
        client_message_id: delivery_id.clone(),
        source_event_id: legacy_id.into(),
        part_index: 0,
        instance_generation: instance.generation,
        target: admission.reply_target,
        text: "请在 HiMind 桌面的个人消息设置中选择已授权目录，复制对应命令后重新发送。".into(),
        attachment_handles: Vec::new(),
        sealed_context_handle: legacy_inbox.reply_context_handle,
    };
    assert!(ledger.reserve_channel_delivery(&legacy)?.0);
    assert!(worker.step(&lease, || at, || false)?);
    assert_eq!(
        ledger.channel_inbox_outcome(&lease, at, legacy_id)?,
        Some(ChannelInboxOutcome::Completed),
    );
    let sending = ledger.begin_personal_mission_delivery(
        &lease,
        &delivery_id,
        0,
        &owner,
        &registry,
        &providers,
        ReplyTextLimit {
            max_units: WEIXIN_TEXT_LIMIT,
            units: TextUnits::Utf16,
        },
        at,
    )?;
    assert_eq!(sending.state, ChannelDeliveryState::Sending);
    assert_eq!(sending.intent, legacy);
    ledger.finish_channel_delivery(
        &delivery_id,
        sending.attempts,
        &ChannelDeliveryOutcome::Unknown {
            code: "WEIXIN_SEND_MISSING_STATUS".into(),
        },
        at,
    )?;
    assert_eq!(missions.list(10)?.len(), 2);
    assert_eq!(ledger.list_runs(10)?.len(), run_count);
    assert_eq!(request(&inbox_a)?.grant, grant_a);
    let still_waiting = missions.get(id)?;
    assert_eq!(still_waiting.workspace.root, root_a);
    assert_eq!(still_waiting.tasks[0].attempt_run_id, original);
    assert_eq!(
        ledger
            .get_run(&original)?
            .ok_or("missing original run")?
            .status,
        LocalRunStatus::Waiting
    );
    assert_eq!(
        responses.register(&request_a.request_id, TASK_ID, at)?,
        question
    );
    let answer = accept("workspace-a-answer", format!("/answer {question} 确认"))?;
    assert_eq!(
        ledger.channel_inbox_outcome(&lease, at, &answer.event.external_event_id)?,
        Some(ChannelInboxOutcome::Completed),
    );
    assert_eq!(dispatch(false)?["run_id"], original);
    assert_eq!(dispatch(false)?["passed"], true);
    let finished = missions.get(id)?;
    assert_eq!(finished.tasks[0].attempt_run_id, original);
    assert_eq!(finished.tasks[0].status, TaskStatus::Completed);
    assert_eq!(finished.workspace.root, root_a);
    assert_eq!(missions.get(&mission_b.mission_id)?.workspace.root, root_b);
    assert_eq!(source_hashes()?, source_before);
    println!("A04 workspace selection verified");
    Ok(())
}
