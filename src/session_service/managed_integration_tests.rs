//! Public service integration through the real registry, protected host discovery,
//! authenticated loopback HTTP and SQLite. The provider is a protocol fixture.
use super::{conversation_acp_command, invoke};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROFILE: &str = "managed-public-protocol-fixture";

fn advance_conversation(id: &str) -> Result<(), String> {
    use crate::capability::service::CapabilityGateway;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let reference = ledger.get_public_session_binding(id).unwrap().unwrap();
    let gateway = CapabilityGateway::new(crate::Options::from_env(), Default::default());
    super::advance_queued_session(&ledger, &reference, &gateway, true)
}

#[cfg(any(windows, unix))]
#[test]
fn queued_file_reference_rejects_a_replaced_file_without_replaying_the_original_request() {
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let session = super::register_managed_session(
        &ledger,
        "personal.codex",
        &workspace,
        None,
        "file-reference-session",
        None,
    )
    .unwrap();
    let reference_path = environment.root.join("file.txt");
    std::fs::write(&reference_path, "original").unwrap();
    let file = super::local_results::reference_workspace_file(&workspace, "file.txt").unwrap();
    let request = json!({"session_id":session.session_id,"request_id":"workspace-file-reference-fixture",
        "content":"Read the referenced file","file_references":[file]});
    let admission = invoke("managed_send", &request).unwrap();
    assert_eq!(
        admission["inbox_item"]["file_references"],
        json!(["file.txt"])
    );
    assert!(!admission.to_string().contains(&file.identity));
    let item = admission["inbox_item"]["item_id"].as_str().unwrap();
    invoke("managed_inbox_update", &json!({"session_id":session.session_id,"item_id":item,"revision":1,"content":"Edited draft"})).unwrap();
    std::fs::write(&reference_path, "in-place edit").unwrap();
    super::local_results::verify_file_references(&workspace, std::slice::from_ref(&file)).unwrap();
    std::fs::rename(&reference_path, environment.root.join("moved.txt")).unwrap();
    std::fs::write(&reference_path, "replacement").unwrap();
    assert_eq!(
        advance_conversation(&session.session_id).unwrap_err(),
        "SESSION_FILE_REFERENCE_STALE"
    );
    let state = invoke("managed_get", &json!({"session_id":session.session_id})).unwrap();
    assert_eq!(state["inbox"]["paused_reason"], "failed");
    assert_eq!(state["inbox"]["items"][0]["state"], "failed");
    assert_eq!(state["inbox"]["items"][0]["content"], "Edited draft");
    assert!(state["inbox"]["items"][0]["turn_id"].is_null());
    let repeated = invoke("managed_send", &request).unwrap();
    assert_eq!(repeated["created"], false);
    assert_eq!(repeated["inbox_item"]["state"], "failed");
    assert!(ledger
        .list_session_events(&session.session_id, 0, 10)
        .unwrap()
        .0
        .is_empty());
}

#[test]
fn recorded_executor_settings_remain_available_offline_without_launch_or_backfill() {
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    for (index, provider) in [
        "personal.codex",
        "personal.claude",
        "acp.deepseek-harness",
        "acp.opencode",
    ]
    .into_iter()
    .enumerate()
    {
        let acp = provider.starts_with("acp.");
        let value = json!({"schema_version":"session_executor.v1","instance":{
            "provider_id":provider,"instance_id":format!("recorded-instance-{index}"),
            "execution_type":if acp {"acp"} else if provider=="personal.codex" {"app_server"} else {"cli"},
            "configuration_source":"synthetic-host-observation","configuration_sha256":"a".repeat(64),
            "executable":environment.root.join(format!("absent executable {index}.exe")),
            "executable_sha256":"b".repeat(64),"executable_hash_scope":"launcher_file_only"},
            "version":{"configured":"user-entered-version","reported_name":"observed-executor","reported_version":"actual-version",
                "source":if acp {"acp_initialize"} else {"cli_version"}},"observed_at":"2026-11-25T12:00:00Z"});
        let executor = serde_json::from_value(value.clone()).unwrap();
        let session = super::register_managed_session_with_executor(
            &ledger,
            provider,
            &workspace,
            None,
            &format!("offline-record-{index}"),
            Some("read_only"),
            Some(&executor),
        )
        .unwrap();
        let reopened = crate::store::local_runs::LocalRunLedger::new(ledger.path().to_path_buf());
        for operation in ["managed_get", "managed_settings", "managed_settings"] {
            let result = invoke(operation, &json!({"session_id":session.session_id})).unwrap();
            assert_eq!(result["executor"], json!({"state":"bound","binding":value}));
            if operation == "managed_settings" {
                assert_eq!(result["state"], "unavailable");
            }
            assert!(!super::runtime::controller::is_available(
                provider, &workspace
            ));
        }
        assert_eq!(
            reopened
                .session_executor_binding(&session.session_id)
                .unwrap(),
            Some(executor)
        );
        assert!(reopened
            .list_session_events(&session.session_id, 0, 10)
            .unwrap()
            .0
            .is_empty());
    }
    let legacy = super::register_managed_session(
        &ledger,
        "personal.codex",
        &workspace,
        None,
        "legacy-no-observation",
        None,
    )
    .unwrap();
    for operation in ["managed_get", "managed_settings"] {
        assert_eq!(
            invoke(operation, &json!({"session_id":legacy.session_id})).unwrap()["executor"],
            json!({"state":"unbound"})
        );
    }
    assert!(ledger
        .session_executor_binding(&legacy.session_id)
        .unwrap()
        .is_none());
}

#[test]
fn malformed_executor_record_is_unavailable_without_exposing_or_repairing_it() {
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let value = json!({"schema_version":"session_executor.v1","instance":{"provider_id":"personal.codex","instance_id":"fixture-instance","execution_type":"app_server","configuration_source":"fixture","configuration_sha256":"a".repeat(64),"executable":environment.root.join("never-launch.exe"),"executable_sha256":"b".repeat(64),"executable_hash_scope":"launcher_file_only"},"version":{"configured":null,"reported_name":"synthetic","reported_version":"v1","source":"cli_version"},"observed_at":"2026-11-25T12:00:00Z"});
    let executor = serde_json::from_value(value).unwrap();
    let session = super::register_managed_session_with_executor(
        &ledger,
        "personal.codex",
        &workspace,
        None,
        "malformed-record",
        Some("read_only"),
        Some(&executor),
    )
    .unwrap();
    let connection = rusqlite::Connection::open(ledger.path()).unwrap();
    let malformed = r#"{"unexpected":"private-corrupt-marker"}"#;
    connection
        .execute(
            "UPDATE managed_session_executors SET binding_json=?1 WHERE session_id=?2",
            rusqlite::params![malformed, session.session_id],
        )
        .unwrap();
    for operation in ["managed_get", "managed_settings"] {
        let result = invoke(operation, &json!({"session_id":session.session_id})).unwrap();
        assert_eq!(result["executor"], json!({"state":"unavailable"}));
        assert!(!result.to_string().contains("private-corrupt-marker"));
        assert!(!super::runtime::controller::is_available(
            "personal.codex",
            &workspace
        ));
    }
    let retained: String = connection
        .query_row(
            "SELECT binding_json FROM managed_session_executors WHERE session_id=?1",
            [&session.session_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(retained, malformed);
}

#[test]
fn retired_embedded_sessions_remain_readable_without_restarting_their_transport() {
    let environment = Environment::new();
    // Keep the native display spelling, as stored by managed_create and old
    // bindings; workspace-scoped listing must also find backslash paths.
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let session = super::register_managed_session(
        &ledger,
        crate::runtime::PROVIDER_BUILTIN,
        &workspace,
        None,
        "legacy-native",
        None,
    )
    .unwrap();
    assert_eq!(
        session.history_session_id.as_deref(),
        Some("dsh:legacy-native")
    );
    ledger
        .append_session_event(&super::runtime::events::SessionRuntimeEvent {
            runtime_provider: crate::runtime::PROVIDER_BUILTIN.into(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: "retained-message".into(),
            provider_sequence: Some(1),
            turn_id: Some("legacy-turn".into()),
            event_type: "message.assistant".into(),
            occurred_at_ms: Some(123),
            payload: json!({"content":"retained history"}),
        })
        .unwrap()
        .unwrap();
    let history = invoke("managed_events", &json!({"session_id":session.session_id})).unwrap();
    assert_eq!(history["events"].as_array().unwrap().len(), 1);
    assert_eq!(
        history["events"][0]["event"]["payload"]["content"],
        "retained history"
    );
    let status = invoke("managed_get", &json!({"session_id":session.session_id})).unwrap();
    assert_eq!(status["session"]["provider_session_id"], "legacy-native");
    assert_eq!(
        status["runtime_capabilities"]["execution_access"],
        "read_only_history"
    );
    assert_eq!(
        status["runtime_capabilities"]["supports_turn_interrupt"],
        false
    );
    let settings = invoke(
        "managed_settings",
        &json!({"session_id":session.session_id}),
    )
    .unwrap();
    assert_eq!(settings["current_source"], "retired");
    assert_eq!(settings["can_change_model"], false);
    for operation in ["managed_send", "managed_snapshot", "managed_reconcile"] {
        let mut input = json!({"session_id":session.session_id});
        if operation == "managed_send" {
            input["content"] = json!("not delivered");
        }
        assert!(
            invoke(operation, &input)
                .unwrap_err()
                .to_string()
                .contains("SESSION_RUNTIME_RETIRED"),
            "{operation}"
        );
    }
    assert!(invoke(
        "managed_create",
        &json!({"workspace_root":workspace,"runtime_provider":"himind.builtin"})
    )
    .unwrap_err()
    .to_string()
    .contains("SESSION_RUNTIME_RETIRED"));
    let catalog = invoke("managed_list", &json!({"workspace_root":workspace})).unwrap();
    assert_eq!(catalog["total"], 1);
    assert_eq!(catalog["sessions"][0]["session_id"], session.session_id);
    assert_eq!(
        invoke("managed_events", &json!({"session_id":session.session_id})).unwrap()["events"],
        history["events"]
    );
    assert_eq!(
        ledger.get_session_binding(&session.session_id).unwrap(),
        Some(session)
    );
    assert!(!super::runtime::controller::is_available(
        crate::runtime::PROVIDER_BUILTIN,
        &workspace
    ));
}

#[test]
fn managed_creation_checks_directory_and_project_ownership_before_native_access() {
    let environment = Environment::new();
    let workspace = environment.root.join("登记目录");
    std::fs::create_dir_all(&workspace).unwrap();
    let normalized =
        crate::workspace_registry::normalize_path(&workspace.to_string_lossy()).unwrap();
    crate::workspace_registry::Registry::update(|registry| {
        for id in ["owner", "other"] {
            registry
                .projects
                .push(crate::workspace_registry::RegistryProject {
                    id: id.into(),
                    name: id.into(),
                    ..Default::default()
                });
        }
        registry
            .workspaces
            .push(crate::workspace_registry::RegistryWorkspace {
                id: "owned-workspace".into(),
                project_id: "owner".into(),
                path: normalized.clone(),
                ..Default::default()
            });
        Ok(())
    })
    .unwrap();
    for (input, error) in [
        (
            json!({"workspace_root":workspace,"project_id":"missing"}),
            "PROJECT_NOT_FOUND",
        ),
        (
            json!({"workspace_root":workspace,"project_id":"other"}),
            "SESSION_PROJECT_WORKSPACE_MISMATCH",
        ),
        (json!({"workspace_root":"."}), "SESSION_WORKSPACE_INVALID"),
        (
            json!({"workspace_root":workspace,"runtime_provider":"unknown"}),
            "SESSION_RUNTIME_PROVIDER_UNSUPPORTED",
        ),
    ] {
        assert!(
            invoke("managed_create", &input)
                .unwrap_err()
                .to_string()
                .contains(error),
            "{error}"
        );
    }
    assert_eq!(invoke("managed_list", &json!({})).unwrap()["total"], 0);
    assert!(!super::runtime::controller::is_available(
        crate::runtime::PROVIDER_CODEX,
        &normalized
    ));
}

#[test]
fn external_dsh_offline_binding_keeps_legacy_history_independent_and_read_only() {
    let mut environment = Environment::new();
    // An unavailable native session does not imply an absent controller: a
    // settings read may publish an owner when the official app is installed.
    // This fixture explicitly models an absent installation and must never
    // launch the user's real app or read its native credentials.
    let absent_installation = environment.root.join("no-official-installation");
    for name in ["LOCALAPPDATA", "ProgramFiles"] {
        environment.set(name, absent_installation.clone().into_os_string());
    }
    assert!(crate::runtime::acp::deepseek_harness::Installation::discover().is_err());
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    let provider = super::runtime::deepseek_harness::PROVIDER;
    let reference = super::register_managed_session(
        &ledger,
        provider,
        &workspace,
        None,
        "native-official",
        None,
    )
    .unwrap();
    assert_eq!(reference.runtime_provider, "acp.deepseek-harness");
    assert!(reference.history_session_id.is_none());
    let state = invoke("managed_get", &json!({"session_id":reference.session_id})).unwrap();
    assert_eq!(
        state["runtime_capabilities"]["execution_access"],
        "read_only"
    );
    assert_eq!(
        state["runtime_capabilities"]["supports_turn_interrupt"],
        false
    );
    assert_eq!(
        state["runtime_capabilities"]["supports_image_context"],
        false
    );
    let settings = invoke(
        "managed_settings",
        &json!({"session_id":reference.session_id}),
    )
    .unwrap();
    assert_eq!(settings["execution_access"], "read_only");
    assert_eq!(settings["state"], "unavailable");
    assert!(!super::runtime::controller::is_available(
        provider, &workspace
    ));
}

#[test]
fn external_dsh_offline_settings_and_status_use_the_same_immutable_native_access() {
    let mut environment = Environment::new();
    let absent = environment.root.join("no-official-installation");
    for name in ["LOCALAPPDATA", "ProgramFiles"] {
        environment.set(name, absent.clone().into_os_string());
    }
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    let provider = super::runtime::deepseek_harness::PROVIDER;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    for mode in ["read_only", "workspace_write", "full_access"] {
        assert_eq!(
            super::provider::creation_access(provider, Some(mode))
                .unwrap()
                .as_deref(),
            Some(mode)
        );
        let reference = super::register_managed_session(
            &ledger,
            provider,
            &workspace,
            None,
            &format!("offline-dsh-{mode}"),
            Some(mode),
        )
        .unwrap();
        for _ in 0..2 {
            let state = invoke("managed_get", &json!({"session_id":reference.session_id})).unwrap();
            let settings = invoke(
                "managed_settings",
                &json!({"session_id":reference.session_id}),
            )
            .unwrap();
            assert_eq!(state["runtime_capabilities"]["execution_access"], mode);
            assert_eq!(settings["execution_access"], mode);
            assert_eq!(settings["state"], "unavailable");
            assert_eq!(state["turn_state"]["as_of_sequence"], 0);
        }
        assert!(!super::runtime::controller::is_available(
            provider, &workspace
        ));
    }
    let invalid = invoke(
        "managed_create",
        &json!({"workspace_root":workspace,"runtime_provider":provider,"execution_access":"workspace_tools","request_id":"dsh-invalid-native-mode"}),
    );
    assert!(invalid
        .unwrap_err()
        .to_string()
        .contains("DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE"));
    assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 3);
}

#[test]
fn claude_native_permissions_are_projected_from_durable_binding_without_a_controller() {
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    for mode in [None, Some("read_only"), Some("full_access")] {
        let native = super::runtime::claude::new_native_id().unwrap();
        let reference = super::register_managed_session(
            &ledger,
            "personal.claude",
            &workspace,
            None,
            &native,
            mode,
        )
        .unwrap();
        let expected = mode.unwrap_or(super::runtime::claude::EXECUTION_ACCESS);
        for _ in 0..2 {
            let status =
                invoke("managed_get", &json!({"session_id":reference.session_id})).unwrap();
            let settings = invoke(
                "managed_settings",
                &json!({"session_id":reference.session_id}),
            )
            .unwrap();
            assert_eq!(status["runtime_capabilities"]["execution_access"], expected);
            assert_eq!(settings["execution_access"], expected);
            assert_eq!(status["turn_state"]["as_of_sequence"], 0);
            assert!(!super::runtime::controller::is_available(
                "personal.claude",
                &workspace
            ));
        }
        let other = if mode == Some("full_access") {
            "read_only"
        } else {
            "full_access"
        };
        assert!(super::register_managed_session(
            &ledger,
            "personal.claude",
            &workspace,
            None,
            &native,
            Some(other)
        )
        .is_err());
    }
    let invalid = invoke(
        "managed_create",
        &json!({"workspace_root":workspace,"runtime_provider":"personal.claude","execution_access":"workspace_write","request_id":"claude-unsupported-mode"}),
    );
    assert!(invalid
        .unwrap_err()
        .to_string()
        .contains("CLAUDE_EXECUTION_ACCESS_UNAVAILABLE"));
    assert!(ledger
        .session_request("claude-unsupported-mode")
        .unwrap()
        .is_none());
}

#[test]
fn opencode_binding_access_history_and_unavailable_runtime_stay_provider_scoped() {
    let mut environment = Environment::new();
    let missing = environment.root.join("missing-opencode.exe");
    environment.set(
        "HIMIND_ACP_STDIO_PROFILES_JSON",
        json!({"opencode":{"executable":missing,"args":["acp"]}})
            .to_string()
            .into(),
    );
    let provider = crate::runtime::acp::managed::OPENCODE_PROVIDER;
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    assert!(super::provider::supported(provider));
    for mode in [None, Some("read_only"), Some("full_access")] {
        assert_eq!(
            super::provider::creation_access(provider, mode)
                .unwrap()
                .as_deref(),
            mode
        );
        let native = format!("offline-opencode-{}", mode.unwrap_or("legacy"));
        let reference =
            super::register_managed_session(&ledger, provider, &workspace, None, &native, mode)
                .unwrap();
        assert_eq!(
            reference.history_session_id.as_deref(),
            Some(format!("opencode:{native}").as_str())
        );
        let state = invoke("managed_get", &json!({"session_id":reference.session_id})).unwrap();
        let settings = invoke(
            "managed_settings",
            &json!({"session_id":reference.session_id}),
        )
        .unwrap();
        for value in [&state["runtime_capabilities"], &settings] {
            assert_eq!(value["execution_access"], mode.unwrap_or("read_only"));
        }
        assert_eq!(
            state["runtime_capabilities"]["supports_turn_interrupt"],
            false
        );
        assert_eq!(settings["state"], "unavailable");
        assert_eq!(settings["runtime_provider"], provider);
        assert_eq!(state["turn_state"]["as_of_sequence"], 0);
    }
    for mode in ["workspace_write", "workspace_tools", "text_suggestions"] {
        let error = invoke("managed_create", &json!({"workspace_root":workspace,"runtime_provider":provider,"execution_access":mode})).unwrap_err().to_string();
        assert!(error.contains(if mode == "workspace_write" {
            "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
        } else {
            "OPENCODE_EXECUTION_ACCESS_UNAVAILABLE"
        }));
    }
    assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 3);
    assert!(!super::runtime::controller::is_available(
        provider, &workspace
    ));
}

struct Environment {
    root: PathBuf,
    previous: Vec<(&'static str, Option<OsString>)>,
}

impl Environment {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "himind-managed-public-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut environment = Self {
            root,
            previous: Vec::new(),
        };
        for (name, value) in [
            (
                "HIMIND_AGENT_HOME",
                environment.root.clone().into_os_string(),
            ),
            ("HIMIND_AGENT_PROFILE", OsString::from(PROFILE)),
            (
                "HIMIND_WORKSPACE_REGISTRY_FILE",
                environment.root.join("registry.json").into_os_string(),
            ),
        ] {
            environment.set(name, value);
        }
        assert_eq!(crate::store::paths::agent_home(), environment.root);
        assert_eq!(crate::store::paths::profile_name(), PROFILE);
        environment
    }

    fn set(&mut self, name: &'static str, value: OsString) {
        self.previous.push((name, std::env::var_os(name)));
        std::env::set_var(name, value);
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for (name, value) in self.previous.iter().rev() {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct PublishedHost(Child);

impl Drop for PublishedHost {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn managed_model_settings_offline_is_explicit_and_does_not_create_a_controller() {
    let environment = Environment::new();
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let reference = super::runtime::control::SessionRuntimeReference::new_managed(
        crate::runtime::PROVIDER_CODEX,
        "offline-native",
        Some(workspace.clone()),
        None,
    )
    .unwrap();
    ledger.register_session_binding(&reference).unwrap();
    let result = invoke(
        "managed_settings",
        &json!({"session_id":reference.session_id}),
    )
    .unwrap();
    assert_eq!(result["state"], "unavailable");
    assert!(result["current_model"].is_null());
    assert!(result["new_conversation_default"].is_null());
    assert!(!super::runtime::controller::is_available(
        crate::runtime::PROVIDER_CODEX,
        &workspace
    ));
    assert!(invoke("managed_settings", &json!({"session_id":"native-id"})).is_err());
    assert!(invoke(
        "managed_settings",
        &json!({"session_id":reference.session_id,"config":{"model":"unsafe-write"}})
    )
    .is_err());
}

#[test]
fn managed_catalog_filters_project_descendants_workspace_and_reads_safe_titles_offline() {
    let environment = Environment::new();
    crate::workspace_registry::Registry::update(|registry| {
        for (id, parent) in [("parent", None), ("child", Some("parent")), ("other", None)] {
            registry
                .projects
                .push(crate::workspace_registry::RegistryProject {
                    id: id.into(),
                    name: id.into(),
                    parent_id: parent.unwrap_or_default().into(),
                    ..Default::default()
                });
        }
        Ok(())
    })
    .unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let mut references = Vec::new();
    for (project, native) in [("parent", "one"), ("child", "two"), ("other", "three")] {
        let workspace = crate::workspace_registry::normalize_path(
            &environment.root.join(project).to_string_lossy(),
        )
        .unwrap();
        let reference = super::runtime::control::SessionRuntimeReference::new_managed(
            "personal.codex",
            native,
            Some(workspace),
            Some(project.into()),
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        references.push(reference);
    }
    ledger
        .append_session_event(&super::runtime::events::SessionRuntimeEvent {
            runtime_provider: "personal.codex".into(),
            provider_session_id: "two".into(),
            provider_event_id: "user-one".into(),
            provider_sequence: None,
            turn_id: Some("turn-one".into()),
            event_type: "message.user".into(),
            occurred_at_ms: None,
            payload: json!({"content":"第二个项目的会话\n只显示标题","private":"not a title"}),
        })
        .unwrap();
    let own = invoke("managed_list", &json!({"project_id":"parent"})).unwrap();
    assert_eq!(own["total"], 1);
    let scoped = invoke(
        "managed_list",
        &json!({"project_id":"parent","include_children":true,"limit":1}),
    )
    .unwrap();
    assert_eq!(scoped["total"], 2);
    assert_eq!(scoped["next_cursor"], "1");
    let filtered = invoke(
        "managed_list",
        &json!({"workspace_root":references[1].workspace_ref}),
    )
    .unwrap();
    assert_eq!(
        filtered["sessions"][0]["session_id"],
        references[1].session_id
    );
    assert_eq!(
        filtered["summaries"][&references[1].session_id]["title"],
        "第二个项目的会话\n只显示标题"
    );
    assert!(!filtered.to_string().contains("not a title"));
    assert!(invoke("managed_list", &json!({"project_id":"missing"})).is_err());
    assert!(invoke("managed_list", &json!({"include_children":true})).is_err());
    let id = &references[1].session_id;
    let original = invoke("managed_events", &json!({"session_id":id})).unwrap();
    invoke(
        "managed_update",
        &json!({"session_id":id,"title":"整理后的中文会话","pinned":true,"archived":true}),
    )
    .unwrap();
    let archived = invoke(
        "managed_list",
        &json!({"project_id":"parent","include_children":true,"archived":true,"query":"中文"}),
    )
    .unwrap();
    assert_eq!(archived["total"], 1);
    assert_eq!(
        archived["sessions"][0],
        serde_json::to_value(&references[1]).unwrap()
    );
    assert_eq!(archived["summaries"][id]["pinned"], true);
    assert_eq!(
        invoke(
            "managed_list",
            &json!({"project_id":"parent","include_children":true,"archived":false})
        )
        .unwrap()["total"],
        1
    );
    invoke(
        "managed_update",
        &json!({"session_id":id,"title":"","archived":false}),
    )
    .unwrap();
    assert_eq!(
        invoke("managed_events", &json!({"session_id":id})).unwrap()["events"],
        original["events"]
    );
    let recent = invoke(
        "managed_events",
        &json!({"session_id":id,"direction":"latest","limit":1}),
    )
    .unwrap();
    assert_eq!(recent["events"], original["events"]);
    assert_eq!(recent["has_previous"], false);
    let before = invoke(
        "managed_events",
        &json!({"session_id":id,"direction":"before","cursor":recent["previous_cursor"]}),
    )
    .unwrap();
    assert_eq!(before["events"], json!([]));
    assert!(invoke("managed_events",&json!({"session_id":references[0].session_id,"direction":"before","cursor":recent["previous_cursor"]})).is_err());
    assert!(invoke(
        "managed_events",
        &json!({"session_id":id,"direction":"before"})
    )
    .is_err());
    assert!(invoke(
        "managed_events",
        &json!({"session_id":id,"direction":"latest","cursor":recent["cursor"]})
    )
    .is_err());
    assert!(invoke("managed_update", &json!({"session_id":id})).is_err());
}

#[test]
#[ignore = "requires isolated Codex and OpenCode profiles and a loopback model fixture"]
fn isolated_native_executor_switch_keeps_conversation_and_first_request_identity() {
    use crate::store::acp_profiles::{self, AcpRuntimeProfileRecord};
    use crate::store::local_runs::LocalRunLedger;

    let fixture = PathBuf::from(std::env::var_os("HIMIND_SWITCH_FIXTURE").expect("fixture root"));
    let codex_home = PathBuf::from(std::env::var_os("CODEX_HOME").expect("isolated Codex profile"));
    assert!(fixture.is_absolute() && codex_home.starts_with(&fixture));
    assert!(codex_home.join("config.toml").is_file());
    let model_config = std::env::var("OPENCODE_CONFIG_CONTENT").unwrap();
    assert!(
        model_config.contains("http://127.0.0.1:") && model_config.contains("fixture/himind-probe")
    );
    let executable = std::env::var("HIMIND_SWITCH_OPENCODE_EXE").unwrap();
    let interaction_mode = std::env::var("HIMIND_SWITCH_WAIT_INPUT").unwrap_or_default();
    let approval = interaction_mode == "approval";

    let mut environment = Environment::new();
    let opencode = crate::runtime::acp::managed::OPENCODE_PROVIDER;
    let codex = crate::runtime::PROVIDER_CODEX;
    environment.set("HIMIND_ACP_STDIO_PROFILES_JSON", "{}".into());
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    let created = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":codex,
            "execution_access":if approval { "workspace_write" } else { "read_only" },
            "request_id":"fixture-dialogue-create"
        }),
    )
    .unwrap();
    let root = created["session"]["session_id"].as_str().unwrap();
    let ledger = LocalRunLedger::open_default().unwrap();
    let preview = |provider| {
        super::switch_executor::selection(
            "executor.preview",
            json!({
                "session_id":root,"provider":provider
            }),
        )
    };
    let confirm = |provider, handoff: &str, proof: &Value| {
        super::switch_executor::selection(
            "executor.select",
            json!({
                "session_id":root,"provider":provider,"handoff":handoff,
                "execution_access":proof["access"],"preview_token":proof["preview_token"]
            }),
        )
    };
    if !approval {
        assert!(preview(opencode).is_err());
    }
    assert!(ledger.session_switch(root).unwrap().is_none());
    acp_profiles::upsert(AcpRuntimeProfileRecord {
        provider_id: opencode.into(),
        display_name: "Isolated OpenCode".into(),
        executable,
        args: vec!["acp".into()],
        env: Default::default(),
        version: "2.4.4".into(),
        permission_policy: "prompt".into(),
        follow_desktop_updates: None,
        enabled: true,
    })
    .unwrap();

    let enqueue = |request, content| {
        invoke(
            "managed_send",
            &json!({"session_id":root,"request_id":request,"content":content}),
        )
    };
    let finish = |segment: &str, request: &str| {
        advance_conversation(segment).unwrap();
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let receipt = ledger.session_request(request).unwrap().unwrap();
            let state = ledger.session_turn_state(segment).unwrap();
            assert_ne!(receipt.state, "rejected", "{receipt:?}");
            assert_ne!(state["outcome"], "turn.failed", "{state}");
            if receipt.state == "accepted" && state["outcome"] == "turn.completed" {
                advance_conversation(segment).unwrap();
                return;
            }
            assert!(Instant::now() < deadline, "{receipt:?} {state}");
            std::thread::sleep(Duration::from_millis(40));
        }
    };
    if approval {
        enqueue(
            "fixture-original",
            "Run the single isolated approval command.",
        )
        .unwrap();
        advance_conversation(root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let (turn, interaction) = loop {
            let state = ledger.session_turn_state(root).unwrap();
            if let Some(turn) = state["active_turn"]
                .as_str()
                .filter(|turn| !turn.is_empty())
            {
                if let Ok(items) = super::runtime::codex::question_snapshot(&workspace, root, turn)
                {
                    if let Some(id) = items[0]["id"].as_str() {
                        let detail = items[0]["approval"]["detail"].as_str().unwrap();
                        assert!(
                            detail.contains("HIMIND_SWITCH_APPROVAL_FIXTURE"),
                            "{detail}"
                        );
                        break (turn.to_owned(), id.to_owned());
                    }
                }
            }
            assert!(
                state["outcome"] != "turn.failed" && Instant::now() < deadline,
                "{state}"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.session_turn_state(root).unwrap()["active_turn"],
            turn
        );
        assert_eq!(preview(opencode).unwrap_err(), "SESSION_SWITCH_DRAIN_QUEUE");
        assert!(reopened.session_switch(root).unwrap().is_none());
        assert!(reopened.current_session_segment(root).unwrap().is_none());
        let mut answer = json!({
            "operation":"question.answer","session_id":root,"turn_id":"stale-turn",
            "interaction_id":interaction,"decision":"accept"
        });
        let control = |input| super::runtime::codex::question_control(&workspace, input);
        assert!(control(answer.clone()).is_err());
        answer["turn_id"] = json!(turn);
        assert_eq!(control(answer.clone()).unwrap()["submitted"], true);
        assert!(control(answer).is_err());
        finish(root, "fixture-original");
        assert_eq!(
            reopened.session_execution_access(root).unwrap().as_deref(),
            Some("workspace_write")
        );
        let completed = reopened.list_session_events(root, 0, 100).unwrap().0;
        assert_eq!(
            completed
                .iter()
                .filter(|row| row.event.event_type == "turn.completed")
                .count(),
            1
        );
        return;
    }
    enqueue("fixture-original", "Reply from the original thread.").unwrap();
    assert_eq!(preview(opencode).unwrap_err(), "SESSION_SWITCH_DRAIN_QUEUE");
    assert!(ledger.current_session_segment(root).unwrap().is_none());
    if interaction_mode == "question" {
        advance_conversation(root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let (turn, interaction) = loop {
            let state = ledger.session_turn_state(root).unwrap();
            let turn = state["active_turn"].as_str().unwrap();
            if !turn.is_empty() {
                if let Ok(items) = super::runtime::codex::question_snapshot(&workspace, root, turn)
                {
                    if let Some(id) = items[0]["id"].as_str() {
                        assert_eq!(items[0]["questions"][0]["id"], "fixture_direction");
                        break (turn.to_string(), id.to_string());
                    }
                }
            }
            assert!(Instant::now() < deadline, "{state}");
            std::thread::sleep(Duration::from_millis(50));
        };
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert!(reopened.session_switch(root).unwrap().is_none());
        assert_eq!(
            reopened.session_turn_state(root).unwrap()["active_turn"],
            turn
        );
        assert_eq!(preview(opencode).unwrap_err(), "SESSION_SWITCH_DRAIN_QUEUE");
        assert!(reopened.current_session_segment(root).unwrap().is_none());
        super::runtime::codex::question_control(
            &workspace,
            json!({
                "operation":"question.answer","session_id":root,"turn_id":turn,
                "interaction_id":interaction,"answers":{"fixture_direction":"Current workspace"}
            }),
        )
        .unwrap();
    }
    finish(root, "fixture-original");
    let open_preview = preview(opencode).unwrap();
    assert_eq!(open_preview["access"], "read_only");
    assert_eq!(open_preview["workspace"], workspace);
    assert!(confirm(
        opencode,
        "Unconfirmed context.",
        &json!({"access":"full_access","preview_token":open_preview["preview_token"]})
    )
    .is_err());
    confirm(opencode, "Confirmed context for OpenCode.", &open_preview).unwrap();

    for (provider, request, prompt) in [
        (
            opencode,
            "fixture-switch-to-open",
            "Reply through OpenCode.",
        ),
        (
            codex,
            "fixture-switch-back-to-codex",
            "Reply through the new Codex thread.",
        ),
    ] {
        if provider == codex {
            let codex_preview = preview(codex).unwrap();
            confirm(codex, "Confirmed context for Codex.", &codex_preview).unwrap();
        }
        let admission = enqueue(request, prompt).unwrap();
        assert_eq!(admission["session"]["session_id"], root);
        let segment = ledger.current_session_segment(root).unwrap().unwrap();
        let reference = ledger
            .get_public_session_binding(&segment)
            .unwrap()
            .unwrap();
        assert_eq!(reference.runtime_provider, provider);
        assert_eq!(reference.workspace_ref.as_deref(), Some(workspace.as_str()));
        assert_eq!(
            ledger
                .session_execution_access(&segment)
                .unwrap()
                .as_deref(),
            Some("read_only")
        );
        finish(&segment, request);
        let replay = enqueue(request, prompt).unwrap();
        assert_eq!(
            replay["inbox_item"]["item_id"],
            admission["inbox_item"]["item_id"]
        );
        assert!(enqueue(request, "Changed text for an existing request.").is_err());
    }
    let reopened = LocalRunLedger::open_default().unwrap();
    let segments = reopened.conversation_segments(root).unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0]["provider"], opencode);
    assert_eq!(segments[1]["provider"], codex);
    assert_ne!(
        segments[1]["native_session_id"],
        created["session"]["provider_session_id"]
    );
    let events = reopened.list_session_events(root, 0, 100).unwrap().0;
    assert_eq!(
        events
            .iter()
            .filter(|row| row.event.event_type == "host.executor.switched")
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|row| row.event.event_type == "turn.completed")
            .count(),
        3
    );
    assert_eq!(
        invoke("managed_get", &json!({"session_id":root})).unwrap()["session"]["session_id"],
        root
    );
}

#[test]
#[ignore = "uses an isolated Codex app-server profile with a loopback image endpoint"]
fn isolated_native_codex_image_recovers_on_the_bound_route() {
    use crate::store::{ai_services, local_runs::LocalRunLedger};
    use base64::Engine as _;

    let fixture = PathBuf::from(std::env::var_os("HIMIND_IMAGE_FIXTURE").expect("fixture root"));
    let codex_home = PathBuf::from(std::env::var_os("CODEX_HOME").expect("isolated Codex profile"));
    let endpoint = std::env::var("HIMIND_IMAGE_FIXTURE_ENDPOINT").unwrap();
    assert!(fixture.is_absolute() && codex_home.starts_with(&fixture));
    assert!(endpoint.starts_with("http://127.0.0.1:") && codex_home.join("config.toml").is_file());
    let environment = Environment::new();
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    for (service, model) in [
        ("image-unsupported", "fixture-image-unsupported"),
        ("image-supported", "fixture-image-supported"),
        ("image-rebind", "fixture-image-rebound"),
    ] {
        ai_services::upsert(serde_json::from_value(json!({
            "id":service,"display_name":service,"base_url":endpoint,"protocol":"openai-responses",
            "model":model,"models":[model],"api_key":"local-image-fixture-key"
        })).unwrap()).unwrap();
    }
    let created = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":"personal.codex",
            "execution_access":"read_only","request_id":"fixture-image-create"
        }),
    )
    .unwrap();
    let root = created["session"]["session_id"].as_str().unwrap();
    let ledger = LocalRunLedger::open_default().unwrap();
    let select = |service, model| {
        super::desktop_session_service(
            "service.select",
            json!({
                "session_id":root,"service_id":service,"model_id":model
            }),
        )
        .unwrap();
    };
    let paste = || {
        let example = include_bytes!("../../docs/ui-reviews/conversation-v03/sample-build.png");
        let png = base64::engine::general_purpose::STANDARD.encode(example);
        super::runtime::codex_images::paste(root, &png).unwrap()
    };
    let enqueue = |request, message, grant: &Value| {
        let input = json!({
            "session_id":root,"request_id":request,"content":message,"image_grant_id":grant["id"],
        });
        let admission = invoke("managed_send", &input).unwrap();
        assert_eq!(admission["session"]["session_id"], root);
        assert_eq!(admission["delivery_state"], "queued");
        assert_eq!(invoke("managed_send", &input).unwrap()["created"], false);
        admission
    };
    let finish = |request, outcome| {
        let active = super::active_desktop_session(root).unwrap();
        advance_conversation(&active).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let active = super::active_desktop_session(root).unwrap();
            let receipt = ledger.session_request(request).unwrap().unwrap();
            let state = ledger.session_turn_state(&active).unwrap();
            assert_ne!(receipt.state, "rejected", "{receipt:?}");
            if receipt.state == "accepted"
                && receipt.payload["turn_id"] == state["turn_id"]
                && state["active_turn"] == ""
                && state["outcome"] == outcome
            {
                advance_conversation(&active).unwrap();
                return state;
            }
            assert!(Instant::now() < deadline, "{receipt:?} {state}");
            std::thread::sleep(Duration::from_millis(35));
        }
    };

    select("image-unsupported", "fixture-image-unsupported");
    let initial = enqueue("fixture-image-first", "First image fixture.", &paste());
    select("image-supported", "fixture-image-supported");
    let failed = finish("fixture-image-first", "turn.failed");
    assert_eq!(failed["failure"]["kind"], "image_input_unsupported");
    let status = invoke("managed_get", &json!({"session_id":root})).unwrap();
    assert_eq!(
        status["runtime_capabilities"]["supports_image_context"],
        true
    );
    assert_eq!(status["inbox"]["items"][0]["image_recoverable"], true);
    let item = initial["inbox_item"]["item_id"].as_str().unwrap();
    let restored = super::restore_desktop_inbox_image(root, item, 1).unwrap();
    enqueue(
        "fixture-image-recovered",
        "Recovered image fixture.",
        &restored,
    );
    finish("fixture-image-recovered", "turn.completed");

    select("image-unsupported", "fixture-image-unsupported");
    let rebound = enqueue("fixture-image-rebind", "Rebound image fixture.", &paste());
    select("image-rebind", "fixture-image-rebound");
    super::desktop_session_service(
        "service.apply",
        json!({
            "session_id":root,"item_id":rebound["inbox_item"]["item_id"],"revision":1,
        }),
    )
    .unwrap();
    finish("fixture-image-rebind", "turn.completed");
    let active = super::active_desktop_session(root).unwrap();
    assert_eq!(
        ledger.session_execution_access(&active).unwrap().as_deref(),
        Some("read_only")
    );
    let events = ledger.list_session_events(root, 0, 100).unwrap().0;
    assert_eq!(
        events
            .iter()
            .filter(|row| row.event.event_type == "turn.completed")
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|row| row.event.event_type == "message.user"
                && row.event.payload["image_count"] == 1)
            .count(),
        3
    );
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("data:image/"));
}

#[test]
#[ignore = "uses the explicitly selected real Codex model service"]
fn live_codex_managed_side_chat_inherits_context_and_returns_only_child_results() {
    let model = std::env::var("HIMIND_LIVE_CODEX_MODEL").expect("set the approved model ID");
    let environment = Environment::new();
    let workspace =
        crate::workspace_registry::normalize_path(&environment.root.to_string_lossy()).unwrap();
    crate::workspace_registry::Registry::update(|registry| {
        registry
            .projects
            .push(crate::workspace_registry::RegistryProject {
                id: "side-chat-project".into(),
                name: "Side chat test".into(),
                ..Default::default()
            });
        registry
            .workspaces
            .push(crate::workspace_registry::RegistryWorkspace {
                id: "side-chat-workspace".into(),
                project_id: "side-chat-project".into(),
                path: workspace.clone(),
                ..Default::default()
            });
        Ok(())
    })
    .unwrap();
    let parent = invoke("managed_create", &json!({
        "workspace_root":workspace,"project_id":"side-chat-project","runtime_provider":"personal.codex",
        "execution_access":"read_only","request_id":"live-side-parent-create"
    })).unwrap();
    let parent_id = parent["session"]["session_id"].as_str().unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let run = |id: &str, request: &str, content: &str| {
        let admission = invoke(
            "managed_send",
            &json!({
                "session_id":id,"request_id":request,"content":content,"model_id":model
            }),
        )
        .unwrap();
        assert_eq!(admission["delivery_state"], "queued");
        advance_conversation(id).unwrap();
        let turn = invoke("managed_request_get", &json!({"request_id":request})).unwrap()
            ["request"]["payload"]["turn_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
            if rows.iter().any(|row| {
                row.event.turn_id.as_deref() == Some(&turn)
                    && row.event.event_type == "turn.completed"
            }) {
                advance_conversation(id).unwrap();
                break (turn, rows);
            }
            assert!(Instant::now() < deadline, "native round did not complete");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let (inherited, parent_rows) = run(parent_id, "live-side-parent-first",
        "For this session remember the phrase PARENT-ORCHID-47. Reply with only READY. Use no tools.");
    let request = "live-side-child-create";
    let child = super::create_conversation_side_chat(parent_id, request).unwrap();
    assert_eq!(
        super::create_conversation_side_chat(parent_id, request).unwrap(),
        child
    );
    assert_eq!(super::requests::reconcile(&ledger, request).unwrap(), child);
    let child_id = child["session"]["session_id"].as_str().unwrap();
    assert_ne!(parent_id, child_id);
    let state = invoke("managed_get", &json!({"session_id":child_id})).unwrap();
    assert_eq!(state["side_chat"]["source_session_id"], parent_id);
    assert_eq!(state["side_chat"]["inherited_turn_count"], 1);
    assert_eq!(
        ledger
            .session_execution_access(child_id)
            .unwrap()
            .as_deref(),
        Some("read_only")
    );
    super::provider::reconcile(
        &ledger,
        &ledger
            .get_public_session_binding(child_id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(ledger
        .list_session_events(child_id, 0, 10)
        .unwrap()
        .0
        .is_empty());
    let (turn, child_rows) = run(child_id, "live-side-child-first",
        "Reply with only the phrase I previously asked you to remember, followed by /CHILD. Use no tools.");
    assert!(child_rows
        .iter()
        .all(|row| row.event.turn_id.as_deref() != Some(inherited.as_str())));
    let assistant = child_rows
        .iter()
        .rev()
        .find(|row| {
            row.event.event_type == "message.assistant"
                && row.event.turn_id.as_deref() == Some(turn.as_str())
                && row.event.payload["content"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
        })
        .unwrap();
    let result = super::conversation_side_chat_result(child_id, assistant.sequence).unwrap();
    assert_eq!(result["source_session_id"], parent_id);
    assert_eq!(
        result["content"].as_str().unwrap().trim(),
        "PARENT-ORCHID-47/CHILD"
    );
    assert!(super::conversation_side_chat_result(parent_id, assistant.sequence).is_err());
    assert_eq!(
        ledger
            .list_session_events(parent_id, 0, 100)
            .unwrap()
            .0
            .len(),
        parent_rows.len()
    );
    println!("registered native side chat, inherited one turn, reconciled original receipt, selected child result without mutating parent");
    let (later, _) = run(
        parent_id,
        "live-side-parent-second",
        "Reply with exactly LATER. Use no tools.",
    );
    assert_eq!(
        super::fork_conversation(parent_id, "live-fork-invalid", "missing-turn").unwrap_err(),
        "SESSION_FORK_TURN_UNAVAILABLE"
    );
    let request = "live-native-fork-create";
    let branch = super::fork_conversation(parent_id, request, &inherited).unwrap();
    assert_eq!(
        super::fork_conversation(parent_id, request, &inherited).unwrap(),
        branch
    );
    assert!(super::fork_conversation(parent_id, request, &later).is_err());
    let branch_id = branch["session"]["session_id"].as_str().unwrap();
    assert_ne!(child_id, branch_id);
    let status = invoke("managed_get", &json!({"session_id":branch_id})).unwrap();
    assert!(status["side_chat"]["source_session_id"].is_null());
    assert_eq!(status["side_chat"]["source_branch_id"], parent_id);
    assert_eq!(status["runtime_capabilities"]["supports_native_fork"], true);
    let rows = ledger.list_session_events(branch_id, 0, 100).unwrap().0;
    assert!(rows.iter().any(|row| row.event.event_type == "message.user"
        && row.event.payload["content"]
            .as_str()
            .is_some_and(|content| content.contains("PARENT-ORCHID-47"))));
    assert!(rows
        .iter()
        .all(|row| row.event.turn_id.as_deref() == Some(inherited.as_str())));
    assert_ne!(inherited, later);
    println!("created independent branch with visible history ending at the selected native turn");
    let request = "live-native-revert-parent";
    let reverted = super::revert_conversation(parent_id, request, Some(&later)).unwrap();
    assert_eq!(reverted["removed_count"], 1);
    assert_eq!(
        super::revert_conversation(parent_id, request, None).unwrap(),
        reverted
    );
    assert_eq!(
        super::revert_conversation(parent_id, request, Some(&later)).unwrap(),
        reverted
    );
    let page = invoke(
        "managed_events",
        &json!({"session_id":parent_id,"direction":"latest"}),
    )
    .unwrap();
    assert_eq!(page["history_revision"], 1);
    assert_eq!(page["turn_state"]["turn_id"], inherited);
    assert!(page["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["event"]["turn_id"] != later));
    assert_eq!(ledger.history_revert_request(parent_id).unwrap(), None);
    println!("reverted the exact native turn, kept the prior turn visible, and reused the settled request");
}

#[test]
#[ignore = "uses the explicitly selected real Codex model service"]
fn live_codex_promotes_queued_text_to_the_precise_active_turn() {
    let model = std::env::var("HIMIND_LIVE_CODEX_MODEL").expect("set the approved model ID");
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let session = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":"personal.codex",
            "execution_access":"read_only","request_id":"live-promote-create"
        }),
    )
    .unwrap();
    let id = session["session"]["session_id"].as_str().unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let send = |request: &str, content: &str| {
        invoke(
            "managed_send",
            &json!({
                "session_id":id,"request_id":request,"content":content,"model_id":model
            }),
        )
        .unwrap()
    };
    let original = "Call the shell tool now to run Start-Sleep -Seconds 12; Write-Output READY exactly once in the current PowerShell session. Do not use a nested shell, and do not read or write files. Wait for the command's output before replying. If an update arrives during the wait, follow the update for your final reply. Otherwise reply with ORIGINAL.";
    assert_eq!(
        send("live-promote-original", original)["delivery_state"],
        "queued"
    );
    advance_conversation(id).unwrap();
    let receipt = invoke(
        "managed_request_get",
        &json!({"request_id":"live-promote-original"}),
    )
    .unwrap();
    let turn = receipt["request"]["payload"]["turn_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
        if rows.iter().any(|row| {
            row.event.event_type == "tool.started" && row.event.turn_id.as_deref() == Some(turn)
        }) {
            break;
        }
        assert_eq!(
            ledger.session_turn_state(id).unwrap()["active_turn"],
            turn,
            "turn ended while waiting for the tool"
        );
        assert!(Instant::now() < deadline, "native tool start not observed");
        std::thread::sleep(Duration::from_millis(100));
    }
    let admission = send("live-promote-followup", "Update for the running turn. After the command finishes, reply with exactly PROMOTED-ONCE.");
    let item = admission["inbox_item"]["item_id"].as_str().unwrap();
    let revision = admission["inbox_item"]["revision"].as_u64().unwrap();
    let promoted = super::promote_conversation_inbox_steer(id, item, revision, turn).unwrap();
    assert_eq!(promoted["turn_id"], turn);
    assert_eq!(promoted["operation"], "steer");
    assert_eq!(
        super::promote_conversation_inbox_steer(id, item, revision, turn).unwrap(),
        promoted
    );
    let persisted = invoke(
        "managed_request_get",
        &json!({"request_id":"live-promote-followup"}),
    )
    .unwrap();
    assert_eq!(persisted["request"]["state"], "promoted");
    assert_eq!(
        persisted["request"]["payload"]["steer_request_id"],
        promoted["request_id"]
    );
    println!("native Codex accepted the exact turn and the original queue item settled once");
    let deadline = Instant::now() + Duration::from_secs(210);
    let mut next_check = Instant::now() + Duration::from_secs(20);
    loop {
        let state = ledger.session_turn_state(id).unwrap();
        if state["active_turn"] == "" {
            assert_eq!(state["outcome"], "turn.completed");
            let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
            assert!(rows
                .iter()
                .any(|row| row.event.event_type == "message.assistant"
                    && row.event.turn_id.as_deref() == Some(turn)
                    && row.event.payload["content"]
                        .as_str()
                        .is_some_and(|text| text.trim() == "PROMOTED-ONCE")));
            assert_eq!(
                rows.iter()
                    .filter(|row| row.event.event_type == "turn.started")
                    .count(),
                1
            );
            break;
        }
        if Instant::now() >= next_check {
            let refreshed = invoke("managed_reconcile", &json!({"session_id":id}));
            let prompt_count = super::runtime::codex::question_control(
                &workspace,
                json!({"operation":"question.list","session_id":id,"turn_id":turn}),
            )
            .ok()
            .and_then(|value| value.as_array().map(Vec::len));
            let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
            let kinds = rows
                .iter()
                .map(|row| row.event.event_type.as_str())
                .collect::<Vec<_>>();
            let marker = rows.iter().any(|row| {
                row.event.event_type == "message.assistant"
                    && row.event.payload["content"]
                        .as_str()
                        .is_some_and(|text| text.trim() == "PROMOTED-ONCE")
            });
            println!("native observation check: synced={} pending_inputs={prompt_count:?} expected_reply_seen={marker} events={kinds:?}", refreshed.is_ok());
            next_check = Instant::now() + Duration::from_secs(20);
        }
        assert!(
            Instant::now() < deadline,
            "native promoted turn did not settle"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    advance_conversation(id).unwrap();
    println!("native Codex accepted the original queued message as exact-turn steer, completed once, and settled the original queue item");
}

#[test]
#[ignore = "uses the explicitly selected true local Claude Code account"]
fn live_claude_accepts_a_reviewed_context_handoff_and_finishes() {
    accept_reviewed_handoff("personal.claude", "live-claude");
}

#[test]
#[ignore = "uses the explicitly selected true local Claude Code account"]
fn live_claude_managed_native_approval_and_question() {
    use super::runtime::claude::question_control;
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let created = invoke(
        "managed_create",
        &json!({"workspace_root":workspace,
        "runtime_provider":"personal.claude","execution_access":"approval_required",
        "request_id":"live-claude-native-interaction-create"}),
    )
    .unwrap();
    let id = created["session"]["session_id"].as_str().unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let request = "live-claude-native-interaction-send";
    let admission = invoke("managed_send", &json!({"session_id":id,"request_id":request,
        "content":"Use Bash exactly once to echo HIMIND_CLAUDE_APPROVAL. Then use AskUserQuestion to ask whether to retain this sample. Finally reply CLAUDE-INTERACTION-DONE. Use no other tools."})).unwrap();
    assert_eq!(admission["delivery_state"], "queued");
    advance_conversation(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut handled = HashSet::new();
    let mut tool = false;
    let mut question = false;
    loop {
        let state = ledger.session_turn_state(id).unwrap();
        if let Some(turn) = state["active_turn"]
            .as_str()
            .filter(|turn| !turn.is_empty())
        {
            if let Some(items) = question_control(
                &workspace,
                json!({"operation":"question.list","session_id":id,"turn_id":turn}),
            )
            .ok()
            .and_then(|list| list.as_array().cloned())
            {
                for item in items {
                    let interaction = item["id"].as_str().unwrap();
                    if !handled.insert(interaction.to_owned()) {
                        continue;
                    }
                    let mut answer = json!({"operation":"question.answer","session_id":id,"turn_id":turn,"interaction_id":interaction});
                    if item["approval"].is_object() {
                        assert!(item["approval"]["detail"]
                            .as_str()
                            .unwrap()
                            .contains("HIMIND_CLAUDE_APPROVAL"));
                        answer["decision"] = json!("accept");
                        tool = true;
                    } else {
                        let answers = item["questions"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|item| {
                                (
                                    item["id"].as_str().unwrap().to_owned(),
                                    item["options"][0]["label"].clone(),
                                )
                            })
                            .collect::<serde_json::Map<_, _>>();
                        assert!(!answers.is_empty());
                        answer["answers"] = json!(answers);
                        question = true;
                    }
                    assert_eq!(
                        question_control(&workspace, answer.clone()).unwrap()["submitted"],
                        true
                    );
                    assert_eq!(
                        question_control(&workspace, answer).unwrap_err(),
                        "SESSION_INTERACTION_EXPIRED"
                    );
                }
            }
        } else if state["outcome"] == "turn.completed" {
            assert!(
                tool && question,
                "native approval and answer must both occur before completion"
            );
            break;
        } else if state["outcome"]
            .as_str()
            .is_some_and(|outcome| !outcome.is_empty())
        {
            panic!(
                "Claude native interaction stopped with {}",
                state["outcome"]
            );
        }
        assert!(
            Instant::now() < deadline,
            "Claude native interaction did not finish"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    advance_conversation(id).unwrap();
    assert_eq!(
        invoke("managed_request_get", &json!({"request_id":request})).unwrap()["result"]["state"],
        "completed"
    );
    println!("Native managed Claude handled command approval and AskUserQuestion in the original durable request");
}

#[test]
#[ignore = "uses the configured official DeepSeek Harness and its selected service"]
fn live_deepseek_harness_accepts_a_reviewed_context_handoff_and_finishes() {
    accept_reviewed_handoff("acp.deepseek-harness", "live-deepseek");
}

#[test]
#[ignore = "uses the explicitly selected OpenCode CLI with an isolated runtime environment"]
fn live_opencode_managed_session_reads_advertised_commands() {
    let cli =
        std::env::var_os("HIMIND_LIVE_OPENCODE_EXE").expect("select an installed OpenCode CLI");
    let approval = std::env::var("HIMIND_LIVE_OPENCODE_APPROVAL").as_deref() == Ok("1");
    let mut environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let mut profile_env = serde_json::Map::new();
    for key in ["CONFIG", "DATA", "CACHE", "STATE"] {
        let isolated = environment.root.join(key.to_ascii_lowercase());
        std::fs::create_dir_all(&isolated).unwrap();
        profile_env.insert(format!("XDG_{key}_HOME"), json!(isolated));
    }
    for key in [
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_DEFAULT_PLUGINS",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
    ] {
        profile_env.insert(key.into(), json!("true"));
    }
    let test_model = std::env::var_os("HIMIND_LIVE_OPENCODE_SOURCE_FILE").map(|source| {
        let config: Value = serde_json::from_slice(&std::fs::read(source).unwrap()).unwrap();
        let route = config["provider"]["himind"]
            .as_object()
            .expect("the selected config must contain a HiMind model source");
        let model = std::env::var("HIMIND_LIVE_OPENCODE_MODEL")
            .expect("select a model from the registered HiMind route");
        assert!(
            route["models"].get(&model).is_some(),
            "the selected model must belong to the registered source"
        );
        profile_env.insert(
            "OPENCODE_CONFIG_CONTENT".into(),
            json!(json!({"provider":{"himind":route}}).to_string()),
        );
        format!("himind/{model}")
    });
    environment.set(
        "HIMIND_ACP_STDIO_PROFILES_JSON",
        json!({"opencode":{
            "executable":PathBuf::from(cli),"args":["acp"],"env":profile_env,
            "permission_policy":if approval { "prompt" } else { "deny" }
        }})
        .to_string()
        .into(),
    );
    let created = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":"acp.opencode",
            "execution_access":if approval { "full_access" } else { "read_only" },"request_id":"live-opencode-catalog-create"
        }),
    )
    .unwrap();
    let id = created["session"]["session_id"].as_str().unwrap();
    if approval {
        live_opencode_approval(
            &workspace,
            id,
            &test_model.expect("select the existing HiMind model route"),
        );
        return;
    }
    let catalog = conversation_acp_command(id, None).unwrap();
    let entries = catalog.as_array().unwrap();
    assert!(
        !entries.is_empty(),
        "this installed OpenCode did not advertise any supported commands"
    );
    println!(
        "managed OpenCode session resumed with {} advertised commands",
        entries.len()
    );
    if let Some(model) = test_model {
        let adopted = invoke(
            "managed_model_update",
            &json!({"session_id":id,"model_id":model}),
        )
        .unwrap();
        assert_eq!(adopted["current_model_id"], model);
        println!("managed OpenCode selected the explicitly configured HiMind model {model}");
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        send_and_verify_handoff(
            &ledger,
            id,
            "live-opencode-handoff-send",
            "acp.opencode",
            Some(&model),
        );
        let catalog = conversation_acp_command(id, None).unwrap();
        let revision = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "compact")
            .and_then(|entry| entry["revision"].as_str())
            .expect("OpenCode advertises /compact");
        let request = "live-opencode-native-compact";
        let admission =
            conversation_acp_command(id, Some((request, "/compact", revision, Some(&model))))
                .unwrap();
        assert_eq!(admission["delivery_state"], "queued");
        assert!(admission["turn_id"].is_null());
        assert_eq!(admission["inbox_item"]["native_command"], "acp");
        advance_conversation(id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let result = invoke("managed_request_get", &json!({"request_id":request})).unwrap();
            if result["result"]["state"] == "completed" {
                let turn = result["admission"]["inbox_item"]["turn_id"]
                    .as_str()
                    .unwrap();
                let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
                assert!(rows
                    .iter()
                    .any(|row| row.event.turn_id.as_deref() == Some(turn)
                        && row.event.event_type == "message.user"
                        && row.event.payload["content"] == "/compact"));
                assert!(
                    !rows
                        .iter()
                        .any(|row| row.event.turn_id.as_deref() == Some(turn)
                            && row.event.event_type == "message.assistant"),
                    "native /compact returns without chat output"
                );
                break;
            }
            assert!(
                !matches!(
                    result["result"]["state"].as_str(),
                    Some("failed" | "rejected" | "delivery_unknown")
                ) && Instant::now() < deadline,
                "native /compact did not settle successfully"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        advance_conversation(id).unwrap();
        println!("managed OpenCode native /compact settled the same durable command once");
    }
}

fn live_opencode_approval(workspace: &str, id: &str, model: &str) {
    use super::runtime::deepseek_harness::question_control;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let request = "workbench-native-approval";
    let response = invoke("managed_send", &json!({"session_id":id,"request_id":request,"model_id":model,
        "content":"Use one terminal command to echo HIMIND_MANAGED_APPROVED. Use no other tool. When it completes, reply MANAGED-APPROVAL-DONE."})).unwrap();
    assert_eq!(response["delivery_state"], "queued");
    advance_conversation(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(100);
    let (turn, interaction) = loop {
        let state = ledger.session_turn_state(id).unwrap();
        if let Some(turn) = state["active_turn"]
            .as_str()
            .filter(|turn| !turn.is_empty())
        {
            let list = question_control(
                workspace,
                json!({"operation":"question.list","session_id":id,"turn_id":turn}),
            );
            if let Some(items) = list.ok().and_then(|list| list.as_array().cloned()) {
                if let Some(item) = items.first() {
                    assert!(item["approval"]["detail"]
                        .as_str()
                        .unwrap()
                        .contains("HIMIND_MANAGED_APPROVED"));
                    break (turn.to_owned(), item["id"].as_str().unwrap().to_owned());
                }
            }
        } else if state["outcome"]
            .as_str()
            .is_some_and(|outcome| !outcome.is_empty())
        {
            panic!(
                "OpenCode settled before producing an approval: {}",
                state["outcome"]
            );
        }
        assert!(
            Instant::now() < deadline,
            "OpenCode never requested approval"
        );
        std::thread::sleep(Duration::from_millis(150));
    };
    let decision = json!({"operation":"question.answer","session_id":id,"turn_id":turn,"interaction_id":interaction,"decision":"accept"});
    let mut wrong_turn = decision.clone();
    wrong_turn["turn_id"] = json!("stale-turn");
    assert_eq!(
        question_control(workspace, wrong_turn).unwrap_err(),
        "SESSION_INTERACTION_EXPIRED"
    );
    assert_eq!(
        question_control(workspace, decision.clone()).unwrap()["submitted"],
        true
    );
    assert_eq!(
        question_control(workspace, decision).unwrap_err(),
        "SESSION_INTERACTION_EXPIRED"
    );
    loop {
        advance_conversation(id).ok();
        let status = invoke("managed_request_get", &json!({"request_id":request})).unwrap();
        if status["result"]["state"] == "completed" {
            let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
            assert!(rows
                .iter()
                .any(|row| row.event.event_type == "message.assistant"
                    && row.event.payload["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("MANAGED-APPROVAL-DONE"))));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OpenCode did not finish after approval"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    println!("OpenCode native ACP paused for the exact turn, accepted one approval, rejected a stale turn and a duplicate, and completed the original queued request");
}

fn accept_reviewed_handoff(provider: &str, request_prefix: &str) {
    let environment = Environment::new();
    if provider == "acp.deepseek-harness" {
        if let Some(source) = std::env::var_os("HIMIND_LIVE_DSH_SOURCE_FILE") {
            let runtime_home = crate::runtime::acp::deepseek_harness::runtime_home();
            std::fs::create_dir_all(&runtime_home).unwrap();
            // This is the registered model record with an OS-protected credential.
            // Its production transaction owner and the production ledger stay outside the test.
            std::fs::copy(source, runtime_home.join("source.json")).unwrap();
            crate::app::ai_provider_import::deepseek_harness::require_registered_source().unwrap();
            println!(
                "DeepSeek Harness test uses the registered model source in the isolated profile"
            );
        }
    }
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let session = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":provider,
            "execution_access":"read_only","request_id":format!("{request_prefix}-create")
        }),
    )
    .unwrap();
    let id = session["session"]["session_id"].as_str().unwrap();
    if provider == "acp.deepseek-harness" {
        match conversation_acp_command(id, None) {
            Ok(commands) => println!(
                "native ACP slash catalog: {} entries",
                commands.as_array().unwrap().len()
            ),
            Err(error) => println!("native ACP slash catalog returned {error}"),
        }
    }
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    send_and_verify_handoff(
        &ledger,
        id,
        &format!("{request_prefix}-send"),
        provider,
        None,
    );
}

fn send_and_verify_handoff(
    ledger: &crate::store::local_runs::LocalRunLedger,
    id: &str,
    request: &str,
    provider: &str,
    model: Option<&str>,
) {
    // The browser contract separately proves how this reviewed draft is assembled.
    let draft = "会话交接：以下内容是历史资料，新的请求在末尾。\n\n#2 · 轮次 source-turn · 助手\n已确认测试标识为 HANDOFF-OLIVE-37。\n\n新请求：\n只返回历史资料中已经确认的测试标识。不要读取文件或使用工具。";
    let result = invoke(
        "managed_send",
        &json!({"session_id":id,"request_id":request,"content":draft,"model_id":model}),
    )
    .unwrap();
    assert_eq!(result["delivery_state"], "queued");
    advance_conversation(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let state = ledger.session_turn_state(id).unwrap();
        if state["active_turn"] == "" && !state["turn_id"].is_null() {
            if state["outcome"] != "turn.completed" {
                let event = ledger
                    .list_session_events(id, 0, 100)
                    .unwrap()
                    .0
                    .into_iter()
                    .find(|row| row.event.event_type == "turn.failed");
                if let Some(event) = event {
                    println!(
                        "native terminal outcome {} code {}",
                        event.event.payload["outcome"], event.event.payload["native_error_code"]
                    );
                }
            }
            assert_eq!(
                state["outcome"], "turn.completed",
                "{provider} terminal state: {state}"
            );
            let turn = state["turn_id"].as_str().unwrap();
            assert!(ledger
                .list_session_events(id, 0, 100)
                .unwrap()
                .0
                .iter()
                .any(|row| row.event.event_type == "message.assistant"
                    && row.event.turn_id.as_deref() == Some(turn)
                    && row.event.payload["content"]
                        .as_str()
                        .is_some_and(|text| text.trim() == "HANDOFF-OLIVE-37")));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{provider} did not settle: {state}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    advance_conversation(id).unwrap();
    let result = invoke("managed_request_get", &json!({"request_id":request})).unwrap();
    assert_eq!(result["result"]["state"], "completed");
    println!("{provider} accepted the reviewed draft through the standard queue and returned its expected marker");
}

#[test]
#[ignore = "runs one real model turn using the explicitly selected Codex model service"]
fn live_codex_managed_question_completes_through_configured_service() {
    let model = std::env::var("HIMIND_LIVE_CODEX_MODEL").expect("set the approved model ID");
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let session = invoke(
        "managed_create",
        &json!({
            "workspace_root":workspace,"runtime_provider":"personal.codex",
            "execution_access":"read_only","request_id":"live-codex-question-create"
        }),
    )
    .expect("create with the real Codex app-server");
    let id = session["session"]["session_id"].as_str().unwrap();
    let request = "live-codex-question-turn";
    let prompt = "This is a consented test of the native request_user_input UI. Before giving any text answer, call request_user_input once. Ask me to choose between the options Indigo and Amber for this test. Wait for my tool response. After the tool responds, reply with only HIMIND-QUESTION- followed by the selected option in uppercase. Do not run commands, use other tools, or read files.";
    let admission = invoke(
        "managed_send",
        &json!({
            "session_id":id,"content":prompt,"request_id":request,"model_id":model
        }),
    )
    .expect("durable send admission");
    assert_eq!(admission["delivery_state"], "queued");
    assert!(admission["turn_id"].is_null());
    advance_conversation(id).expect("configured model accepts the dispatched request");
    let receipt = invoke("managed_request_get", &json!({"request_id":request})).unwrap();
    assert_eq!(receipt["request"]["state"], "accepted");
    let turn = receipt["request"]["payload"]["turn_id"]
        .as_str()
        .expect("native turn receipt");
    println!("native accepted session={id} turn={turn} request={request} model={model}");

    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    let answer = loop {
        let list = json!({"operation":"question.list","session_id":id,"turn_id":turn});
        if let Ok(pending) = super::runtime::codex::question_control(&workspace, list) {
            if let Some(question) = pending.as_array().and_then(|items| items.first()) {
                let fields = question["questions"].as_array().unwrap();
                assert_eq!(fields.len(), 1);
                let field = fields.first().unwrap();
                assert_eq!(field["secret"], false);
                let option = field["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find_map(|option| {
                        option["label"]
                            .as_str()
                            .filter(|name| name.eq_ignore_ascii_case("Indigo"))
                    })
                    .expect("model provided the requested option");
                let field_id = field["id"].as_str().unwrap();
                break json!({"operation":"question.answer","session_id":id,"turn_id":turn,
                    "interaction_id":question["id"],"answers":{(field_id):option}});
            }
        }
        let state = ledger.session_turn_state(id).unwrap();
        assert_eq!(
            state["active_turn"], turn,
            "turn ended without native interaction: {state}"
        );
        assert!(Instant::now() < deadline, "no native interaction observed");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(
        super::runtime::codex::question_control(&workspace, answer.clone()).unwrap()["submitted"],
        true
    );
    assert!(super::runtime::codex::question_control(&workspace, answer).is_err());
    println!("native single-choice question answered once");

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let state = ledger.session_turn_state(id).unwrap();
        if state["active_turn"] == "" {
            assert_eq!(
                state["outcome"], "turn.completed",
                "native terminal state: {state}"
            );
            let records = ledger.list_session_events(id, 0, 100).unwrap().0;
            assert!(records
                .iter()
                .any(|record| record.event.turn_id.as_deref() == Some(turn)
                    && record.event.event_type == "message.assistant"
                    && record.event.payload["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("HIMIND-QUESTION-INDIGO"))));
            advance_conversation(id).expect("observe original queued request settling");
            let settled = invoke("managed_request_get", &json!({"request_id":request})).unwrap();
            assert_eq!(settled["result"]["state"], "completed");
            println!("native final answer settled original turn with the expected marker");
            break;
        }
        assert!(Instant::now() < deadline, "native turn did not settle");
        std::thread::sleep(Duration::from_millis(200));
    }
    let command = "live-codex-compact";
    assert_eq!(
        super::compact_conversation(id, command).unwrap()["delivery_state"],
        "queued"
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        advance_conversation(id).unwrap();
        let result = invoke("managed_request_get", &json!({"request_id":command})).unwrap();
        if result["result"]["state"] == "completed" {
            let compact_turn = result["request"]["payload"]["turn_id"].as_str().unwrap();
            assert_ne!(compact_turn, turn);
            let rows = ledger.list_session_events(id, 0, 100).unwrap().0;
            assert!(rows
                .iter()
                .any(|row| row.event.turn_id.as_deref() == Some(compact_turn)
                    && row.event.event_type == "context.compaction.completed"));
            assert!(!rows
                .iter()
                .any(|row| row.event.turn_id.as_deref() == Some(compact_turn)
                    && row.event.event_type == "message.user"));
            println!("real compact turn {compact_turn} completed without creating a user message");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "real compact did not settle: {result}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn public_codex_interactions_are_answered_once_through_the_bound_native_owner() {
    let environment = Environment::new();
    let workspace = environment.root.join("codex-question");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = crate::extension_workspace::display_path(&workspace);
    let mut owner = PublishedHost(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_service::runtime::codex::tests::controller_fixture_child",
            ])
            .env("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE", &workspace)
            .env("HIMIND_CODEX_FIXTURE_ACCESS", "workspace_write")
            .env("HIMIND_CODEX_FIXTURE_QUEUED_MODEL", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !super::runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, &workspace) {
        assert!(owner.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let created = invoke("managed_create", &json!({"workspace_root":workspace,
        "runtime_provider":"personal.codex","execution_access":"workspace_write","request_id":"fixture-question-create"})).unwrap();
    let id = created["session"]["session_id"].as_str().unwrap();
    invoke(
        "managed_send",
        &json!({"session_id":id,"content":"fixture question","request_id":"fixture-question-send"}),
    )
    .unwrap();
    advance_conversation(id).unwrap();
    let list = json!({"operation":"question.list","session_id":id,"turn_id":"native-turn-1"});
    let deadline = Instant::now() + Duration::from_secs(8);
    let question = loop {
        if let Ok(result) = super::runtime::codex::question_control(&workspace, list.clone()) {
            if let Some(question) = result.get(0) {
                break question.clone();
            }
        }
        assert!(Instant::now() < deadline, "native question was not visible");
        std::thread::sleep(Duration::from_millis(40));
    };
    let mut answer = json!({"operation":"question.answer","session_id":id,"turn_id":"wrong-turn",
        "interaction_id":question["id"],"answers":{"direction":"Review"}});
    assert!(super::runtime::codex::question_control(&workspace, answer.clone()).is_err());
    answer["turn_id"] = json!("native-turn-1");
    assert_eq!(
        super::runtime::codex::question_control(&workspace, answer.clone()).unwrap()["submitted"],
        true
    );
    assert!(super::runtime::codex::question_control(&workspace, answer).is_err());
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let page = ledger.session_event_window(id, 0, "after", 20).unwrap();
        let events = page["events"].as_array().unwrap();
        if events
            .iter()
            .any(|row| row["event"]["event_type"] == "turn.completed")
        {
            assert_eq!(
                events
                    .iter()
                    .filter(|row| row["event"]["payload"]["content"] == "answered in HiMind")
                    .count(),
                1
            );
            break;
        }
        assert!(Instant::now() < deadline, "native turn did not complete");
        std::thread::sleep(Duration::from_millis(40));
    }
    invoke(
        "managed_send",
        &json!({"session_id":id,"content":"fixture approval","request_id":"fixture-approval-send"}),
    )
    .unwrap();
    advance_conversation(id).unwrap();
    let list = json!({"operation":"question.list","session_id":id,"turn_id":"native-turn-2"});
    let deadline = Instant::now() + Duration::from_secs(8);
    let approval = loop {
        if let Ok(result) = super::runtime::codex::question_control(&workspace, list.clone()) {
            if let Some(approval) = result.get(0) {
                break approval.clone();
            }
        }
        assert!(Instant::now() < deadline, "native approval was not visible");
        std::thread::sleep(Duration::from_millis(40));
    };
    assert_eq!(approval["approval"]["detail"], "git status --short");
    let mut decision = json!({"operation":"question.answer","session_id":id,"turn_id":"native-turn-2",
        "interaction_id":approval["id"],"decision":"acceptForSession"});
    assert!(super::runtime::codex::question_control(&workspace, decision.clone()).is_err());
    decision["decision"] = json!("decline");
    assert_eq!(
        super::runtime::codex::question_control(&workspace, decision.clone()).unwrap()["submitted"],
        true
    );
    assert!(super::runtime::codex::question_control(&workspace, decision).is_err());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let page = ledger.session_event_window(id, 0, "after", 30).unwrap();
        if page["turn_state"]["outcome"] == "turn.completed"
            && page["turn_state"]["turn_id"] == "native-turn-2"
        {
            assert!(page["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["event"]["payload"]["content"] == "command declined in HiMind"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native approval turn did not complete"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    advance_conversation(id).unwrap();
    let compact_id = "fixture-native-compact";
    let compact = super::compact_conversation(id, compact_id).unwrap();
    assert_eq!(compact["inbox_item"]["native_command"], "compact");
    assert!(compact["turn_id"].is_null());
    assert_eq!(
        super::compact_conversation(id, compact_id).unwrap()["created"],
        false
    );
    assert_eq!(
        super::compact_conversation(id, "fixture-duplicate-compact")
            .unwrap_err()
            .to_string(),
        "SESSION_COMPACTION_BUSY"
    );
    let pending_id = "fixture-post-compact-send";
    invoke(
        "managed_send",
        &json!({"session_id":id,"request_id":pending_id,"content":"send after compaction"}),
    )
    .unwrap();
    advance_conversation(id).unwrap();
    let accepted = invoke("managed_request_get", &json!({"request_id":compact_id})).unwrap();
    assert_eq!(accepted["request"]["operation"], "compact");
    assert!(accepted["request"]["payload"]["turn_id"].is_null());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        advance_conversation(id).unwrap();
        let result = invoke("managed_request_get", &json!({"request_id":compact_id})).unwrap();
        if result["result"]["state"] == "completed" {
            assert_eq!(result["request"]["payload"]["turn_id"], "native-turn-3");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "compaction did not settle: {result}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let events = ledger.list_session_events(id, 0, 100).unwrap().0;
    let compact_completed = events
        .iter()
        .find(|row| row.event.event_type == "context.compaction.completed")
        .unwrap()
        .sequence;
    assert!(!events
        .iter()
        .any(|row| row.event.turn_id.as_deref() == Some("native-turn-3")
            && row.event.event_type == "message.user"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        advance_conversation(id).unwrap();
        let events = ledger.list_session_events(id, 0, 100).unwrap().0;
        if let Some(after) = events.iter().find(|row| {
            row.event.turn_id.as_deref() == Some("native-turn-4")
                && row.event.event_type == "turn.started"
        }) {
            assert!(after.sequence > compact_completed);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the next FIFO item did not start"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn compaction_lost_reply_requires_native_evidence_before_fifo_resumes() {
    use super::runtime::events::SessionRuntimeEvent;
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let reference = super::register_managed_session(
        &ledger,
        "personal.codex",
        &workspace,
        None,
        "fixture-compaction-recovery",
        None,
    )
    .unwrap();
    let id = &reference.session_id;
    let append = |turn: &str, event_type: &str| {
        ledger
            .append_session_event(&SessionRuntimeEvent {
                runtime_provider: reference.runtime_provider.clone(),
                provider_session_id: reference.provider_session_id.clone(),
                provider_event_id: format!("{turn}-{event_type}"),
                provider_sequence: None,
                turn_id: Some(turn.into()),
                event_type: event_type.into(),
                occurred_at_ms: None,
                payload: json!({}),
            })
            .unwrap()
            .unwrap();
    };
    append("older", "turn.started");
    append("older", "context.compaction.completed");
    append("older", "turn.completed");
    let command = "fixture-lost-compaction";
    let context = json!({"native_command":"compact"});
    let first = super::requests::enqueue(
        &ledger,
        &reference,
        "/compact",
        Some(command),
        None,
        &context,
    )
    .unwrap();
    let item = first["inbox_item"]["item_id"].as_str().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(
        ledger
            .claim_next_managed_session_inbox_item(id, "first-worker", now, 120, true)
            .unwrap()
            .unwrap()
            .item_id,
        item
    );
    ledger.prepare_managed_compaction(id, command).unwrap();
    ledger
        .settle_managed_session_inbox_claim(
            id,
            item,
            "first-worker",
            "delivery_unknown",
            None,
            None,
        )
        .unwrap();
    let later = "fixture-later-message";
    super::requests::enqueue(
        &ledger,
        &reference,
        "after compact",
        Some(later),
        None,
        &json!({}),
    )
    .unwrap();

    let reopened = crate::store::local_runs::LocalRunLedger::new(ledger.path().to_path_buf());
    let record = reopened.session_request(command).unwrap().unwrap();
    assert_eq!(
        super::requests::reconcile_compaction(&reopened, &record, false).unwrap()["request"]
            ["state"],
        "indeterminate"
    );
    assert!(reopened
        .claim_next_managed_session_inbox_item(id, "second-worker", now, 120, true)
        .unwrap()
        .is_none());
    assert!(reopened.resume_managed_session_inbox(id).is_err());
    append("new", "turn.started");
    append("new", "context.compaction.started");
    assert_eq!(
        super::requests::reconcile_compaction(&reopened, &record, false).unwrap()["result"]
            ["state"],
        "running"
    );
    assert!(reopened
        .claim_next_managed_session_inbox_item(id, "second-worker", now, 120, true)
        .unwrap()
        .is_none());
    append("new", "context.compaction.completed");
    append("new", "turn.completed");
    let accepted = reopened.session_request(command).unwrap().unwrap();
    assert_eq!(
        super::requests::reconcile_compaction(&reopened, &accepted, false).unwrap()["result"]
            ["state"],
        "completed"
    );
    assert_eq!(
        reopened
            .claim_next_managed_session_inbox_item(id, "second-worker", now, 120, true)
            .unwrap()
            .unwrap()
            .request_id,
        later
    );
}

#[test]
fn plugin_codex_question_is_bound_to_the_accepted_inbox_request() {
    let environment = Environment::new();
    let root = environment.root.join("plugin-codex-question");
    std::fs::create_dir_all(&root).unwrap();
    let workspace = crate::extension_workspace::display_path(&root);
    let mut owner = PublishedHost(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_service::runtime::codex::tests::controller_fixture_child",
            ])
            .env("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE", &workspace)
            .env("HIMIND_CODEX_EXPECT_PLUGIN_QUESTIONS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !super::runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, &workspace) {
        assert!(owner.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let prefix = crate::app::plugin_conversation::REQUEST_PREFIX;
    let created = invoke(
        "managed_create",
        &json!({"workspace_root":workspace,
        "runtime_provider":"personal.codex","execution_access":"text_suggestions",
        "request_id":format!("{prefix}question-fixture-create")}),
    )
    .unwrap();
    let reference: super::runtime::control::SessionRuntimeReference =
        serde_json::from_value(created["session"].clone()).unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let id = &reference.session_id;
    let request = format!("{prefix}question-fixture-send");
    ledger
        .enqueue_managed_session_message(
            id,
            &request,
            &"b".repeat(64),
            "fixture question",
            None,
            &json!({"plugin_id":"com.test.fixture"}),
        )
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let claim = ledger
        .claim_next_managed_session_inbox_item(id, "plugin-fixture-worker", now, 120, true)
        .unwrap()
        .unwrap();
    let acknowledgement = super::provider::command(
        &reference,
        "message.inject",
        &json!({"content":claim.content,"request_id":"fixture-plugin-native-1"}),
    )
    .unwrap();
    let turn = acknowledgement["result"]["value"]["turn_id"]
        .as_str()
        .unwrap();
    let mut list = json!({"operation":"question.list","session_id":id,"turn_id":turn});
    let control = |body| super::runtime::codex::question_control(&workspace, body);
    assert_eq!(
        control(list.clone()).unwrap_err(),
        "SESSION_INTERACTION_UNAVAILABLE"
    );
    list["plugin_request_id"] = json!(request);
    assert_eq!(
        control(list.clone()).unwrap_err(),
        "SESSION_INTERACTION_EXPIRED"
    );
    assert!(ledger.settle_managed_session_inbox_claim(id, &claim.item_id, "plugin-fixture-worker", "accepted", Some(turn),
        Some(&json!({"session":reference,"request_id":request,"provider_request_id":"fixture-plugin-native-1","turn_id":turn}))).unwrap());
    let deadline = Instant::now() + Duration::from_secs(8);
    let interaction = loop {
        if let Ok(result) = control(list.clone()) {
            if let Some(question) = result.get(0) {
                break question["id"].clone();
            }
        }
        assert!(Instant::now() < deadline, "plugin question was not visible");
        std::thread::sleep(Duration::from_millis(40));
    };
    let mut answer = json!({"operation":"question.answer","session_id":id,"turn_id":turn,
        "plugin_request_id":format!("{prefix}foreign-request"),"interaction_id":interaction,"answers":{"direction":"Review"}});
    assert_eq!(
        control(answer.clone()).unwrap_err(),
        "SESSION_INTERACTION_EXPIRED"
    );
    answer["plugin_request_id"] = json!(request);
    assert_eq!(control(answer.clone()).unwrap()["submitted"], true);
    assert_eq!(control(answer).unwrap_err(), "SESSION_INTERACTION_EXPIRED");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let page = ledger.session_event_window(id, 0, "after", 20).unwrap();
        if page["turn_state"]["outcome"] == "turn.completed" {
            assert!(page["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["event"]["payload"]["content"] == "answered in HiMind"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "plugin question did not resume its turn"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn public_codex_sessions_reuse_protected_cross_process_owner_and_persist_native_turn_identity() {
    let environment = Environment::new();
    let workspace = environment.root.join("跨客户端 Codex workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_ref = crate::extension_workspace::display_path(&workspace);
    let mut owner = PublishedHost(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_service::runtime::codex::tests::controller_fixture_child",
                "--nocapture",
            ])
            .env("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE", &workspace_ref)
            .env("HIMIND_CODEX_FIXTURE_QUEUED_MODEL", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !super::runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, &workspace_ref)
    {
        assert!(
            owner.0.try_wait().unwrap().is_none(),
            "fixture owner exited"
        );
        assert!(
            Instant::now() < deadline,
            "fixture owner did not publish protected control"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let created=invoke("managed_create",&json!({"workspace_root":workspace_ref,"runtime_provider":"personal.codex","request_id":"cross-client-create"})).unwrap();
    assert_eq!(created["session"]["runtime_provider"], "personal.codex");
    assert_eq!(
        created["session"]["history_session_id"],
        "codex:fixture-native"
    );
    let id = created["session"]["session_id"].as_str().unwrap();
    let first = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"first","request_id":"cross-client-first"}),
    )
    .unwrap();
    assert_eq!(first["delivery_state"], "queued");
    assert!(first["turn_id"].is_null());
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        Default::default(),
    );
    let supervisor = crate::app::conversation_worker::start(gateway, false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let accepted_first = loop {
        let request = invoke(
            "managed_request_get",
            &json!({"request_id":"cross-client-first"}),
        )
        .unwrap();
        if request["request"]["state"] == "accepted" {
            break request;
        }
        assert!(Instant::now() < deadline, "{request}");
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(supervisor);
    assert_eq!(
        accepted_first["request"]["payload"]["turn_id"],
        "native-turn-1"
    );
    let duplicate = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"first","request_id":"cross-client-first"}),
    )
    .unwrap();
    assert_eq!(
        duplicate["inbox_item"]["item_id"],
        first["inbox_item"]["item_id"]
    );
    assert_eq!(duplicate["created"], false);
    let steer = json!({
        "session_id": id,
        "content": "append to the first turn",
        "request_id": "cross-client-steer",
        "expected_turn_id": "native-turn-1",
    });
    let appended = invoke("managed_steer", &steer).unwrap();
    assert_eq!(appended["session"]["session_id"], id);
    assert_eq!(appended["turn_id"], "native-turn-1");
    assert_eq!(appended["operation"], "steer");
    assert_eq!(invoke("managed_steer", &steer).unwrap(), appended);

    let uncertain = json!({
        "session_id": id,
        "content": "accepted without valid receipt",
        "request_id": "cross-client-uncertain-steer",
        "expected_turn_id": "native-turn-1",
    });
    assert!(invoke("managed_steer", &uncertain)
        .unwrap_err()
        .to_string()
        .starts_with("SESSION_STEER_OUTCOME_UNCERTAIN:"));
    assert_eq!(
        invoke("managed_steer", &uncertain).unwrap_err().to_string(),
        "SESSION_REQUEST_INDETERMINATE:cross-client-uncertain-steer"
    );
    let recovered = invoke(
        "managed_request_reconcile",
        &json!({"request_id":"cross-client-uncertain-steer"}),
    )
    .unwrap();
    assert_eq!(recovered["turn_id"], "native-turn-1");
    assert_eq!(recovered["operation"], "steer");
    assert_eq!(invoke("managed_steer", &uncertain).unwrap(), recovered);

    assert!(invoke(
        "managed_interrupt",
        &json!({"session_id":id,"expected_turn_id":"older-turn"})
    )
    .is_err());
    invoke(
        "managed_interrupt",
        &json!({"session_id":id,"expected_turn_id":"native-turn-1"}),
    )
    .unwrap();
    invoke("managed_reconcile", &json!({"session_id":id})).unwrap();
    let paused = invoke("managed_inbox_list", &json!({"session_id":id})).unwrap();
    assert_eq!(paused["paused_reason"], "interrupted");
    let second = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"second","request_id":"cross-client-second"}),
    )
    .unwrap();
    assert_eq!(second["delivery_state"], "queued");
    assert!(second["turn_id"].is_null());
    let canceled = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"cancel this","request_id":"cross-client-cancel"}),
    )
    .unwrap();
    advance_conversation(id).unwrap();
    assert_eq!(
        invoke(
            "managed_request_get",
            &json!({"request_id":"cross-client-second"})
        )
        .unwrap()["request"]["state"],
        "queued"
    );
    assert_eq!(
        invoke("managed_update", &json!({"session_id":id,"deleted":true}))
            .unwrap_err()
            .to_string(),
        "SESSION_DELETE_BUSY"
    );
    invoke(
        "managed_inbox_cancel",
        &json!({"session_id":id,"item_id":canceled["inbox_item"]["item_id"],"revision":1}),
    )
    .unwrap();
    invoke("managed_inbox_resume", &json!({"session_id":id})).unwrap();
    advance_conversation(id).unwrap();
    invoke("managed_reconcile", &json!({"session_id":id})).unwrap();
    let second_result = invoke(
        "managed_request_get",
        &json!({"request_id":"cross-client-second"}),
    )
    .unwrap();
    assert_eq!(
        second_result["request"]["payload"]["turn_id"],
        "native-turn-2"
    );
    let snapshot = invoke("managed_snapshot", &json!({"session_id":id})).unwrap();
    let messages = snapshot["snapshot"]["result"]["value"]["messages"]
        .as_array()
        .unwrap();
    assert_eq!(messages.len(), 5);
    let request = invoke(
        "managed_request_get",
        &json!({"request_id":"cross-client-first"}),
    )
    .unwrap();
    // Recovery projects failed deliveries only. This first turn was canceled,
    // so the public contract must include an explicit empty recovery result.
    assert!(request.get("recovery_message").is_some());
    assert!(request["recovery_message"].is_null());
    assert_eq!(
        request["request"]["payload"],
        accepted_first["request"]["payload"]
    );
    for content in [&steer["content"], &uncertain["content"]] {
        let matching: Vec<_> = messages
            .iter()
            .filter(|message| &message["content"] == content)
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0]["turn_id"], "native-turn-1");
    }
    let capabilities =
        invoke("managed_get", &json!({"session_id":id})).unwrap()["runtime_capabilities"].clone();
    assert_eq!(capabilities["supports_turn_interrupt"], true);
    assert_eq!(capabilities["supports_turn_steer"], true);
    assert_eq!(capabilities["supports_message_queue"], true);
    assert_eq!(capabilities["supports_image_context"], cfg!(windows));
    let events = invoke("managed_events", &json!({"session_id":id})).unwrap();
    assert_eq!(events["events"].as_array().unwrap().len(), 9);
    owner.0.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    assert!(owner.0.wait().unwrap().success());
    assert!(!super::runtime::controller::is_available(
        crate::runtime::PROVIDER_CODEX,
        &workspace_ref
    ));
    let after_owner_exit = invoke(
        "managed_request_get",
        &json!({"request_id":"cross-client-second"}),
    )
    .unwrap();
    assert_eq!(
        after_owner_exit["request"]["payload"],
        second_result["request"]["payload"]
    );
    let unavailable_capabilities =
        invoke("managed_get", &json!({"session_id":id})).unwrap()["runtime_capabilities"].clone();
    assert_eq!(unavailable_capabilities["supports_turn_interrupt"], false);
    assert_eq!(unavailable_capabilities["supports_turn_steer"], false);
    assert_eq!(
        unavailable_capabilities["supports_image_context"],
        cfg!(windows)
    );
}

#[test]
fn public_codex_foreign_write_lease_is_rejected_persisted_and_not_replayed() {
    let environment = Environment::new();
    let workspace = environment.root.join("Codex public write lease workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_ref = crate::extension_workspace::display_path(&workspace);
    let mut owner = PublishedHost(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_service::runtime::codex::tests::controller_fixture_child",
                "--nocapture",
            ])
            .env("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE", &workspace_ref)
            .env("HIMIND_CODEX_FIXTURE_ACCESS", "full_access")
            .env("HIMIND_CODEX_CONTROLLER_TEST_FOREIGN_LEASE", "1")
            .env("HIMIND_CODEX_FIXTURE_QUEUED_MODEL", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !super::runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, &workspace_ref)
    {
        assert!(owner.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let created = invoke(
        "managed_create",
        &json!({"workspace_root":workspace_ref,
        "runtime_provider":"personal.codex","execution_access":"full_access",
        "request_id":"codex-lease-create"}),
    )
    .unwrap();
    let id = created["session"]["session_id"].as_str().unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let rejected =
        json!({"session_id":id,"content":"must not dispatch","request_id":"codex-lease-rejected"});
    let admission = invoke("managed_send", &rejected).unwrap();
    assert_eq!(admission["delivery_state"], "queued");
    assert_eq!(
        advance_conversation(id).unwrap_err(),
        "CODEX_WORKSPACE_WRITE_BUSY"
    );
    assert_eq!(
        ledger
            .session_request("codex-lease-rejected")
            .unwrap()
            .unwrap()
            .state,
        "rejected"
    );
    assert!(
        invoke("managed_events", &json!({"session_id":id})).unwrap()["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    owner.0.stdin.as_mut().unwrap().write_all(b"r").unwrap();
    let release_deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.join("fixture-foreign-lease-released").is_file() {
        assert!(owner.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < release_deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let duplicate = invoke("managed_send", &rejected).unwrap();
    assert_eq!(
        duplicate["inbox_item"]["item_id"],
        admission["inbox_item"]["item_id"]
    );
    assert_eq!(duplicate["created"], false);
    invoke("managed_inbox_resume", &json!({"session_id":id})).unwrap();
    assert_eq!(
        invoke(
            "managed_request_reconcile",
            &json!({"request_id":"codex-lease-rejected"})
        )
        .unwrap()["request"]["state"],
        "rejected"
    );
    assert!(
        invoke("managed_events", &json!({"session_id":id})).unwrap()["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let accepted = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"first allowed request",
        "request_id":"codex-lease-after-release"}),
    )
    .unwrap();
    assert_eq!(accepted["delivery_state"], "queued");
    advance_conversation(id).unwrap();
    let confirmed = invoke(
        "managed_request_get",
        &json!({"request_id":"codex-lease-after-release"}),
    )
    .unwrap();
    assert_eq!(confirmed["request"]["payload"]["turn_id"], "native-turn-1");
    invoke(
        "managed_interrupt",
        &json!({"session_id":id,"expected_turn_id":"native-turn-1"}),
    )
    .unwrap();
    owner.0.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    assert!(owner.0.wait().unwrap().success());
}

#[test]
fn public_codex_explicit_create_rejection_is_reconcilable_and_a_new_request_can_retry() {
    let environment = Environment::new();
    let workspace = environment.root.join("Codex create rejection workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_ref = crate::extension_workspace::display_path(&workspace);
    let mut owner = PublishedHost(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_service::runtime::codex::tests::controller_fixture_child",
                "--nocapture",
            ])
            .env("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE", &workspace_ref)
            .env("HIMIND_CODEX_CONTROLLER_TEST_REJECT_CREATE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !super::runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, &workspace_ref)
    {
        assert!(
            owner.0.try_wait().unwrap().is_none(),
            "fixture owner exited"
        );
        assert!(
            Instant::now() < deadline,
            "fixture owner did not publish control"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let rejected = json!({
        "workspace_root": workspace_ref,
        "runtime_provider": "personal.codex",
        "request_id": "explicit-create-reject-01"
    });
    assert!(invoke("managed_create", &rejected)
        .unwrap_err()
        .to_string()
        .contains("CODEX_RPC_REJECTED"));
    assert_eq!(
        invoke(
            "managed_request_get",
            &json!({"request_id":"explicit-create-reject-01"})
        )
        .unwrap()["request"]["state"],
        "rejected"
    );
    let reconciliation = invoke(
        "managed_request_reconcile",
        &json!({"request_id":"explicit-create-reject-01"}),
    )
    .unwrap();
    assert_eq!(reconciliation["request"]["state"], "rejected");
    assert!(reconciliation.get("session").is_none());
    assert_eq!(
        invoke("managed_list", &json!({"workspace_root":workspace_ref})).unwrap()["total"],
        0
    );

    let retry = invoke(
        "managed_create",
        &json!({
            "workspace_root": workspace_ref,
            "runtime_provider": "personal.codex",
            "request_id": "explicit-create-retry-02"
        }),
    )
    .unwrap();
    assert_eq!(retry["session"]["runtime_provider"], "personal.codex");
    assert_eq!(
        invoke(
            "managed_request_get",
            &json!({"request_id":"explicit-create-retry-02"})
        )
        .unwrap()["request"]["state"],
        "accepted"
    );

    owner.0.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    assert!(owner.0.wait().unwrap().success());
}

#[test]
fn public_managed_events_cursor_is_session_bound_and_reads_later_appends_offline() {
    let _environment = Environment::new();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let first = super::runtime::control::SessionRuntimeReference::new_managed(
        "himind.builtin",
        "first",
        None,
        None,
    )
    .unwrap();
    let second = super::runtime::control::SessionRuntimeReference::new_managed(
        "himind.builtin",
        "second",
        None,
        None,
    )
    .unwrap();
    ledger.register_session_binding(&first).unwrap();
    ledger.register_session_binding(&second).unwrap();
    let empty = invoke("managed_events", &json!({"session_id":first.session_id})).unwrap();
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["cursor"], format!("{}:0", first.session_id));
    assert_eq!(empty["has_more"], false);
    let mut event = super::runtime::events::SessionRuntimeEvent {
        runtime_provider: "himind.builtin".into(),
        provider_session_id: "first".into(),
        provider_event_id: "start".into(),
        provider_sequence: Some(42),
        turn_id: Some("turn-1".into()),
        event_type: "turn.started".into(),
        occurred_at_ms: Some(123),
        payload: json!({}),
    };
    ledger.append_session_event(&event).unwrap();
    event.provider_event_id = "complete".into();
    event.event_type = "turn.completed".into();
    ledger.append_session_event(&event).unwrap();
    let page = invoke(
        "managed_events",
        &json!({"session_id":first.session_id,"limit":1,"cursor":empty["cursor"]}),
    )
    .unwrap();
    assert_eq!(page["events"][0]["sequence"], 1);
    assert_eq!(page["events"][0]["event"]["provider_sequence"], 42);
    assert_eq!(page["has_more"], true);
    let last = invoke(
        "managed_events",
        &json!({"session_id":first.session_id,"limit":1,"cursor":page["cursor"]}),
    )
    .unwrap();
    assert_eq!(last["events"][0]["sequence"], 2);
    assert_eq!(last["has_more"], false);
    let unchanged = invoke(
        "managed_events",
        &json!({"session_id":first.session_id,"cursor":last["cursor"]}),
    )
    .unwrap();
    assert_eq!(unchanged["events"], json!([]));
    assert_eq!(unchanged["cursor"], last["cursor"]);
    ledger.append_session_event(&event).unwrap();
    event.provider_event_id = "new-turn".into();
    event.event_type = "turn.started".into();
    event.turn_id = Some("turn-2".into());
    ledger.append_session_event(&event).unwrap();
    let appended = invoke(
        "managed_events",
        &json!({"session_id":first.session_id,"cursor":last["cursor"]}),
    )
    .unwrap();
    assert_eq!(appended["events"].as_array().unwrap().len(), 1);
    assert_eq!(appended["events"][0]["sequence"], 3);
    assert_eq!(
        invoke("managed_events", &json!({"session_id":second.session_id})).unwrap()["events"],
        json!([])
    );
    for input in [
        json!({"session_id":second.session_id,"cursor":page["cursor"]}),
        json!({"session_id":first.session_id,"cursor":"invalid"}),
        json!({"session_id":first.session_id,"cursor":format!("{}:{}",first.session_id,u64::MAX)}),
        json!({"session_id":first.session_id,"limit":201}),
        json!({"session_id":first.session_id,"arbitrary_path":"private"}),
        json!({"session_id":"dsh:first"}),
        json!({"session_id":"managed:00000000-0000-4000-8000-000000000000"}),
    ] {
        assert!(invoke("managed_events", &input).is_err(), "{input}");
    }
}

#[test]
fn public_request_lookup_hides_private_create_records() {
    let _environment = Environment::new();
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let request_id = "private-create-lookup-fixture";
    let (_, before) = ledger
        .reserve_session_request(
            request_id,
            crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_CREATE_OPERATION,
            &"a".repeat(64),
            &json!({"private_fixture_payload":true}),
        )
        .unwrap();
    assert!(ledger.session_request(request_id).unwrap().is_some());
    assert_eq!(
        invoke("managed_request_get", &json!({"request_id":request_id}))
            .unwrap_err()
            .to_string(),
        "SESSION_REQUEST_NOT_FOUND"
    );
    assert_eq!(
        serde_json::to_value(ledger.session_request(request_id).unwrap().unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
}

#[test]
fn managed_delete_waits_for_send_and_turn_resolution_then_blocks_new_delivery() {
    let environment = Environment::new();
    let workspace = crate::extension_workspace::display_path(&environment.root);
    let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
    let reference = super::register_managed_session(
        &ledger,
        crate::runtime::PROVIDER_CODEX,
        &workspace,
        None,
        "delete-protection",
        None,
    )
    .unwrap();
    let id = &reference.session_id;
    let delete = || invoke("managed_update", &json!({"session_id":id,"deleted":true}));
    let intent = json!({"session_id":id});
    let prepared = "catalog-send-prepared";
    ledger
        .reserve_session_request(prepared, "send", &"0".repeat(64), &intent)
        .unwrap();
    assert_eq!(delete().unwrap_err().to_string(), "SESSION_DELETE_BUSY");
    ledger
        .update_session_request(prepared, "prepared", "indeterminate", &intent)
        .unwrap();
    assert_eq!(delete().unwrap_err().to_string(), "SESSION_DELETE_BUSY");
    ledger
        .update_session_request(prepared, "indeterminate", "accepted", &intent)
        .unwrap();
    let event = |kind: &str| {
        ledger
            .append_session_event(&super::runtime::events::SessionRuntimeEvent {
                runtime_provider: reference.runtime_provider.clone(),
                provider_session_id: reference.provider_session_id.clone(),
                provider_event_id: kind.into(),
                provider_sequence: None,
                turn_id: Some("in-flight-turn".into()),
                event_type: kind.into(),
                occurred_at_ms: None,
                payload: json!({}),
            })
            .unwrap()
            .unwrap()
    };
    event("turn.started");
    assert_eq!(delete().unwrap_err().to_string(), "SESSION_DELETE_BUSY");
    event("turn.completed");
    assert_eq!(delete().unwrap()["organization"]["deleted"], true);
    let request_id = "catalog-send-after-delete";
    assert_eq!(
        invoke(
            "managed_send",
            &json!({"session_id":id,"content":"No delivery","request_id":request_id}),
        )
        .unwrap_err()
        .to_string(),
        "SESSION_DELETED"
    );
    assert!(ledger.session_request(request_id).unwrap().is_none());
    assert_eq!(
        ledger.session_request(prepared).unwrap().unwrap().state,
        "accepted"
    );
    let page = invoke("managed_events", &json!({"session_id":id})).unwrap();
    assert_eq!(page["turn_state"]["outcome"], "turn.completed");
    assert_eq!(page["events"].as_array().unwrap().len(), 2);
}
