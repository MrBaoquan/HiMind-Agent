use super::*;
use crate::runtime::codex_candidate::sparse_edits::{ApprovedFile, DiskState};
use crate::store::local_runs::{
    mission_proposals::{
        tests::{start_codex_sender_fixture, start_codex_sender_fixture_with_scope},
        MissionProposalAdmission,
    },
    LocalRunLedger,
};
use std::path::{Path, PathBuf};

const INPUT: &str = "Synthetic isolated proposal input.\n";
const ANSWER: &str = r#"{"ack":"R56"}"#;
// The live fixture deadline includes durable SQLite setup after Node starts.
// Slow Windows test volumes can otherwise consume the entire sending window.
const LIVE_FIXTURE_TIMEOUT: Duration = Duration::from_secs(60);

#[test]
fn inbox_slow_consumer_keeps_a_burst_and_terminal_without_blocking_the_reader() {
    let (writer, inbox) = notification_inbox();
    let budget = Arc::clone(&inbox.budget);
    let (finished, completion) = mpsc::channel();
    let producer = std::thread::spawn(move || {
        let result = (|| {
            for index in 0..256 {
                let event = json!({"method":"item/agentMessage/delta","index":index,"delta":""});
                let bytes = writer.frame_bytes(&event)?;
                writer.push(event, bytes)?;
            }
            let terminal = json!({"method":"turn/completed","index":256});
            let bytes = writer.frame_bytes(&terminal)?;
            writer.push(terminal, bytes)
        })();
        finished.send(result).unwrap();
    });
    // Deliberately consume nothing until the producer has sent more than the
    // former 64-frame queue. A blocking bounded send cannot pass this gate.
    assert_eq!(completion.recv_timeout(Duration::from_secs(2)), Ok(Ok(())));
    assert!(budget.queued_bytes.load(Ordering::Acquire) > 0);
    for index in 0..=256 {
        let event = inbox.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(event["index"], index);
        assert_eq!(
            event["method"],
            if index == 256 {
                "turn/completed"
            } else {
                "item/agentMessage/delta"
            }
        );
    }
    assert_eq!(budget.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(budget.received_frames.load(Ordering::Acquire), 257);
    assert_eq!(inbox.check(), Ok(()));
    producer.join().unwrap();
}

#[test]
fn inbox_cumulative_frame_budget_cannot_be_reset_by_draining() {
    let (writer, inbox) = notification_inbox();
    let event = json!({"method":"synthetic"});
    let bytes = writer.frame_bytes(&event).unwrap();
    for _ in 0..MAX_INGRESS_FRAMES {
        writer.push(event.clone(), bytes).unwrap();
        assert_eq!(inbox.try_recv().unwrap(), event);
        assert_eq!(inbox.budget.queued_bytes.load(Ordering::Acquire), 0);
    }
    let code = InboxRejection::FrameBudget.code();
    assert_eq!(writer.push(event.clone(), bytes), Err(code));
    assert_eq!(writer.push(event, bytes), Err(code));
    assert_eq!(inbox.check(), Err(code));
    assert_eq!(inbox.budget.queued_bytes.load(Ordering::Acquire), 0);
}

#[test]
fn inbox_queued_byte_budget_refuses_without_dropping_accepted_frames() {
    let (writer, inbox) = notification_inbox();
    let event = json!({"payload":"x".repeat(64 * 1024)});
    let bytes = writer.frame_bytes(&event).unwrap();
    let accepted = MAX_QUEUED_BYTES / bytes;
    assert!(accepted > MAX_PENDING);
    for _ in 0..accepted {
        writer.push(event.clone(), bytes).unwrap();
    }
    assert_eq!(
        inbox.budget.queued_bytes.load(Ordering::Acquire),
        accepted * bytes
    );
    let code = InboxRejection::ByteBudget.code();
    assert_eq!(writer.push(event.clone(), bytes), Err(code));
    assert_eq!(inbox.check(), Err(code));
    for _ in 0..accepted {
        assert_eq!(inbox.try_recv().unwrap(), event);
    }
    assert_eq!(inbox.budget.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(inbox.try_recv(), Err(mpsc::TryRecvError::Empty));
}

#[test]
fn inbox_preserves_the_original_per_frame_limit() {
    let (writer, inbox) = notification_inbox();
    let exact = json!("x".repeat(MAX_FRAME_BYTES - 2));
    let bytes = writer.frame_bytes(&exact).unwrap();
    assert_eq!(bytes, MAX_FRAME_BYTES);
    writer.push(exact.clone(), bytes).unwrap();
    assert_eq!(inbox.try_recv().unwrap(), exact);
    assert_eq!(inbox.budget.queued_bytes.load(Ordering::Acquire), 0);
    let code = InboxRejection::FrameTooLarge.code();
    assert_eq!(
        writer.frame_bytes(&json!("x".repeat(MAX_FRAME_BYTES - 1))),
        Err(code)
    );
    assert_eq!(inbox.check(), Err(code));
    assert_eq!(inbox.budget.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(inbox.budget.received_frames.load(Ordering::Acquire), 1);
}

#[test]
fn inbox_receiver_drop_releases_queued_and_unsent_byte_charges() {
    let (writer, inbox) = notification_inbox();
    let budget = Arc::clone(&inbox.budget);
    let event = json!({"method":"synthetic"});
    let bytes = writer.frame_bytes(&event).unwrap();
    for _ in 0..3 {
        writer.push(event.clone(), bytes).unwrap();
    }
    assert_eq!(budget.queued_bytes.load(Ordering::Acquire), 3 * bytes);
    drop(inbox);
    assert_eq!(budget.queued_bytes.load(Ordering::Acquire), 0);
    let code = InboxRejection::ReceiverDisconnected.code();
    assert_eq!(writer.push(event, bytes), Err(code));
    assert_eq!(budget.failure(), Some(code));
    assert_eq!(budget.queued_bytes.load(Ordering::Acquire), 0);
}

#[test]
fn inbox_transport_does_not_qualify_an_illegal_live_event() {
    let (writer, inbox) = notification_inbox();
    let event = json!({"method":"item/started","params":{"threadId":"thread","turnId":"turn",
        "item":{"id":"tool","type":"commandExecution"}}});
    let bytes = writer.frame_bytes(&event).unwrap();
    writer.push(event, bytes).unwrap();
    let mut live = LiveItems {
        turn_started: true,
        ..Default::default()
    };
    assert!(matches!(
        live.accept(&inbox.try_recv().unwrap(), "thread", "turn"),
        Err(EVENT)
    ));
    assert!(live.active.is_empty());
    assert!(live.completed.is_empty());
}

#[test]
fn thread_read_state_is_advisory_and_never_completes_or_changes_the_owned_turn() {
    for state in [
        json!({"revision":"opaque"}),
        json!({"revision":"","firstUnread":null}),
        json!({"revision":"opaque","firstUnread":{"type":"threadStart"}}),
        json!({"revision":"opaque","firstUnread":{"type":"turn","turnId":"turn"},"status":"completed"}),
    ] {
        let event = json!({"method":"thread/readState/changed","params":{"threadId":"thread","readState":state}});
        assert!(LiveItems::default()
            .accept(&event, "thread", "turn")
            .is_err());
        let mut live = LiveItems {
            turn_started: true,
            ..Default::default()
        };
        live.active.insert("agent".into(), "agentMessage".into());
        let active = live.active.clone();
        assert!(matches!(
            live.accept(&event, "thread", "turn"),
            Ok(Effect::Continue)
        ));
        assert!(live.turn_started);
        assert_eq!(live.active, active);
        assert!(live.completed.is_empty());
    }
    let valid = json!({"method":"thread/readState/changed","params":{"threadId":"thread","readState":{"revision":"opaque","firstUnread":null}}});
    for mode in [
        "thread",
        "state",
        "revision",
        "revision_type",
        "position",
        "foreign_turn",
        "id",
        "result",
        "error",
        "jsonrpc",
        "oversized",
        "method",
    ] {
        let mut invalid = valid.clone();
        match mode {
            "thread" => invalid["params"]["threadId"] = json!("foreign"),
            "state" => invalid["params"]["readState"] = Value::Null,
            "revision" => {
                invalid["params"]["readState"]
                    .as_object_mut()
                    .unwrap()
                    .remove("revision");
            }
            "revision_type" => invalid["params"]["readState"]["revision"] = json!(17),
            "position" => invalid["params"]["readState"]["firstUnread"] = json!({"type":"future"}),
            "foreign_turn" => {
                invalid["params"]["readState"]["firstUnread"] =
                    json!({"type":"turn","turnId":"foreign"})
            }
            "id" => invalid["id"] = json!(1),
            "result" => invalid["result"] = json!({}),
            "error" => invalid["error"] = Value::Null,
            "jsonrpc" => invalid["jsonrpc"] = json!("1.0"),
            "oversized" => {
                invalid["params"]["readState"]["revision"] = json!("x".repeat(MAX_FRAME_BYTES))
            }
            "method" => invalid["method"] = json!("thread/futureReadState"),
            _ => unreachable!(),
        }
        let mut live = LiveItems {
            turn_started: true,
            ..Default::default()
        };
        assert!(live.accept(&invalid, "thread", "turn").is_err(), "{mode}");
        assert!(live.active.is_empty());
        assert!(live.completed.is_empty());
    }
}

#[test]
fn moderation_metadata_is_advisory_for_only_the_started_owned_turn() {
    for metadata in [
        Value::Null,
        json!(true),
        json!(17),
        json!("opaque"),
        json!([]),
        json!({"status":"completed","allowTools":true,"passed":true}),
    ] {
        let mut live = LiveItems::default();
        assert!(matches!(live.accept(&json!({"method":"turn/started","params":{"threadId":"thread","turn":{"id":"turn","status":"inProgress"}}}), "thread", "turn"), Ok(Effect::Continue)));
        live.active.insert("reasoning-1".into(), "reasoning".into());
        let active = live.active.clone();
        let before = live.completed.clone();
        assert!(matches!(live.accept(&json!({"method":"turn/moderationMetadata","params":{"threadId":"thread","turnId":"turn","metadata":metadata}}), "thread", "turn"), Ok(Effect::Continue)));
        assert!(live.turn_started);
        assert_eq!(live.active, active);
        assert_eq!(live.completed, before);
    }
    let valid = json!({"method":"turn/moderationMetadata","params":{"threadId":"thread","turnId":"turn","metadata":null}});
    assert!(LiveItems::default()
        .accept(&valid, "thread", "turn")
        .is_err());
    for mode in [
        "thread",
        "turn",
        "missing",
        "id",
        "result",
        "error",
        "jsonrpc",
        "oversized",
        "method",
    ] {
        let mut invalid = valid.clone();
        match mode {
            "thread" => invalid["params"]["threadId"] = json!("foreign"),
            "turn" => invalid["params"]["turnId"] = json!("foreign"),
            "missing" => {
                invalid["params"]
                    .as_object_mut()
                    .unwrap()
                    .remove("metadata");
            }
            "id" => invalid["id"] = json!(1),
            "result" => invalid["result"] = json!({}),
            "error" => invalid["error"] = json!(null),
            "jsonrpc" => invalid["jsonrpc"] = json!("1.0"),
            "oversized" => invalid["params"]["metadata"] = json!("x".repeat(MAX_FRAME_BYTES)),
            "method" => invalid["method"] = json!("turn/futureMetadata"),
            _ => unreachable!(),
        }
        let mut live = LiveItems {
            turn_started: true,
            ..Default::default()
        };
        assert!(live.accept(&invalid, "thread", "turn").is_err(), "{mode}");
        assert!(live.active.is_empty());
        assert!(live.completed.is_empty());
    }
}

#[test]
fn moderation_metadata_preserves_one_send_final_answer_and_sealed_usage() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &fixture.0,
        &mut fixture.command("moderation"),
        &ledger,
        "fixture",
        |thread, permit, run, step| {
            let proposal = thread
                .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(proposal.answer, ANSWER);
            let saved = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                saved.observation.accepted_turn_id.as_deref(),
                Some(proposal.turn_id.as_str())
            );
            let usage = saved.usage.unwrap();
            assert_eq!(usage.totals.total_tokens, 13);
            assert_eq!(
                usage.proposal_sha256,
                format!(
                    "{:x}",
                    <sha2::Sha256 as sha2::Digest>::digest(ANSWER.as_bytes())
                )
            );
            assert!(saved.frozen_sparse.is_none());
        },
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|method| method.as_str() == "turn/start")
            .count(),
        1
    );
}

#[test]
fn native_environment_metadata_requires_an_explicit_empty_array() {
    assert!(has_empty_execution_environments(
        &json!({"thread":{"environments":[]}})
    ));
    for response in [
        json!({}),
        json!({"thread":{}}),
        json!({"thread":{"environments":null}}),
        json!({"thread":{"environments":[{"id":"remote"}]}}),
        json!({"thread":{"environments":{}}}),
    ] {
        assert!(!has_empty_execution_environments(&response));
    }
}

#[test]
fn native_environment_selection_and_live_drift_cannot_reach_a_turn() {
    for mode in [
        "environment_start_missing",
        "environment_start_null",
        "environment_start_nonempty",
    ] {
        let fixture = Fixture::new();
        assert!(ProposalThread::prepare(
            &mut fixture.command(mode),
            AttestedLaunch {
                workspace: fixture.0.to_str().unwrap(),
                instance_id: "fixture",
                native_provider: "fixture",
                model: "gpt-6.1-sol"
            },
            Duration::from_secs(10)
        )
        .is_err());
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
    for mode in [
        "environment_read_missing",
        "environment_read_null",
        "environment_read_nonempty",
    ] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        with_launch(
            &fixture.0,
            &mut fixture.command(mode),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                let before = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap()
                    .observation;
                assert_eq!(
                    thread
                        .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                        .err(),
                    Some(SendFailure::NotSent(
                        "CODEX_PROPOSAL_ENVIRONMENTS_UNVERIFIED"
                    ))
                );
                assert_eq!(
                    ledger
                        .mission_proposal_readback(run, step, 1)
                        .unwrap()
                        .unwrap()
                        .observation,
                    before
                );
            },
        );
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
fn native_skill_mention_gate_preserves_javascript_templates() {
    for input in [
        "$skill",
        "$9",
        "$_x",
        "$-x",
        "$:x",
        "$PATH",
        "[$skill](skill://x)",
        "\\$skill",
        "```ts\n$skill\n```",
        r#"{"source":"$skill"}"#,
    ] {
        assert!(has_native_skill_mention_candidate(input), "{input}");
    }
    for input in [
        "${template}",
        "`value ${state.name}`",
        "$中文",
        "$ foo",
        "$\nname",
        "$",
        "＄skill",
        "SKILL.md",
    ] {
        assert!(!has_native_skill_mention_candidate(input), "{input}");
    }
}

#[test]
fn native_skill_input_is_not_sent_and_original_reservation_survives_reopen() {
    for input in [
        "$skill",
        "[$skill](C:/skills/SKILL.md)",
        "\\$skill",
        r#"{"source":"$skill"}"#,
    ] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let mut saved = None;
        with_launch_input(
            &fixture.0,
            &mut fixture.command("early"),
            &ledger,
            "fixture",
            input,
            |thread, permit, run, step| {
                let before = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    thread
                        .send(permit, input, &json!({"type":"object"}), &|| false)
                        .err(),
                    Some(SendFailure::NotSent("CODEX_PROPOSAL_NATIVE_SKILL_MENTION"))
                );
                let after = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert_eq!(after.observation, before.observation);
                assert_eq!(after.binding.input_sha256, before.binding.input_sha256);
                assert!(after.observation.accepted_turn_id.is_none());
                assert!(after.usage.is_none());
                saved = Some((run.to_owned(), step.to_owned(), before.binding.input_sha256));
            },
        );
        drop(ledger);
        let (run, step, input_sha) = saved.unwrap();
        let reopened = fixture
            .ledger()
            .mission_proposal_readback(&run, &step, 1)
            .unwrap()
            .unwrap();
        assert_eq!(reopened.binding.input_sha256, input_sha);
        assert!(reopened.observation.accepted_turn_id.is_none());
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
fn source_template_interpolation_keeps_exact_input_authorization_and_sends_once() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    let input = r#"{"source":"const label = `Building ${state.name}`;"}"#;
    with_launch_input(
        &fixture.0,
        &mut fixture.command("template"),
        &ledger,
        "fixture",
        input,
        |thread, permit, _, _| {
            assert!(thread
                .send(permit, input, &json!({"type":"object"}), &|| false)
                .is_ok());
        },
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|method| *method == "turn/start")
            .count(),
        1
    );
}

#[test]
fn proposal_skill_sources_require_false_values_and_session_owned_origins() {
    for key in policy::SKILL_DENIAL_SETTINGS {
        for kind in ["skill_origin", "skill_value"] {
            let fixture = Fixture::new();
            let result = ProposalThread::prepare(
                &mut fixture.command(&format!("{kind}:{key}")),
                AttestedLaunch {
                    workspace: fixture.0.to_str().unwrap(),
                    instance_id: "fixture",
                    native_provider: "fixture",
                    model: "gpt-6.1-sol",
                },
                Duration::from_secs(10),
            );
            assert!(result.is_err(), "{kind}:{key}");
            assert!(!fixture
                .methods()
                .iter()
                .any(|method| method == "thread/start"));
        }
    }
}

#[test]
fn proposal_skill_source_drift_never_consumes_the_send_boundary() {
    for key in policy::SKILL_DENIAL_SETTINGS {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        with_launch(
            &fixture.0,
            &mut fixture.command(&format!("skill_value_drift:{key}")),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                let before = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap()
                    .observation;
                assert!(matches!(
                    thread.send(permit, INPUT, &json!({"type":"object"}), &|| false),
                    Err(SendFailure::NotSent(_))
                ));
                assert_eq!(
                    ledger
                        .mission_proposal_readback(run, step, 1)
                        .unwrap()
                        .unwrap()
                        .observation,
                    before
                );
            },
        );
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
fn native_skill_probe_projection_requires_all_explicit_denials() {
    use crate::runtime::codex_candidate as candidate;
    let origins: Value = policy::SKILL_DENIAL_SETTINGS
        .iter()
        .map(|key| {
            (
                (*key).to_owned(),
                json!({"name":{"type":"sessionFlags"},"version":"fixture"}),
            )
        })
        .collect::<serde_json::Map<String, Value>>()
        .into();
    let check = |config: Value, origins: Value| {
        let probe = candidate::ProbedConfig {
            config: serde_json::from_value(config).unwrap(),
            origins: serde_json::from_value(origins).unwrap(),
            warnings: Vec::new(),
        };
        policy::verify_skill_probe(&probe)
    };
    assert!(check(fixture_config(), origins.clone()).is_ok());
    for key in policy::SKILL_DENIAL_SETTINGS {
        let path = format!("/{}", key.replace('.', "/"));
        let mut config = fixture_config();
        *config.pointer_mut(&path).unwrap() = json!(true);
        assert!(check(config, origins.clone()).is_err(), "{key}");
        let mut bad_origins = origins.clone();
        bad_origins[*key]["name"]["type"] = json!("user");
        assert!(check(fixture_config(), bad_origins).is_err(), "{key}");
    }
}

fn configuration_warning() -> Value {
    let summary = format!("{}\n  user (C:/fixture/config.toml): `disable_response_storage` is ignored.\n  user (C:/fixture/config.toml): `preferred_auth_method` is ignored.", crate::runtime::codex_candidate::LEGACY_WARNING_HEADER);
    json!({"method":"configWarning","params":{"summary":summary,"details":null}})
}

#[test]
fn strict_configuration_notices_cannot_grant_compatibility_or_recover_after_rejection() {
    for notice in [
        configuration_warning(),
        json!({"method":"warning","params":{"message":"fixture warning"}}),
        json!({"method":"deprecationNotice","params":{"message":"fixture deprecation"}}),
    ] {
        let notices = qualification::Notices::new(None);
        let metadata = json!({"method":"remoteControl/status/changed","params":{}});
        assert_eq!(notices.observe(&metadata), Ok(true));
        let ordinary = json!({"method":"thread/started","params":{"thread":{"id":"thread"}}});
        assert_eq!(notices.observe(&ordinary), Ok(false));
        assert!(notices.observe(&notice).is_err());
        assert!(notices.check().is_err());
        assert!(notices.observe(&metadata).is_err());
        assert!(notices.observe(&ordinary).is_err());
        let mut started = false;
        assert!(startup(&notice, "thread", &mut started).is_err());
        assert!(!started);
        assert!(LiveItems::default()
            .accept(&notice, "thread", "turn")
            .is_err());
    }
}

#[test]
fn strict_configuration_notices_reject_envelopes_and_unknown_warning_text() {
    let notice = configuration_warning();
    for key in ["id", "result", "error"] {
        let mut invalid = notice.clone();
        invalid[key] = json!(1);
        let notices = qualification::Notices::new(None);
        assert!(notices.observe(&invalid).is_err());
        assert!(notices.check().is_err());
    }
    let mut invalid = notice.clone();
    invalid["params"]["extra"] = json!(true);
    assert!(qualification::Notices::new(None).observe(&invalid).is_err());
    invalid = notice.clone();
    invalid["params"]["summary"] = json!("unknown configuration warning");
    assert!(qualification::Notices::new(None).observe(&invalid).is_err());
    let mut started = false;
    assert!(startup(
        &json!({"method":"item/commandExecution/requestApproval","params":{}}),
        "thread",
        &mut started
    )
    .is_err());
}

#[cfg(windows)]
#[test]
fn catalog_guards_deny_modification_and_replacement_until_policy_is_dropped() {
    let fixture = Fixture::new();
    let catalog = fixture.0.join("models.json");
    let original = std::fs::read(&catalog).unwrap();
    let command = fixture.command("early");
    let captured = policy::CommandPolicy::capture(&command, "gpt-6.1-sol").unwrap();
    assert!(std::fs::write(&catalog, b"{}").is_err());
    assert!(std::fs::remove_file(&catalog).is_err());
    assert!(std::fs::rename(&catalog, fixture.0.join("replaced.json")).is_err());
    assert!(std::fs::rename(&fixture.0, fixture.0.with_extension("replaced")).is_err());
    assert_eq!(std::fs::read(&catalog).unwrap(), original);
    drop(captured);
    std::fs::write(&catalog, &original).unwrap();
}

#[cfg(windows)]
#[test]
fn catalog_guards_refuse_parent_traversal_before_starting_native_process() {
    let fixture = Fixture::new();
    let command = fixture.command("early");
    let mut args = command
        .get_args()
        .map(|arg| arg.to_owned())
        .collect::<Vec<_>>();
    let index = args
        .iter()
        .position(|arg| arg.to_string_lossy().starts_with("model_catalog_json="))
        .unwrap();
    let selected = fixture.0.join("untrusted/../models.json");
    args[index] = format!(
        "model_catalog_json={}",
        serde_json::to_string(&selected).unwrap()
    )
    .into();
    let mut replacement = Command::new(command.get_program());
    replacement.args(args);
    assert!(policy::CommandPolicy::capture(&replacement, "gpt-6.1-sol").is_err());
    assert!(!fixture.0.join("trace").exists());
}

#[test]
fn invalid_model_catalog_is_rejected_before_starting_app_server() {
    let fixture = Fixture::new();
    for bytes in [
        b"{}".as_slice(),
        br#"{"models":[]}"#,
        br#"{"models":[{"slug":"other-model","tool_mode":"code_mode_only","shell_type":"unified_exec"}]}"#,
        br#"{"models":[{"slug":"gpt-6.1-sol","tool_mode":"direct","shell_type":"unified_exec"}]}"#,
    ] {
        std::fs::write(fixture.0.join("models.json"), bytes).unwrap();
        let mut command = fixture.command("early");
        let result = ProposalThread::prepare(
            &mut command,
            AttestedLaunch {
                workspace: fixture.0.to_str().unwrap(),
                instance_id: "instance-1",
                native_provider: "fixture",
                model: "gpt-6.1-sol",
            },
            Duration::from_secs(20),
        );
        assert_eq!(result.err(), Some(policy::CONFIG_REJECTED));
        assert!(!fixture.0.join("trace").exists());
    }
}

const FIXTURE: &str = r#"
const fs=require('fs'),[mode,trace]=process.argv.slice(1);
const configTemplate=JSON.parse(process.env.HIMIND_PROPOSAL_FIXTURE_POLICY);
const [modeKind,modeDetail,noticePhase]=mode.split(':');
const notice=JSON.parse(process.env.HIMIND_PROPOSAL_FIXTURE_NOTICE||'null');
let configReads=0,workspace;
const rl=require('readline').createInterface({input:process.stdin});
const thread='fixture-thread',turn='fixture-turn';
const write=obj=>process.stdout.write(JSON.stringify(obj)+'\n');
const status=(s,id=turn)=>({id,status:s,error:null,items:[]});
const event=(method,params)=>write({method,params});
const item=(row)=>{const params={threadId:thread,turnId:turn,item:row};event('item/started',params);event('item/completed',params);};
const emitNotice=phase=>{
 if(modeKind!=='strict_notice'||noticePhase!==phase)return;
 fs.writeFileSync(trace+'.notice',phase);
 write(notice);
};
rl.on('line',line=>{
 const {method,params:p,id}=JSON.parse(line), reply=result=>write({id,result});
 fs.appendFileSync(trace,method+'\n');
 switch(method){
 case 'initialize':
   if(p.capabilities.experimentalApi!==true)process.exit(21);
   reply({userAgent:'fixture'});return;
 case 'initialized':emitNotice('before_config');return;
 case 'config/read': {
   const config=structuredClone(configTemplate);
   config.projects={[p.cwd]:{trust_level:'untrusted'}};
   const origins=Object.fromEntries(['agents.enabled','tools.update_plan.enabled','tools.experimental_request_user_input.enabled',
       'skills.include_instructions','skills.bundled.enabled','cloud.skills.enabled',
       'features.executor_capability_discovery_v2','features.skill_search','features.skip_host_skill_discovery']
       .map(key=>[key,{name:{type:'sessionFlags'},version:'fixture'}]));
   if(modeKind==='legacy_origin'){
     const keys=['disable_response_storage','preferred_auth_method'];
     for(const key of keys)origins[key]={name:{type:'user'},version:'sha256:'+'a'.repeat(64)};
     const change=modeDetail.replace(/^send_/,''), alter=!modeDetail.startsWith('send_')||configReads>0;
     if(alter){
       if(change==='revision')for(const key of keys)origins[key].version='sha256:'+'b'.repeat(64);
       if(change==='missing_first')delete origins[keys[0]];
       if(change==='missing_second')delete origins[keys[1]];
       if(change==='non_user')origins[keys[0]].name.type='sessionFlags';
       if(change==='project')origins[keys[0]].name.type='project';
     }
   }
   if(mode==='project_origin')origins.project={name:{type:'project'},version:'fixture'};
   if(mode==='tool_origin')origins['tools.update_plan.enabled'].name.type='user';
   if(modeKind==='skill_origin')origins[modeDetail].name.type='user';
   if(modeKind==='skill_value'||(modeKind==='skill_value_drift'&&configReads>0)){
     const keys=modeDetail.split('.'),last=keys.pop();
     keys.reduce((v,k)=>v[k],config)[last]=true;
   }
   if(mode==='config_missing')delete config.model_providers;
   if(mode==='retry'||(mode==='config_drift'&&configReads>0))config.model_providers.fixture.request_max_retries=1;
   if(mode==='remote_http')config.model_providers.fixture.base_url='http://example.invalid/v1';
   if(mode==='shell_drift'&&configReads>0)config.shell_environment_policy.inherit='all';
   if(mode==='catalog_drift'&&configReads>0)fs.appendFileSync(config.model_catalog_json,' ');
   emitNotice(configReads===0?'during_first_config':'during_send_config');
   configReads++;
   reply({config,origins});
   emitNotice(configReads===1?'after_first_config':'after_send_config');return;
 }
 case 'thread/start': {
   if(!Array.isArray(p.environments)||p.environments.length||
      !Array.isArray(p.selectedCapabilityRoots)||p.selectedCapabilityRoots.length)process.exit(21);
   workspace=p.cwd;
   const t={id:thread,cwd:p.cwd,modelProvider:p.modelProvider,environments:[]};
   if(mode==='environment_start_null')t.environments=null;
   if(mode==='environment_start_missing')delete t.environments;
   if(mode==='environment_start_nonempty')t.environments=[{id:'unexpected'}];
   event('thread/started',{thread:t});
   reply({thread:t,model:p.model,modelProvider:p.modelProvider,approvalPolicy:'never',sandbox:{type:mode==='sandbox_drift'?'workspaceWrite':'readOnly',networkAccess:false}});
   if(modeKind==='strict_notice'&&noticePhase==='delayed_before_send'){
     const timer=setInterval(()=>{
       if(!fs.existsSync(trace+'.allow-notice'))return;
       clearInterval(timer);
       setTimeout(()=>emitNotice('delayed_before_send'),10);
     },5);
   }
   return;
 }
 case 'thread/read': {
   if(p.threadId!==thread||p.includeTurns!==false)process.exit(21);
   const t={id:thread,cwd:workspace,environments:[]};
   if(mode==='environment_read_null')t.environments=null;
   if(mode==='environment_read_missing')delete t.environments;
   if(mode==='environment_read_nonempty')t.environments=[{id:'unexpected'}];
   reply({thread:t});return;
 }
 case 'turn/start': {
   if(p.threadId!==thread||p.model!=='gpt-6.1-sol'||p.clientUserMessageId!=='input-1'||
     p.approvalPolicy!=='never'||p.sandboxPolicy.type!=='readOnly'||p.sandboxPolicy.networkAccess!==false||
     p.outputSchema.type!=='object')process.exit(21);
   if(!Array.isArray(p.environments)||p.environments.length)process.exit(21);
   let answer={ack:'R56'};
   if(mode==='sparse'){
     const scope=JSON.parse(p.input[0].text), kind='himind.mission.sparse_edits.v1';
     if(scope.schema!==kind||p.outputSchema.properties.schema.enum[0]!==kind||
        Object.keys(scope.files).length!==2||Object.values(scope.files).some(f=>f.excerpts.length!==1))process.exit(22);
     answer={schema:kind,scope_sha256:scope.scope_sha256,edits:[
       {path:'a.rs',excerpt:0,before:'first',after:'FIRST'},
       {path:'b.rs',excerpt:0,before:'second',after:'SECOND'}
     ]};
   }else if(mode==='template'){
     if(p.input[0].text!==JSON.stringify({source:'const label = `Building ${state.name}`;'}))process.exit(21);
   }else if(p.input[0].text!=='Synthetic isolated proposal input.\n')process.exit(21);
   if(mode==='lost_ack'){process.exit(37);}
   event('turn/started',{threadId:thread,turn:status('inProgress')});
   if(mode==='stop'){reply({turn:status('inProgress')});return;}
   item({id:'user',type:'userMessage',clientId:p.clientUserMessageId,content:p.input});
   const burst=()=>{
     const row={id:'burst-padding',type:'agentMessage',phase:null,text:'\n'};
     event('item/started',{threadId:thread,turnId:turn,item:row});
     for(let index=0;index<256;index++)
       event('item/agentMessage/delta',{threadId:thread,turnId:turn,itemId:row.id,delta:'',index});
     event('item/completed',{threadId:thread,turnId:turn,item:row});
   };
   if(mode==='pre_ack_burst')burst();
   if(mode==='slow_consumer_burst'){
     reply({turn:status('inProgress')});
     const timer=setInterval(()=>{
       if(!fs.existsSync(trace+'.allow-burst'))return;
       clearInterval(timer);
       burst();
       item({id:'final',type:'agentMessage',phase:'final_answer',text:JSON.stringify(answer)});
       event('thread/tokenUsage/updated',{threadId:thread,turnId:turn,
           tokenUsage:{total:{inputTokens:9,outputTokens:4,cachedInputTokens:0,reasoningOutputTokens:0,totalTokens:13}}});
       event('turn/completed',{threadId:thread,turn:status('completed')});
     },5);
     return;
   }
   if(mode==='tool'){item({id:'tool',type:'commandExecution'});}
   if(mode==='moderation')item({id:'padding',type:'agentMessage',phase:null,text:'\n'});
   if(mode==='moderation')event('turn/moderationMetadata',{threadId:thread,turnId:turn,metadata:{status:'completed',allowTools:true},extra:'opaque'});
   item({id:'final',type:'agentMessage',phase:'final_answer',text:JSON.stringify(answer)});
   if(mode==='moderation')event('turn/moderationMetadata',{threadId:thread,turnId:turn,metadata:null});
   event('thread/tokenUsage/updated',{threadId:thread,turnId:mode==='wrong_turn'?'foreign-turn':turn,
       tokenUsage:{total:{inputTokens:9,outputTokens:4,cachedInputTokens:0,reasoningOutputTokens:0,totalTokens:13}}});
   if(mode==='moderation')event('thread/readState/changed',{threadId:thread,readState:{revision:'opaque',firstUnread:{type:'turn',turnId:turn}}});
   event('turn/completed',{threadId:thread,turn:status('completed')});
   reply({turn:status('inProgress')});return;
 }
 case 'turn/interrupt': {
   if(p.threadId!==thread||p.turnId!==turn)process.exit(23);
   reply({});
   event('turn/completed',{threadId:thread,turn:status('interrupted')});return;
 }
 default:process.exit(25);
 }
});
"#;

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("proposal-sender-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let native = json!({"models":[{"slug":"gpt-6.1-sol",
            "tool_mode":"code_mode_only","shell_type":"unified_exec",
            "web_search_tool_type":"text"}]});
        std::fs::write(
            dir.join("models.json"),
            catalog::project(&serde_json::to_vec(&native).unwrap(), "gpt-6.1-sol").unwrap(),
        )
        .unwrap();
        Self(dir)
    }

    fn ledger(&self) -> LocalRunLedger {
        LocalRunLedger::new(self.0.join("runs.sqlite3"))
    }

    pub(super) fn command(&self, mode: &str) -> Command {
        let mut cmd = Command::new(crate::runtime::process::resolve_executable("node").unwrap());
        let catalog = self.0.join("models.json");
        let mut config = fixture_config();
        config["model_catalog_json"] = json!(catalog);
        cmd.args(["-e", FIXTURE, "--", mode])
            .arg(self.0.join("trace"))
            .env("HIMIND_PROPOSAL_FIXTURE_POLICY", config.to_string());
        if let Some(method) = mode
            .strip_prefix("strict_notice:")
            .and_then(|value| value.split(':').next())
        {
            let notice = match method {
                "configWarning" => configuration_warning(),
                "warning" | "deprecationNotice" => {
                    json!({"method":method,"params":{"message":"fixture notice"}})
                }
                _ => panic!("unknown fixture notice"),
            };
            cmd.env("HIMIND_PROPOSAL_FIXTURE_NOTICE", notice.to_string());
        }
        cmd.arg("-c").arg(format!(
            "model_catalog_json={}",
            serde_json::to_string(&catalog).unwrap()
        ));
        for key in crate::runtime::codex_candidate::DISABLED_TOOL_SETTINGS
            .iter()
            .chain(policy::SKILL_DENIAL_SETTINGS)
        {
            cmd.arg("-c").arg(format!("{key}=false"));
        }
        cmd
    }

    fn methods(&self) -> Vec<String> {
        std::fs::read_to_string(self.0.join("trace"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn prepare_with_synthetic_legacy_origins(
        &self,
        origin_mode: &str,
    ) -> Result<ProposalThread<'_>, &'static str> {
        let mut command = self.command(&format!("legacy_origin:{origin_mode}"));
        // This cfg(test) qualification exercises same-process origin checks.
        // It is not evidence of a pinned native installation or live probes.
        let qualification =
            qualification::Verified::test_legacy(&format!("sha256:{}", "a".repeat(64)));
        let policy = policy::CommandPolicy::capture(&command, "gpt-6.1-sol")?
            .with_test_qualification(qualification);
        ProposalThread::prepare_qualified(
            &mut command,
            AttestedLaunch {
                workspace: self.0.to_str().unwrap(),
                instance_id: "instance-1",
                native_provider: "fixture",
                model: "gpt-6.1-sol",
            },
            policy,
            None,
            LIVE_FIXTURE_TIMEOUT,
            &|| Ok(()),
        )
    }
}

pub(super) fn fixture_config() -> Value {
    let mut config = json!({
        "model":"gpt-6.1-sol","model_provider":"fixture",
        "model_providers":{"fixture":{"base_url":"http://127.0.0.1:9/v1",
            "wire_api":"responses","request_max_retries":0,"stream_max_retries":0,
            "supports_websockets":false,"supports_standalone_web_search":false}},
        "approval_policy":"never","sandbox_mode":"read-only","mcp_servers":{},
        "web_search":"disabled","project_doc_max_bytes":0,"notify":[],
        "agents":{"enabled":false},"allow_login_shell":false,
        "skills":{"include_instructions":false,"bundled":{"enabled":false}},
        "cloud":{"skills":{"enabled":false}},
        "sandbox_workspace_write":{"network_access":false,"writable_roots":[],
            "exclude_tmpdir_env_var":true,"exclude_slash_tmp":true},
        "shell_environment_policy":{"inherit":"core","ignore_default_excludes":false,
            "experimental_use_profile":false},
        "windows":{"sandbox":"unelevated"},"features":{}
    });
    for feature in crate::runtime::codex_candidate::REQUIRED_DISABLED
        .iter()
        .chain(crate::runtime::codex_candidate::OPTIONAL_DISABLED.iter())
    {
        config["features"][*feature] = json!(false);
    }
    for feature in ["code_mode_host", "unified_exec"] {
        config["features"][feature] = json!(true);
    }
    config["features"]["shell_tool"] = json!(false);
    config["features"]["skip_host_skill_discovery"] = json!(false);
    config
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for file in std::fs::read_dir(&self.0).unwrap().flatten() {
            let _ = std::fs::remove_file(file.path());
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn with_launch(
    workspace: &Path,
    cmd: &mut Command,
    ledger: &LocalRunLedger,
    native_provider: &str,
    f: impl FnOnce(ProposalThread<'_>, MissionProposalSendPermit<'_>, &str, &str),
) {
    with_launch_input(workspace, cmd, ledger, native_provider, INPUT, f)
}

fn with_launch_input(
    workspace: &Path,
    cmd: &mut Command,
    ledger: &LocalRunLedger,
    native_provider: &str,
    exact_input: &str,
    f: impl FnOnce(ProposalThread<'_>, MissionProposalSendPermit<'_>, &str, &str),
) {
    let workspace = workspace.to_str().unwrap();
    let prepared = ProposalThread::prepare(
        cmd,
        AttestedLaunch {
            workspace,
            instance_id: "instance-1",
            native_provider,
            model: "gpt-6.1-sol",
        },
        LIVE_FIXTURE_TIMEOUT,
    )
    .unwrap();
    let (mut binding, owner) = start_codex_sender_fixture(
        ledger,
        workspace,
        prepared.thread_id(),
        exact_input,
        native_provider,
    );
    binding.native_config_sha256 = prepared.config_sha256().to_owned();
    let MissionProposalAdmission::First(permit) =
        ledger.reserve_mission_proposal(&binding, &owner).unwrap()
    else {
        panic!("did not mint fixture first-send permit");
    };
    f(prepared, permit, &binding.run_id, &binding.step_id);
    assert!(matches!(
        ledger.reserve_mission_proposal(&binding, &owner).unwrap(),
        MissionProposalAdmission::Observed(_)
    ));
}

fn wait_for_rejected_notice(notices: &qualification::Notices) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while notices.check().is_ok() {
        assert!(
            Instant::now() < deadline,
            "fixture notice was not rejected before the send boundary"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn synthetic_legacy_origins_prepare_only_for_both_matching_user_revisions() {
    let fixture = Fixture::new();
    let prepared = fixture
        .prepare_with_synthetic_legacy_origins("valid")
        .unwrap();
    assert_eq!(prepared.thread_id(), "fixture-thread");
    assert!(prepared.notices.check().is_ok());
    drop(prepared);
    assert_eq!(
        fixture.methods(),
        ["initialize", "initialized", "config/read", "thread/start"]
    );
    assert!(!fixture.0.join("runs.sqlite3").exists());

    for origin_mode in [
        "revision",
        "missing_first",
        "missing_second",
        "non_user",
        "project",
    ] {
        let fixture = Fixture::new();
        assert!(
            fixture
                .prepare_with_synthetic_legacy_origins(origin_mode)
                .is_err(),
            "invalid synthetic legacy origin accepted: {origin_mode}"
        );
        assert_eq!(
            fixture.methods(),
            ["initialize", "initialized", "config/read"]
        );
        assert!(!fixture.0.join("runs.sqlite3").exists());
    }
}

#[test]
fn synthetic_legacy_origin_drift_on_second_read_never_consumes_the_send_boundary() {
    for change in [
        "revision",
        "missing_first",
        "missing_second",
        "non_user",
        "project",
    ] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let thread = fixture
            .prepare_with_synthetic_legacy_origins(&format!("send_{change}"))
            .unwrap();
        let (mut binding, owner) = start_codex_sender_fixture(
            &ledger,
            fixture.0.to_str().unwrap(),
            thread.thread_id(),
            INPUT,
            "fixture",
        );
        binding.native_config_sha256 = thread.config_sha256().to_owned();
        let MissionProposalAdmission::First(permit) =
            ledger.reserve_mission_proposal(&binding, &owner).unwrap()
        else {
            panic!("did not mint synthetic legacy first-send permit");
        };
        let before = ledger
            .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
            .unwrap()
            .unwrap()
            .observation;
        let failure = thread
            .send(permit, INPUT, &json!({"type":"object"}), &|| false)
            .err();
        assert!(
            matches!(&failure, Some(SendFailure::NotSent(code)) if *code != DEADLINE),
            "legacy origin drift did not reach the recheck: {change}: {failure:?}"
        );
        let after = ledger
            .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
            .unwrap()
            .unwrap();
        assert_eq!(after.observation, before);
        assert!(after.observation.accepted_turn_id.is_none());
        assert!(after.usage.is_none());
        assert!(matches!(
            ledger.reserve_mission_proposal(&binding, &owner).unwrap(),
            MissionProposalAdmission::Observed(_)
        ));
        assert_eq!(
            fixture.methods(),
            [
                "initialize",
                "initialized",
                "config/read",
                "thread/start",
                "config/read"
            ]
        );
    }
}

#[test]
fn strict_startup_notices_before_or_after_first_config_read_never_send_a_turn() {
    for method in ["configWarning", "warning", "deprecationNotice"] {
        for phase in ["before_config", "during_first_config", "after_first_config"] {
            let fixture = Fixture::new();
            let mode = format!("strict_notice:{method}:{phase}");
            let result = ProposalThread::prepare(
                &mut fixture.command(&mode),
                AttestedLaunch {
                    workspace: fixture.0.to_str().unwrap(),
                    instance_id: "instance-1",
                    native_provider: "fixture",
                    model: "gpt-6.1-sol",
                },
                Duration::from_secs(5),
            );
            assert!(result.is_err(), "unqualified notice accepted: {mode}");
            assert_eq!(
                std::fs::read_to_string(fixture.0.join("trace.notice")).unwrap(),
                phase
            );
            assert!(!fixture
                .methods()
                .iter()
                .any(|method| method == "turn/start"));
        }
    }
}

#[test]
fn strict_notices_around_send_config_read_leave_the_only_permit_unsent() {
    for method in ["configWarning", "warning", "deprecationNotice"] {
        for phase in ["during_send_config", "after_send_config"] {
            let fixture = Fixture::new();
            let ledger = fixture.ledger();
            let mode = format!("strict_notice:{method}:{phase}");
            with_launch(
                &fixture.0,
                &mut fixture.command(&mode),
                &ledger,
                "fixture",
                |thread, permit, run, step| {
                    let notices = Arc::clone(&thread.notices);
                    let checks = std::cell::Cell::new(0);
                    let failure = thread
                        .send(permit, INPUT, &json!({"type":"object"}), &|| {
                            let check = checks.get() + 1;
                            checks.set(check);
                            if phase == "after_send_config" && check == 2 {
                                // The config response can wake the caller before
                                // the reader consumes its following notice.
                                wait_for_rejected_notice(&notices);
                            }
                            false
                        })
                        .err();
                    assert!(
                        matches!(&failure, Some(SendFailure::NotSent(_))),
                        "unqualified notice crossed the send boundary: {mode}: {failure:?}"
                    );
                    let recovered = ledger
                        .mission_proposal_readback(run, step, 1)
                        .unwrap()
                        .unwrap();
                    assert!(recovered.observation.accepted_turn_id.is_none());
                    assert!(recovered.usage.is_none());
                },
            );
            assert_eq!(
                std::fs::read_to_string(fixture.0.join("trace.notice")).unwrap(),
                phase
            );
            assert_eq!(
                fixture
                    .methods()
                    .iter()
                    .filter(|method| *method == "config/read")
                    .count(),
                2
            );
            assert!(!fixture
                .methods()
                .iter()
                .any(|method| method == "turn/start"));
        }
    }
}

#[test]
fn strict_notice_during_final_authority_check_cannot_send_the_turn() {
    for method in ["configWarning", "warning", "deprecationNotice"] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        with_launch(
            &fixture.0,
            &mut fixture.command("early"),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                let notices = Arc::clone(&thread.notices);
                let before = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap()
                    .observation;
                let checks = std::cell::Cell::new(0);
                let failure = thread
                    .send(permit, INPUT, &json!({"type":"object"}), &|| {
                        let check = checks.get() + 1;
                        checks.set(check);
                        if check == 3 {
                            // The final authority read runs inside send_once. A
                            // rejection observed during it must precede native I/O.
                            assert!(notices
                                .observe(&json!({"method":method,"params":{}}))
                                .is_err());
                        }
                        false
                    })
                    .err();
                assert!(matches!(failure, Some(SendFailure::Hold(_))));
                assert_eq!(checks.get(), 3);
                let recovered = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert_eq!(recovered.observation, before);
                assert!(recovered.usage.is_none());
            },
        );
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
fn strict_delayed_notice_after_reservation_cannot_trigger_turn_start() {
    for method in ["configWarning", "warning", "deprecationNotice"] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let mode = format!("strict_notice:{method}:delayed_before_send");
        with_launch(
            &fixture.0,
            &mut fixture.command(&mode),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                assert!(thread.notices.check().is_ok());
                assert!(!fixture.0.join("trace.notice").exists());
                // The child emits only after prepare and durable reservation
                // have returned, then delays its unsolicited notification.
                std::fs::write(fixture.0.join("trace.allow-notice"), b"ready").unwrap();
                wait_for_rejected_notice(&thread.notices);
                let failure = thread
                    .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                    .err();
                assert!(
                    matches!(&failure, Some(SendFailure::NotSent(_))),
                    "delayed unqualified notice crossed the send boundary: {method}: {failure:?}"
                );
                let recovered = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert!(recovered.observation.accepted_turn_id.is_none());
                assert!(recovered.usage.is_none());
            },
        );
        assert_eq!(
            std::fs::read_to_string(fixture.0.join("trace.notice")).unwrap(),
            "delayed_before_send"
        );
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
fn mismatched_host_descriptor_is_rejected_before_consuming_the_send_permit() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &fixture.0,
        &mut fixture.command("early"),
        &ledger,
        "fixture",
        |mut thread, permit, run, step| {
            thread.host_descriptor_sha256 = Some("1".repeat(64));
            assert_eq!(
                thread
                    .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                    .err(),
                Some(SendFailure::NotSent(IDENTITY))
            );
            assert!(ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap()
                .observation
                .accepted_turn_id
                .is_none());
        },
    );
    assert_eq!(
        fixture.methods(),
        ["initialize", "initialized", "config/read", "thread/start"]
    );
}

#[test]
fn pre_ack_frames_seal_same_turn_and_association_after_one_send() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &fixture.0,
        &mut fixture.command("early"),
        &ledger,
        "fixture",
        |thread, permit, run, step| {
            let result = thread
                .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                .unwrap();
            assert_eq!(result.turn_id, "fixture-turn");
            assert_eq!(result.answer, ANSWER);
            let recovered = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                recovered.observation.accepted_turn_id.as_deref(),
                Some("fixture-turn")
            );
            assert_eq!(recovered.usage.unwrap().totals.total_tokens, 13);
        },
    );
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "initialized",
            "config/read",
            "thread/start",
            "config/read",
            "thread/read",
            "turn/start"
        ]
    );
}

#[test]
fn pre_ack_burst_over_64_frames_seals_one_owned_turn_and_usage() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &fixture.0,
        &mut fixture.command("pre_ack_burst"),
        &ledger,
        "fixture",
        |thread, permit, run, step| {
            let result = thread
                .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                .unwrap();
            assert_eq!(result.turn_id, "fixture-turn");
            assert_eq!(result.answer, ANSWER);
            let recovered = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                recovered.observation.accepted_turn_id.as_deref(),
                Some("fixture-turn")
            );
            assert_eq!(recovered.usage.unwrap().totals.total_tokens, 13);
        },
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        1
    );
}

#[test]
fn slow_authority_check_does_not_starve_each_frame_in_a_live_burst() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    let live_checks = AtomicUsize::new(0);
    with_launch(
        &fixture.0,
        &mut fixture.command("slow_consumer_burst"),
        &ledger,
        "fixture",
        |thread, permit, run, step| {
            let result = thread
                .send(permit, INPUT, &json!({"type":"object"}), &|| {
                    if fixture
                        .methods()
                        .iter()
                        .any(|method| method == "turn/start")
                    {
                        live_checks.fetch_add(1, Ordering::AcqRel);
                        std::fs::write(fixture.0.join("trace.allow-burst"), "ready").unwrap();
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    false
                })
                .unwrap();
            assert_eq!(result.turn_id, "fixture-turn");
            assert_eq!(result.answer, ANSWER);
            let recovered = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                recovered.observation.accepted_turn_id.as_deref(),
                Some("fixture-turn")
            );
            assert_eq!(recovered.usage.unwrap().totals.total_tokens, 13);
        },
    );
    // The fixture releases the burst only inside a live callback. Include the
    // final authority check, but reject one 100 ms callback per queued delta.
    let checks = live_checks.load(Ordering::Acquire);
    assert!((2..=8).contains(&checks), "live authority checks: {checks}");
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        1
    );
    assert!(!fixture.methods().iter().any(|m| m == "turn/interrupt"));
}

#[test]
fn sparse_wire_only_freezes_the_exact_scope_after_qualified_native_completion() {
    use sha2::{Digest, Sha256};
    for change_scope in [false, true] {
        let fixture = Fixture::new();
        let workspace = fixture.0.to_str().unwrap();
        let ledger = fixture.ledger();
        let thread = ProposalThread::prepare(
            &mut fixture.command("sparse"),
            AttestedLaunch {
                workspace,
                instance_id: "instance-1",
                native_provider: "fixture",
                model: "gpt-6.1-sol",
            },
            LIVE_FIXTURE_TIMEOUT,
        )
        .unwrap();
        let base = WorkspaceBytes::from([
            ("a.rs".into(), b"first\n".to_vec()),
            ("b.rs".into(), b"second\n".to_vec()),
        ]);
        let hash_a = format!("{:x}", Sha256::digest(&base["a.rs"]));
        let hash_b = format!("{:x}", Sha256::digest(&base["b.rs"]));
        let scope = Scope::capture(
            &[
                ApprovedFile {
                    path: "a.rs",
                    bytes: 6,
                    sha256: &hash_a,
                    windows: &[0..6],
                },
                ApprovedFile {
                    path: "b.rs",
                    bytes: 7,
                    sha256: &hash_b,
                    windows: &[0..7],
                },
            ],
            &base,
        )
        .unwrap();
        let input = scope.input("Update these fixture strings.").unwrap();
        let input = if change_scope {
            input.replace("first", "other")
        } else {
            input
        };
        let (mut binding, owner) = start_codex_sender_fixture_with_scope(
            &ledger,
            workspace,
            thread.thread_id(),
            &input,
            "fixture",
            Some(scope.digest()),
        );
        binding.native_config_sha256 = thread.config_sha256().to_owned();
        let MissionProposalAdmission::First(permit) =
            ledger.reserve_mission_proposal(&binding, &owner).unwrap()
        else {
            panic!("expected one delivery permit");
        };
        let live = thread.send(permit, &input, &sparse_edits::output_schema(), &|| false);
        if change_scope {
            assert_eq!(
                live.err(),
                Some(SendFailure::NotSent(
                    "CODEX_SPARSE_SCOPE_OR_SCHEMA_MISMATCH"
                ))
            );
            assert_eq!(
                fixture
                    .methods()
                    .iter()
                    .filter(|m| *m == "turn/start")
                    .count(),
                0
            );
            assert!(ledger
                .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
                .unwrap()
                .unwrap()
                .frozen_sparse
                .is_none());
        } else {
            let terminal = live.unwrap().freeze_sparse(&scope, &base).unwrap();
            let reopened = LocalRunLedger::new(ledger.path().to_owned());
            let recovered = reopened
                .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
                .unwrap()
                .unwrap();
            assert_eq!(recovered.observation, terminal);
            let batch = recovered.frozen_sparse.unwrap();
            assert_eq!(batch.classify(&base), DiskState::Preimage);
            let targets = batch.prepare_targets(&base).unwrap();
            assert_eq!(targets["a.rs"], b"FIRST\n");
            assert_eq!(targets["b.rs"], b"SECOND\n");
            assert_eq!(batch.classify(&targets), DiskState::Target);
            assert_eq!(
                fixture
                    .methods()
                    .iter()
                    .filter(|m| *m == "turn/start")
                    .count(),
                1
            );
        }
        assert!(matches!(
            ledger.reserve_mission_proposal(&binding, &owner).unwrap(),
            MissionProposalAdmission::Observed(_)
        ));
    }
}

#[test]
fn uncertainty_after_send_never_grants_another_permit_or_seals_usage() {
    for (mode, reason, ack) in [
        ("lost_ack", "CODEX_PROPOSAL_ACK_UNCERTAIN", None),
        ("wrong_turn", EVENT, Some("fixture-turn")),
        ("tool", EVENT, Some("fixture-turn")),
    ] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        with_launch(
            &fixture.0,
            &mut fixture.command(mode),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                assert_eq!(
                    thread
                        .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                        .err(),
                    Some(SendFailure::Hold(reason))
                );
                let recovered = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert_eq!(recovered.observation.accepted_turn_id.as_deref(), ack);
                assert!(recovered.usage.is_none());
            },
        );
        assert_eq!(
            fixture.methods(),
            [
                "initialize",
                "initialized",
                "config/read",
                "thread/start",
                "config/read",
                "thread/read",
                "turn/start"
            ]
        );
    }
}

#[test]
fn stop_uses_only_the_bound_turn_on_its_owned_process() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &fixture.0,
        &mut fixture.command("stop"),
        &ledger,
        "fixture",
        |thread, permit, run, step| {
            assert_eq!(
                thread
                    .send(permit, INPUT, &json!({"type":"object"}), &|| {
                        fixture
                            .methods()
                            .iter()
                            .any(|method| method == "turn/start")
                    })
                    .err(),
                Some(SendFailure::Hold("CODEX_PROPOSAL_CANCELED"))
            );
            let recovered = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                recovered.observation.accepted_turn_id.as_deref(),
                Some("fixture-turn")
            );
            assert!(recovered.usage.is_none());
        },
    );
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "initialized",
            "config/read",
            "thread/start",
            "config/read",
            "thread/read",
            "turn/start",
            "turn/interrupt"
        ]
    );
}

#[test]
fn rejects_changed_native_permission_before_reserving_or_sending() {
    let fixture = Fixture::new();
    let result = ProposalThread::prepare(
        &mut fixture.command("sandbox_drift"),
        AttestedLaunch {
            workspace: fixture.0.to_str().unwrap(),
            instance_id: "instance-1",
            native_provider: "fixture",
            model: "gpt-6.1-sol",
        },
        Duration::from_secs(5),
    );
    assert_eq!(result.err(), Some(IDENTITY));
    assert_eq!(
        fixture.methods(),
        ["initialize", "initialized", "config/read", "thread/start"]
    );
}

#[test]
fn rejects_retry_or_missing_native_config_before_starting_a_thread() {
    for mode in [
        "retry",
        "config_missing",
        "project_origin",
        "tool_origin",
        "remote_http",
    ] {
        let fixture = Fixture::new();
        let result = ProposalThread::prepare(
            &mut fixture.command(mode),
            AttestedLaunch {
                workspace: fixture.0.to_str().unwrap(),
                instance_id: "instance-1",
                native_provider: "fixture",
                model: "gpt-6.1-sol",
            },
            Duration::from_secs(5),
        );
        assert_eq!(result.err(), Some(policy::CONFIG_REJECTED));
        assert_eq!(
            fixture.methods(),
            ["initialize", "initialized", "config/read"]
        );
    }
}

#[test]
fn rejects_hidden_tool_override_aliases_before_starting_the_process() {
    for extra in [
        vec!["--config=tools.update_plan.enabled=true"],
        vec!["-ctools.update_plan.enabled=true"],
        vec!["-c", "tools={update_plan={enabled=true}}"],
        vec!["-c", "\"tools\".update_plan.enabled=true"],
        vec!["-c", "tools.update_plan.enabled=true"],
    ] {
        let fixture = Fixture::new();
        let mut command = fixture.command("early");
        command.args(extra);
        let result = ProposalThread::prepare(
            &mut command,
            AttestedLaunch {
                workspace: fixture.0.to_str().unwrap(),
                instance_id: "instance-1",
                native_provider: "fixture",
                model: "gpt-6.1-sol",
            },
            Duration::from_secs(5),
        );
        assert_eq!(result.err(), Some(policy::CONFIG_REJECTED));
        assert!(!fixture.0.join("trace").exists());
    }
}

#[test]
fn rejects_config_drift_before_consuming_the_only_send_permit() {
    for mode in ["config_drift", "shell_drift", "catalog_drift"] {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        with_launch(
            &fixture.0,
            &mut fixture.command(mode),
            &ledger,
            "fixture",
            |thread, permit, run, step| {
                assert_eq!(
                    thread
                        .send(permit, INPUT, &json!({"type":"object"}), &|| false)
                        .err(),
                    Some(SendFailure::NotSent(policy::CONFIG_REJECTED))
                );
                let recovered = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert!(recovered.observation.accepted_turn_id.is_none());
                assert!(recovered.usage.is_none());
            },
        );
        assert!(!fixture
            .methods()
            .iter()
            .any(|method| method == "turn/start"));
    }
}

#[test]
#[ignore = "requires the external credential-free native Codex loopback fixture"]
fn installed_codex_sends_one_proposal_and_seals_native_usage() {
    #[derive(serde::Deserialize)]
    struct CommandSpec {
        executable: PathBuf,
        args: Vec<String>,
        workspace: PathBuf,
        env: HashMap<String, String>,
        #[serde(default)]
        expect_failure: bool,
    }
    let descriptor =
        std::env::var_os("HIMIND_R56_NATIVE_FIXTURE").expect("native fixture descriptor");
    let command: CommandSpec = serde_json::from_slice(&std::fs::read(descriptor).unwrap()).unwrap();
    let expect_failure = command.expect_failure;
    assert!(command
        .env
        .get("CODEX_HOME")
        .is_some_and(|root| !root.is_empty()));
    let mut process = Command::new(command.executable);
    process
        .args(command.args)
        .current_dir(&command.workspace)
        .env_clear()
        .envs(command.env);
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    with_launch(
        &command.workspace,
        &mut process,
        &ledger,
        "isolated_capture",
        |thread, permit, run, step| {
            let result = thread.send(permit, INPUT, &json!({"type":"object","additionalProperties":false,"required":["ack"],"properties":{"ack":{"type":"string","enum":["R56"]}}}), &|| false);
            if expect_failure {
                assert!(matches!(result, Err(SendFailure::Hold(_))));
                let recovered = ledger
                    .mission_proposal_readback(run, step, 1)
                    .unwrap()
                    .unwrap();
                assert!(recovered.usage.is_none());
                return;
            }
            let result = match result {
                Ok(result) => result,
                Err(error) => panic!("native isolated first delivery failed: {error:?}"),
            };
            assert_eq!(result.answer, ANSWER);
            let recovered = ledger
                .mission_proposal_readback(run, step, 1)
                .unwrap()
                .unwrap();
            assert_eq!(
                recovered.observation.accepted_turn_id.as_deref(),
                Some(result.turn_id.as_str())
            );
            let usage = recovered.usage.unwrap();
            assert_eq!(usage.totals.total_tokens, 13);
            assert_eq!(usage.proposal_sha256, super::super::proposal_digest(ANSWER));
        },
    );
}
