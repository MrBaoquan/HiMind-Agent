//! Public service integration through the real registry, protected host discovery,
//! authenticated loopback HTTP and SQLite. The provider is a protocol fixture.
use super::invoke;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROFILE: &str = "managed-public-protocol-fixture";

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
    assert_eq!(first["turn_id"], "native-turn-1");
    assert_eq!(
        invoke(
            "managed_send",
            &json!({"session_id":id,"content":"first","request_id":"cross-client-first"})
        )
        .unwrap(),
        first
    );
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
    let second = invoke(
        "managed_send",
        &json!({"session_id":id,"content":"second","request_id":"cross-client-second"}),
    )
    .unwrap();
    assert_eq!(second["turn_id"], "native-turn-2");
    invoke("managed_reconcile", &json!({"session_id":id})).unwrap();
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
    assert_eq!(request["request"]["payload"], first);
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
    assert_eq!(capabilities["supports_message_queue"], false);
    assert_eq!(capabilities["supports_image_context"], cfg!(windows));
    let events = invoke("managed_events", &json!({"session_id":id})).unwrap();
    assert_eq!(events["events"].as_array().unwrap().len(), 9);
    owner.0.stdin.as_mut().unwrap().write_all(b"x").unwrap();
    assert!(owner.0.wait().unwrap().success());
    assert!(!super::runtime::controller::is_available(
        crate::runtime::PROVIDER_CODEX,
        &workspace_ref
    ));
    // Accepted receipts remain available after the native owner exits.
    assert_eq!(
        invoke(
            "managed_send",
            &json!({"session_id":id,"content":"second","request_id":"cross-client-second"})
        )
        .unwrap(),
        second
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
    assert_eq!(
        invoke("managed_send", &rejected).unwrap_err().to_string(),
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
    assert_eq!(
        invoke("managed_send", &rejected).unwrap_err().to_string(),
        "SESSION_REQUEST_REJECTED"
    );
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
    assert_eq!(accepted["turn_id"], "native-turn-1");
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
