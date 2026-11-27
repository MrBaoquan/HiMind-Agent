use super::*;
use serde_json::json;

mod native;

fn disabled_inventory() -> std::collections::BTreeSet<String> {
    candidate::REQUIRED_DISABLED
        .iter()
        .chain(candidate::OPTIONAL_DISABLED)
        .map(|key| (*key).to_owned())
        .collect()
}

#[test]
fn host_recipe_preserves_literal_provider_ids_in_inline_values() {
    let fixture = super::super::super::tests::Fixture::new();
    for provider in ["native", "native.with-dots", "native_with-hyphens"] {
        let values = overrides(
            fixture.0.to_str().unwrap(),
            "gpt-6.1-sol",
            Some(provider),
            &[],
            &disabled_inventory(),
            &fixture.0.join("models.json"),
        )
        .unwrap();
        let provider_override = values
            .iter()
            .find_map(|value| value.strip_prefix("model_providers="))
            .unwrap()
            .parse::<toml_edit::Value>()
            .unwrap();
        let providers = provider_override.as_inline_table().unwrap();
        assert_eq!(providers.len(), 1);
        assert!(providers.get(provider).is_some());
        let mut command =
            candidate::policy_command(std::ffi::OsStr::new("codex.exe"), &fixture.0, &values);
        command.args(["app-server", "--stdio"]);
        assert!(policy::CommandPolicy::capture(&command, "gpt-6.1-sol").is_ok());
        for injected in [
            format!("model_providers.\"{provider}\".request_max_retries=1"),
            format!("model_providers.\"{provider}\".supports_websockets=true"),
            format!("model_providers.\"{provider}\".base_url=\"https://example.invalid\""),
            format!("model_providers.\"{provider}\".request_max_retries=0"),
            format!("model_providers.{provider}.request_max_retries=1"),
            format!("model_providers.{provider}.request_max_retries=0"),
            format!(
                "model_providers={{{provider}={{{}}}}}",
                policy::PROVIDER_OVERRIDES.join(",")
            ),
            "model_providers={}".into(),
            "model_providers.\"bad\\\"id\".request_max_retries=0".into(),
            "\"tools\".update_plan.enabled=false".into(),
            "tools.\"update_plan\".enabled=false".into(),
            "\"agents\".enabled=false".into(),
        ] {
            let mut invalid =
                candidate::policy_command(std::ffi::OsStr::new("codex.exe"), &fixture.0, &values);
            invalid.args(["app-server", "--stdio", "-c", &injected]);
            assert!(
                policy::CommandPolicy::capture(&invalid, "gpt-6.1-sol").is_err(),
                "{injected}"
            );
        }
    }
}

#[test]
fn provider_overlay_rejects_extra_fields_wrong_types_and_duplicate_keys() {
    let fixture = super::super::super::tests::Fixture::new();
    let values = overrides(
        fixture.0.to_str().unwrap(),
        "gpt-6.1-sol",
        Some("native"),
        &[],
        &disabled_inventory(),
        &fixture.0.join("models.json"),
    )
    .unwrap();
    let valid = format!(
        "{{\"native\"={{{}}}}}",
        policy::PROVIDER_OVERRIDES.join(",")
    );
    for raw in [
        "{}".to_owned(),
        valid.replace("request_max_retries=0", "request_max_retries=1"),
        valid.replace("request_max_retries=0", "request_max_retries=\"0\""),
        valid.replace("request_max_retries=0", "request_max_retries=0.0"),
        valid.replace("supports_websockets=false", "supports_websockets=true"),
        valid.replace("supports_websockets=false", "supports_websockets=\"false\""),
        valid.replace("request_max_retries=0,", ""),
        valid.replace(
            "request_max_retries=0",
            "request_max_retries=0,base_url=\"http://127.0.0.1:0\"",
        ),
        valid.replace(
            "request_max_retries=0",
            "request_max_retries=0,\"request_max_retries\"=0",
        ),
        valid.replace("\"native\"", "\"bad id\""),
        format!("{{native={{}},{}", &valid[1..]),
        format!("{{other={{}},{}", &valid[1..]),
        format!("{valid}\ntools={{}}"),
        "{native.request_max_retries=0,native.stream_max_retries=0,native.supports_websockets=false,native.supports_standalone_web_search=false}".into(),
    ] {
        let mut malformed = values
            .iter()
            .filter(|value| !value.starts_with("model_providers="))
            .cloned()
            .collect::<Vec<_>>();
        malformed.push(format!("model_providers={raw}"));
        let command =
            candidate::policy_command(std::ffi::OsStr::new("codex.exe"), &fixture.0, &malformed);
        assert!(
            policy::CommandPolicy::capture(&command, "gpt-6.1-sol").is_err(),
            "{raw}"
        );
    }
}

#[test]
fn command_recipe_is_fixed_readonly_and_never_copies_server_configuration() {
    let root = std::env::temp_dir().join("host-policy-models.json");
    let values = overrides(
        "E:/candidate",
        "gpt-6.1-sol",
        Some("native"),
        &[
            Server {
                id: "local-server".into(),
                http: false,
            },
            Server {
                id: "remote-server".into(),
                http: true,
            },
        ],
        &disabled_inventory(),
        &root,
    )
    .unwrap();
    for expected in [
        "features.code_mode_host=true",
        "features.skip_host_skill_discovery=false",
        "features.executor_capability_discovery_v2=false",
        "skills.include_instructions=false",
        "skills.bundled.enabled=false",
        "cloud.skills.enabled=false",
        "features.shell_tool=false",
        "features.unified_exec=true",
        "approval_policy=\"never\"",
        "sandbox_mode=\"read-only\"",
        "web_search=\"disabled\"",
        "features.standalone_web_search=false",
        "agents.enabled=false",
        "model_providers={\"native\"={request_max_retries=0,stream_max_retries=0,supports_websockets=false,supports_standalone_web_search=false}}",
        "mcp_servers.local-server.enabled=false",
        "mcp_servers.local-server.command=\"himind-disabled-mcp\"",
        "mcp_servers.remote-server.url=\"http://127.0.0.1:0/himind-disabled-mcp\"",
    ] {
        assert!(values.iter().any(|v| v == expected), "{expected}");
    }
    assert!(!values
        .iter()
        .any(|v| v.contains("CODEX_HOME") || v.contains("api_key") || v.contains("env_key")));
    assert!(!values.iter().any(|v| v.starts_with("features.web_search_")));
    for key in ["web_search_cached", "web_search_request"] {
        let mut obsolete_inventory = disabled_inventory();
        obsolete_inventory.insert(key.into());
        assert!(
            overrides(
                "E:/candidate",
                "gpt-6.1-sol",
                Some("native"),
                &[],
                &obsolete_inventory,
                &root,
            )
            .is_err(),
            "stored deprecated inventory must not be silently rewritten"
        );
    }
    for (provider, servers) in [
        ("native.bad=id", Vec::new()),
        (
            "native",
            vec![Server {
                id: "bad.server.id".into(),
                http: false,
            }],
        ),
        (
            "native",
            vec![
                Server {
                    id: "same".into(),
                    http: false,
                },
                Server {
                    id: "same".into(),
                    http: true,
                },
            ],
        ),
    ] {
        assert!(overrides(
            "E:/candidate",
            "gpt-6.1-sol",
            Some(provider),
            &servers,
            &disabled_inventory(),
            &root
        )
        .is_err());
    }
}

#[test]
fn recipe_omits_unsupported_optional_features_but_never_omits_required_denials() {
    let catalog = std::env::temp_dir().join("host-features-models.json");
    let mut features = disabled_inventory();
    features.remove("agent_message_board_mcp");
    let values = overrides(
        "E:/candidate",
        "gpt-6.1-sol",
        None,
        &[],
        &features,
        &catalog,
    )
    .unwrap();
    assert!(!values
        .iter()
        .any(|value| value.contains("agent_message_board_mcp")));
    features.remove(candidate::REQUIRED_DISABLED[0]);
    assert!(overrides(
        "E:/candidate",
        "gpt-6.1-sol",
        None,
        &[],
        &features,
        &catalog
    )
    .is_err());
    features = disabled_inventory();
    features.insert("unknown.extra=false".into());
    assert!(overrides(
        "E:/candidate",
        "gpt-6.1-sol",
        None,
        &[],
        &features,
        &catalog
    )
    .is_err());
}

#[test]
fn immutable_descriptor_and_catalog_cannot_be_replaced_while_launch_is_held() {
    let root = std::env::temp_dir().join(format!("sealed-host-{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let resources = crate::mission::CheckRuntimeResources::prepare_at(
        &workspace,
        "mission",
        "task",
        &root.join("cache"),
    )
    .unwrap();
    let directory = resources
        .native_attempt_directory("run", "step", 1, false)
        .unwrap();
    let descriptor = directory.path().join("descriptor.json");
    let catalog = directory.path().join("models.json");
    write_new(&descriptor, b"{}").unwrap();
    write_new(&catalog, b"{}").unwrap();
    assert!(write_new(&descriptor, b"replacement").is_err());
    let pins = pin_files(&directory).unwrap();
    assert!(std::fs::write(&descriptor, b"replacement").is_err());
    assert!(std::fs::remove_file(&catalog).is_err());
    assert!(std::fs::rename(directory.path(), root.join("moved")).is_err());
    assert_eq!(read_bounded(&descriptor).unwrap(), b"{}");
    drop(pins);
    drop(directory);
    drop(resources);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn stored_descriptor_is_data_and_rejects_unknown_fields_and_raw_argv() {
    let value = json!({"contract":"codex_proposal_host_launch.v4","attempt":{
        "run_id":"run","step_id":"step","attempt":1,"mission_id":"mission","task_id":"task",
        "workspace":"E:/candidate","workflow_plan_digest":"digest"},"instance_id":"one",
        "model":"gpt-6.1-sol","provider":"native","executable":"C:/Codex/codex.exe",
        "native_source":{},"disabled_features":[],"disabled_servers":[],
        "config_qualification":{"native_version":"codex-cli 0.167.0","executable_sha256":"a".repeat(64),"mode":{"kind":"strict"}}});
    assert!(serde_json::from_value::<Descriptor>(value.clone()).is_ok());
    let mut missing = value.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("config_qualification");
    assert!(serde_json::from_value::<Descriptor>(missing).is_err());
    let mut unknown = value.clone();
    unknown["config_qualification"]["extra"] = json!(true);
    assert!(serde_json::from_value::<Descriptor>(unknown).is_err());
    let mut injected = value;
    injected["argv"] = json!(["exec", "--dangerously-bypass-approvals-and-sandbox"]);
    assert!(serde_json::from_value::<Descriptor>(injected).is_err());
}

fn recovery_descriptor_fixture() -> (AttemptIdentity, Value, MissionProposalReadback) {
    use crate::store::local_runs::mission_proposals::{
        MissionProposalBinding, MissionProposalObservation,
    };
    let identity = AttemptIdentity {
        run_id: "run".into(),
        step_id: "implement".into(),
        attempt: 1,
        mission_id: "mission".into(),
        task_id: "task".into(),
        workspace: "E:/candidate".into(),
        workflow_plan_digest: "sha256:plan".into(),
    };
    let descriptor = json!({"contract":"codex_proposal_host_launch.v4",
        "attempt":serde_json::to_value(&identity).unwrap(),
        "instance_id":"original-instance","model":"gpt-6.1-sol","provider":"native",
        "executable":"C:/Original/codex.exe","native_source":{},
        "disabled_features":[],"disabled_servers":[],
        "config_qualification":{"native_version":"codex-cli 0.167.0",
            "executable_sha256":"a".repeat(64),"mode":{"kind":"strict"}}});
    let binding: MissionProposalBinding = serde_json::from_value(json!({
        "run_id":"run","step_id":"implement","attempt":1,"mission_id":"mission",
        "occurrence_id":"occurrence","mission_plan_sha256":"b".repeat(64),
        "workflow_plan_digest":"sha256:plan","workspace_ref":"E:/candidate",
        "workspace_claim_sha256":"c".repeat(64),"relative_file":"src/file.rs",
        "base_sha256":"d".repeat(64),"input_sha256":"e".repeat(64),
        "provider":"personal.codex","instance_id":"original-instance",
        "native_provider_id":"native","native_config_sha256":"f".repeat(64),
        "model":"gpt-6.1-sol","native_session_id":"original-thread",
        "native_input_id":"original-request"
    }))
    .unwrap();
    let receipt = MissionProposalReadback {
        binding,
        observation: MissionProposalObservation {
            binding_sha256: "a".repeat(64),
            accepted_turn_id: None,
            terminal_sha256: None,
            target_sha256: None,
        },
        usage: None,
        frozen_sparse: None,
    };
    (identity, descriptor, receipt)
}

#[test]
fn retained_recovery_requires_the_original_descriptor_digest_and_v4_contract() {
    let (identity, descriptor, mut receipt) = recovery_descriptor_fixture();
    let bytes = serde_json::to_vec(&descriptor).unwrap();
    assert_eq!(
        recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &bytes).err(),
        Some(IDENTITY)
    );
    receipt.binding.host_descriptor_sha256 = Some(digest(&bytes));
    assert!(recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &bytes).is_ok());
    let mut obsolete = descriptor.clone();
    obsolete["contract"] = json!("codex_proposal_host_launch.v3");
    let obsolete = serde_json::to_vec(&obsolete).unwrap();
    receipt.binding.host_descriptor_sha256 = Some(digest(&obsolete));
    assert_eq!(
        recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &obsolete).err(),
        Some(IDENTITY)
    );
    let mut injected = descriptor;
    injected["argv"] = json!(["exec", "must never be used"]);
    let injected = serde_json::to_vec(&injected).unwrap();
    receipt.binding.host_descriptor_sha256 = Some(digest(&injected));
    assert_eq!(
        recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &injected).err(),
        Some(DESCRIPTOR)
    );
}

#[test]
fn retained_recovery_rejects_attempt_model_and_binding_mismatches_before_native_probes() {
    let (identity, descriptor, mut receipt) = recovery_descriptor_fixture();
    let original = serde_json::to_vec(&descriptor).unwrap();
    receipt.binding.host_descriptor_sha256 = Some(digest(&original));
    assert!(recovered_descriptor(&identity, "other-model", &receipt, &original).is_err());
    for field in [
        "run_id",
        "step_id",
        "mission_id",
        "task_id",
        "workspace",
        "workflow_plan_digest",
    ] {
        let mut changed = descriptor.clone();
        changed["attempt"][field] = json!("other");
        let bytes = serde_json::to_vec(&changed).unwrap();
        receipt.binding.host_descriptor_sha256 = Some(digest(&bytes));
        assert!(
            recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &bytes).is_err(),
            "{field}"
        );
    }
    for field in ["instance_id", "model", "provider"] {
        let mut changed = descriptor.clone();
        changed[field] = json!("other");
        let bytes = serde_json::to_vec(&changed).unwrap();
        receipt.binding.host_descriptor_sha256 = Some(digest(&bytes));
        assert!(
            recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &bytes).is_err(),
            "{field}"
        );
    }
    let mut changed = descriptor;
    changed["attempt"]["attempt"] = json!(2);
    let bytes = serde_json::to_vec(&changed).unwrap();
    receipt.binding.host_descriptor_sha256 = Some(digest(&bytes));
    assert!(recovered_descriptor(&identity, "gpt-6.1-sol", &receipt, &bytes).is_err());
}
