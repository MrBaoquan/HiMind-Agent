//! Owned synthetic ACP peers, not installed-provider or model acceptance.
use super::executor_binding_tests::Fixture;
use super::*;
use crate::runtime::acp::managed::selected_instance;
use crate::store::acp_profiles::{self, AcpRuntimeProfileRecord};
use std::{collections::BTreeMap, ffi::OsString};

struct Environment(Vec<(&'static str, Option<OsString>)>);
impl Environment {
    fn new(fixture: &Fixture) -> Self {
        let keys = [
            "HIMIND_AGENT_HOME",
            "HIMIND_ACP_STDIO_PROFILES_JSON",
            "HIMIND_ACP_STDIO_EXECUTABLE",
            "HIMIND_WORKSPACE_REGISTRY_FILE",
        ];
        let prior = keys
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        for key in keys {
            std::env::remove_var(key);
        }
        std::env::set_var("HIMIND_AGENT_HOME", fixture.root.join("home"));
        std::env::set_var(
            "HIMIND_WORKSPACE_REGISTRY_FILE",
            fixture.root.join("empty-registry.json"),
        );
        Self(prior)
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[derive(Default)]
struct Controllers(Vec<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>);
impl Controllers {
    fn start(&mut self, workspace: &str, instance: &str) {
        let workspace = workspace.to_owned();
        let instance = instance.to_owned();
        let route = controller_key(Backend::OpenCode, &instance);
        let scope = workspace.clone();
        controller::resolve(&route, &workspace, |listener, token, stop, ready| {
            let stopping = stop.clone();
            let handle = thread::spawn(move || {
                serve(
                    Backend::OpenCode,
                    instance,
                    listener,
                    token,
                    scope,
                    stopping,
                    ready,
                )
            });
            self.0.push((stop, handle));
        })
        .unwrap();
    }
}
impl Drop for Controllers {
    fn drop(&mut self) {
        for (stop, _) in &self.0 {
            stop.store(true, Ordering::Release);
        }
        for (_, handle) in self.0.drain(..) {
            handle.join().unwrap();
        }
    }
}

fn profile(fixture: &Fixture, instance: &str, native: &str) -> AcpRuntimeProfileRecord {
    AcpRuntimeProfileRecord {
        provider_id: instance.into(),
        display_name: format!("Synthetic {instance}"),
        executable: fixture
            .root
            .join("opencode.exe")
            .to_string_lossy()
            .into_owned(),
        args: vec!["acp".into()],
        env: BTreeMap::from([("ACP_TEST_NATIVE_ID".into(), native.into())]),
        version: format!("configured-{native}"),
        permission_policy: "deny".into(),
        follow_desktop_updates: None,
        enabled: true,
    }
}

fn install_synthetic_peers(fixture: &Fixture) {
    let command = fixture
        .installation
        .acp_command_with_access(Path::new(&fixture.workspace), ExecutionAccess::ReadOnly)
        .unwrap();
    std::fs::copy(command.get_program(), fixture.root.join("opencode.exe")).unwrap();
    let script = r#"const p=require('node:path');process.argv=[process.execPath,p.join(__dirname,'peer.cjs'),'opencode',p.join(__dirname,'calls.jsonl'),p.join(__dirname,'version.txt')];require('./peer.cjs');"#;
    std::fs::write(fixture.root.join("acp"), script).unwrap();
    acp_profiles::upsert(profile(fixture, "acp.selected-a", "native-a")).unwrap();
    acp_profiles::upsert(profile(fixture, "acp.selected-b", "native-b")).unwrap();
}

#[test]
fn instance_selection_keeps_adapter_identity_and_rejects_ambiguous_or_unsupported_ids() {
    assert_eq!(
        selected_instance(Backend::OpenCode, None).unwrap(),
        "acp.opencode"
    );
    assert_eq!(
        selected_instance(Backend::OpenCode, Some("acp.selected-a")).unwrap(),
        "acp.selected-a"
    );
    for bad in [
        "",
        "opencode",
        " acp.a",
        "acp.a ",
        "acp.",
        "acp.a/b",
        "acp.a\nb",
        "personal.codex",
    ] {
        assert_eq!(
            selected_instance(Backend::OpenCode, Some(bad)).unwrap_err(),
            "SESSION_EXECUTOR_INSTANCE_INVALID"
        );
    }
    assert!(selected_instance(Backend::Harness, Some(Backend::Harness.provider())).is_ok());
    assert_eq!(
        selected_instance(Backend::Harness, Some("acp.selected-a")).unwrap_err(),
        "SESSION_EXECUTOR_INSTANCE_UNSUPPORTED"
    );
    assert!(crate::session_service::provider::validate_instance(
        "personal.codex",
        Some("personal.codex")
    )
    .is_ok());
    assert!(crate::session_service::provider::validate_instance(
        "personal.claude",
        Some("acp.selected-a")
    )
    .is_err());
    assert_eq!(
        controller_key(Backend::OpenCode, "acp.opencode"),
        "acp.opencode"
    );
    assert_ne!(
        controller_key(Backend::OpenCode, "acp.selected-a"),
        controller_key(Backend::OpenCode, "acp.selected-b")
    );
}

#[test]
fn two_selected_profiles_use_separate_owners_and_durable_requests_without_default_fallback() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(Backend::OpenCode, false);
    let _environment = Environment::new(&fixture);
    install_synthetic_peers(&fixture);
    assert!(
        acp_profiles::list()
            .unwrap()
            .iter()
            .all(|profile| profile.provider_id != Backend::OpenCode.provider()),
        "The fixture must not register a default profile"
    );
    assert_eq!(
        Installation::discover_instance(Backend::OpenCode, Some("acp.unregistered"))
            .err()
            .as_deref(),
        Some("OPENCODE_PROFILE_UNAVAILABLE"),
        "An unregistered named instance cannot use the discovered default"
    );
    let mut controllers = Controllers::default();
    controllers.start(&fixture.workspace, "acp.selected-a");
    controllers.start(&fixture.workspace, "acp.selected-b");
    let windows_workspace = fixture.workspace.replace('/', "\\");
    let create = |id: &str, instance: &str| {
        let workspace = if cfg!(windows) && instance == "acp.selected-a" {
            &windows_workspace
        } else {
            &fixture.workspace
        };
        crate::session_service::invoke(
            "managed_create",
            &json!({"workspace_root":workspace,"runtime_provider":"acp.opencode","runtime_instance_id":instance,"execution_access":"read_only","request_id":id}),
        )
    };
    let a = create("selected-create-a", "acp.selected-a").unwrap();
    let b = create("selected-create-b", "acp.selected-b").unwrap();
    if cfg!(windows) {
        assert_eq!(a["session"]["workspace_ref"], windows_workspace);
    }
    let sa = a["session"]["session_id"].as_str().unwrap();
    let sb = b["session"]["session_id"].as_str().unwrap();
    let ledger = LocalRunLedger::open_default().unwrap();
    let ba = ledger.session_executor_binding(sa).unwrap().unwrap();
    let bb = ledger.session_executor_binding(sb).unwrap().unwrap();
    assert_eq!(ba.instance.provider_id, "acp.opencode");
    assert_eq!(ba.instance.instance_id, "acp.selected-a");
    assert_eq!(bb.instance.instance_id, "acp.selected-b");
    assert_eq!(ba.instance.executable, bb.instance.executable);
    assert_ne!(
        ba.instance.configuration_sha256,
        bb.instance.configuration_sha256
    );
    assert_eq!(ba.version.reported_version.as_deref(), Some("fixture-v1"));
    assert_ne!(ba.version.configured, ba.version.reported_version);
    assert_eq!(
        recorded_instance(&ledger, Backend::OpenCode, &fixture.workspace, sa).unwrap(),
        "acp.selected-a"
    );
    assert!(recorded_instance(&ledger, Backend::Harness, &fixture.workspace, sa).is_err());
    assert!(recorded_instance(&ledger, Backend::OpenCode, "G:/another-workspace", sa).is_err());
    for session in [sa, sb] {
        assert!(owner_available(
            Backend::OpenCode,
            &fixture.workspace,
            session
        ));
    }
    assert!(!controller::is_available(
        Backend::OpenCode.provider(),
        &fixture.workspace
    ));
    assert_eq!(create("selected-create-a", "acp.selected-a").unwrap(), a);
    let calls = fixture.calls().len();
    assert!(create("selected-create-a", "acp.selected-b").is_err());
    assert!(create("invalid-instance-before-intent", "acp.bad/id").is_err());
    assert!(ledger
        .session_request("invalid-instance-before-intent")
        .unwrap()
        .is_none());
    assert_eq!(
        fixture.calls().len(),
        calls,
        "Retry/conflict must not create another native session"
    );
    let owner_b = Owner {
        installation: Installation::discover_instance(Backend::OpenCode, Some("acp.selected-b"))
            .unwrap(),
        workspace: fixture.workspace.clone(),
        ledger: LocalRunLedger::open_default().unwrap(),
        active: Mutex::default(),
    };
    assert_eq!(
        owner_b.binding(Some(sa)).unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(fixture.calls().len(), calls);
    let request:Request=serde_json::from_value(json!({"operation":"send","session_id":sa,"content":"synthetic protocol only","request_id":"selected-send-a"})).unwrap();
    call_for(Backend::OpenCode, &fixture.workspace, request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ledger.session_turn_state(sa).unwrap()["active_turn"]
        .as_str()
        .unwrap_or_default()
        .is_empty()
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fixture
            .calls()
            .iter()
            .filter(|x| x["method"] == "session/prompt")
            .count(),
        1
    );
    assert_eq!(
        ledger.session_executor_binding(sa).unwrap(),
        Some(ba.clone())
    );
    assert_eq!(
        ledger.session_execution_access(sa).unwrap().as_deref(),
        Some("read_only")
    );
    let mut changed = profile(&fixture, "acp.selected-a", "native-a");
    changed.version = "changed-configured-version".into();
    acp_profiles::upsert(changed).unwrap();
    let calls = fixture.calls().len();
    assert_eq!(
        read_settings_for(Backend::OpenCode, &fixture.workspace, sa).unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(
        fixture.calls().len(),
        calls,
        "Changed profile rejected before native spawn/resume"
    );
    acp_profiles::set_enabled("acp.selected-a", false).unwrap();
    assert_eq!(
        read_settings_for(Backend::OpenCode, &fixture.workspace, sa).unwrap_err(),
        "OPENCODE_PROFILE_UNAVAILABLE"
    );
    acp_profiles::remove("acp.selected-a").unwrap();
    assert_eq!(
        read_settings_for(Backend::OpenCode, &fixture.workspace, sa).unwrap_err(),
        "OPENCODE_PROFILE_UNAVAILABLE"
    );
    assert_eq!(
        fixture.calls().len(),
        calls,
        "Disabled/missing selected profile must not fall back to B"
    );
    assert_eq!(ledger.session_executor_binding(sa).unwrap(), Some(ba));
    assert_eq!(ledger.session_executor_binding(sb).unwrap(), Some(bb));
    let request: Request =
        serde_json::from_value(json!({"operation":"reconcile","session_id":sb})).unwrap();
    call_for(Backend::OpenCode, &fixture.workspace, request).unwrap();
}

#[test]
fn unavailable_selected_opencode_send_is_durably_rejected_before_prompt_and_never_replayed() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(Backend::OpenCode, false);
    let _environment = Environment::new(&fixture);
    install_synthetic_peers(&fixture);
    acp_profiles::upsert(profile(&fixture, "acp.opencode", "native-default")).unwrap();
    let mut controllers = Controllers::default();
    for instance in ["acp.selected-a", "acp.selected-b", "acp.opencode"] {
        controllers.start(&fixture.workspace, instance);
    }
    let created = crate::session_service::invoke(
        "managed_create",
        &json!({"workspace_root":fixture.workspace,"runtime_provider":"acp.opencode","runtime_instance_id":"acp.selected-a","execution_access":"read_only","request_id":"unavailable-create-a"}),
    )
    .unwrap();
    let session = created["session"]["session_id"].as_str().unwrap();
    let ledger = LocalRunLedger::open_default().unwrap();
    let binding = ledger.session_executor_binding(session).unwrap();
    let reference = ledger.get_public_session_binding(session).unwrap().unwrap();
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        Default::default(),
    );
    let events = ledger
        .session_event_window(session, 0, "after", 50)
        .unwrap();
    let calls = fixture.calls();
    assert!(!calls.is_empty(), "Creation must use the owned ACP peer");

    for (case, expected) in [
        ("missing-executable", "OPENCODE_RUNTIME_UNAVAILABLE"),
        ("disabled-profile", "OPENCODE_PROFILE_UNAVAILABLE"),
        ("deleted-profile", "OPENCODE_PROFILE_UNAVAILABLE"),
    ] {
        let mut selected = profile(&fixture, "acp.selected-a", "native-a");
        match case {
            "missing-executable" => {
                selected.executable = fixture
                    .root
                    .join("missing/opencode.exe")
                    .to_string_lossy()
                    .into_owned();
                acp_profiles::upsert(selected).unwrap();
            }
            "disabled-profile" => {
                acp_profiles::set_enabled("acp.selected-a", false).unwrap();
            }
            "deleted-profile" => {
                acp_profiles::remove("acp.selected-a").unwrap();
            }
            _ => unreachable!(),
        }
        let id = format!("unavailable-send-{case}");
        let input =
            json!({"session_id":session,"content":"synthetic protocol only","request_id":id});
        let admission = crate::session_service::invoke("managed_send", &input).unwrap();
        assert_eq!(admission["delivery_state"], "queued");
        assert!(admission["turn_id"].is_null());
        assert_eq!(
            crate::session_service::advance_queued_session(&ledger, &reference, &gateway, true)
                .unwrap_err(),
            expected
        );
        let rejected = ledger.session_request(&id).unwrap().unwrap();
        assert_eq!(rejected.state, "rejected");
        let duplicate = crate::session_service::invoke("managed_send", &input).unwrap();
        assert_eq!(duplicate["created"], false);
        assert_eq!(
            duplicate["inbox_item"]["item_id"],
            admission["inbox_item"]["item_id"]
        );

        // Repairing the configuration cannot turn a replay into a fresh send.
        acp_profiles::upsert(profile(&fixture, "acp.selected-a", "native-a")).unwrap();
        let duplicate = crate::session_service::invoke("managed_send", &input).unwrap();
        assert_eq!(duplicate["created"], false);
        assert_eq!(
            duplicate["inbox_item"]["item_id"],
            admission["inbox_item"]["item_id"]
        );
        crate::session_service::invoke("managed_inbox_resume", &json!({"session_id":session}))
            .unwrap();
        crate::session_service::advance_queued_session(&ledger, &reference, &gateway, true)
            .unwrap();
        let reopened = LocalRunLedger::open_default().unwrap();
        assert_eq!(
            serde_json::to_value(reopened.session_request(&id).unwrap().unwrap()).unwrap(),
            serde_json::to_value(rejected).unwrap()
        );
        assert_eq!(reopened.session_executor_binding(session).unwrap(), binding);
        assert_eq!(
            reopened
                .session_execution_access(session)
                .unwrap()
                .as_deref(),
            Some("read_only")
        );
        assert_eq!(
            reopened
                .session_event_window(session, 0, "after", 50)
                .unwrap(),
            events
        );
        assert_eq!(
            fixture.calls(),
            calls,
            "No resume, prompt, or default/other-instance fallback"
        );
    }
}

#[test]
fn selected_launcher_binding_rejects_another_instance_even_when_configuration_and_file_match() {
    let fixture = Fixture::new(Backend::OpenCode, false);
    let a = fixture
        .installation
        .clone()
        .with_fixture_instance("acp.selected-a");
    let b = fixture
        .installation
        .clone()
        .with_fixture_instance("acp.selected-b");
    let launch_a =
        Launch::prepare(&a, Path::new(&fixture.workspace), ExecutionAccess::ReadOnly).unwrap();
    let launch_b =
        Launch::prepare(&b, Path::new(&fixture.workspace), ExecutionAccess::ReadOnly).unwrap();
    assert_eq!(
        launch_a.binding.instance.configuration_sha256,
        launch_b.binding.instance.configuration_sha256
    );
    assert_eq!(
        launch_b
            .verify_before_spawn(Some(&launch_a.binding))
            .unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert!(fixture.calls().is_empty());
}
