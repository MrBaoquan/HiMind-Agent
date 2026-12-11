use super::*;

fn typed_package(kind: &str) -> Package {
    let root = Package::new();
    let mut index = plugin_v2_index_value();
    index["entries"][0]["subject_kind"] = json!(kind);
    root.write("help/index.json", &index.to_string());
    root.write("help/run-check.md", "用户场景及限制。");
    root
}

fn skill_manifest_value() -> Value {
    json!({"id":"com.example.help-skill","name":"技能帮助","version":"1.0.0","scope":"organization",
        "supported_clients":["agent-skills"],"capabilities":[{"id":"example.status","required":true}],
        "contents":["skill.json","SKILL.md","help/index.json","help/run-check.md"],
        "contributes":{"help":{"schema_version":2,"entry":"help/index.json"}}})
}

#[test]
fn skill_help_survives_typed_manifest_and_enforces_packaged_files() {
    let root = typed_package("skill");
    root.write(
        "SKILL.md",
        "---\nname: help-skill\ndescription: 场景\n---\n说明",
    );
    let mut value = skill_manifest_value();
    root.write("skill.json", &value.to_string());
    let manifest = crate::skill::manifest::validate_skill_package_root(&root.0).unwrap();
    assert_eq!(
        serde_json::to_value(&manifest).unwrap()["contributes"],
        value["contributes"]
    );
    value["contents"] = json!(["skill.json", "SKILL.md", "help/index.json"]);
    root.write("skill.json", &value.to_string());
    assert!(crate::skill::manifest::validate_skill_package_root(&root.0)
        .unwrap_err()
        .to_string()
        .contains("contents"));
    value = skill_manifest_value();
    value["contributes"]["help"]["ready"] = json!(true);
    root.write("skill.json", &value.to_string());
    assert!(
        crate::skill::manifest::load_skill_manifest(&root.0).is_err(),
        "must not fall back to portable Skill and drop malformed Help"
    );
}

#[test]
fn typed_help_rejects_legacy_wrong_subject_bad_paths_and_undeclared_refs() {
    for kind in ["skill", "workflow"] {
        let root = typed_package(kind);
        let declared = BTreeSet::from(["example.status"]);
        let help = HelpContribution {
            schema_version: 2,
            entry: "help/index.json".into(),
        };
        validate_typed_help(&root.0, &help, kind, &declared).unwrap();
        assert!(validate_typed_help(&root.0, &help, kind, &BTreeSet::new()).is_err());
        assert!(validate_typed_help(&root.0, &help, "plugin", &declared).is_err());
        assert!(validate_typed_help(
            &root.0,
            &HelpContribution {
                schema_version: 1,
                ..help.clone()
            },
            kind,
            &declared
        )
        .is_err());
        let mut index = plugin_v2_index_value();
        index["entries"][0]["subject_kind"] = json!(kind);
        index["entries"][0]["content_path"] = json!("../outside.md");
        root.write("help/index.json", &index.to_string());
        assert!(validate_typed_help(&root.0, &help, kind, &declared).is_err());
    }
}

#[test]
fn skill_catalog_reads_installed_versions_refreshes_and_removes_without_ghosts() {
    let root = typed_package("skill");
    root.write("skill.json", &skill_manifest_value().to_string());
    root.write(
        "SKILL.md",
        "---\nname: help-skill\ndescription: 场景\n---\n说明",
    );
    let store = crate::skill::store::SkillStore::new();
    let id = "com.example.help-skill";
    let checksums = || {
        let manifest = crate::skill::manifest::load_skill_manifest(&root.0).unwrap();
        let rows: Vec<_> = manifest
            .contents
            .iter()
            .map(|file| {
                format!(
                    "{:x}  {file}\n",
                    Sha256::digest(fs::read(root.0.join(file)).unwrap())
                )
            })
            .collect();
        fs::write(root.0.join("checksums.sha256"), rows.concat()).unwrap();
    };
    checksums();
    let _ = store.remove_installed_skill(id);
    store
        .install_organization_package(&root.0, id, "1.0.0")
        .unwrap();
    let mut before = catalog_with_plugins(&[], vec![]).unwrap();
    append_skill_help(&mut before, &[]);
    let first = before
        .items
        .iter()
        .find(|item| item.source_id == id)
        .unwrap();
    assert_eq!(first.source_state, "installed");
    assert_eq!(first.entry.subject_kind, "skill");
    assert_eq!(first.status, "blocked"); // missing actual capability
    let sha = first.content_sha256.clone();
    let mut next = skill_manifest_value();
    next["version"] = json!("1.1.0");
    root.write("skill.json", &next.to_string());
    root.write("help/run-check.md", "更新后的说明");
    checksums();
    let installed = store
        .install_organization_package(&root.0, id, "1.1.0")
        .unwrap();
    let mut after = catalog_with_plugins(&[], vec![]).unwrap();
    append_skill_help(&mut after, &[]);
    let updated: Vec<_> = after
        .items
        .iter()
        .filter(|item| item.source_id == id)
        .collect();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].source_version, "1.1.0");
    assert_ne!(updated[0].content_sha256, sha);
    fs::write(installed.version_root.join("help/run-check.md"), "tampered").unwrap();
    let mut damaged = catalog_with_plugins(&[], vec![]).unwrap();
    append_skill_help(&mut damaged, &[]);
    assert!(!damaged.items.iter().any(|item| item.source_id == id));
    assert!(damaged.issues.iter().any(|issue| issue["source_id"] == id));
    store.remove_installed_skill(id).unwrap();
    let mut removed = catalog_with_plugins(&[], vec![]).unwrap();
    append_skill_help(&mut removed, &[]);
    assert!(!removed.items.iter().any(|item| item.source_id == id));
}

#[test]
fn workflow_help_install_disable_update_corruption_and_uninstall_are_reflected() {
    let root = typed_package("workflow");
    let source = root.0.join("source");
    fs::create_dir_all(source.join("help")).unwrap();
    fs::copy(
        root.0.join("help/index.json"),
        source.join("help/index.json"),
    )
    .unwrap();
    fs::copy(
        root.0.join("help/run-check.md"),
        source.join("help/run-check.md"),
    )
    .unwrap();
    let mut value = json!({"schema_version":"workflow_package.v1","id":"com.example.help-workflow",
        "version":"1.0.0","name":"工作流指南","min_agent_version":"0.3.0","capabilities":["example.status"],
        "steps":[{"id":"inspect","title":"检查状态","capability_id":"example.status","execution_mode":"sync"}],"ui":{"mode":"standard","surfaces":["agent"]},
        "contributes":{"help":{"schema_version":2,"entry":"help/index.json"}}});
    let write = |value: &Value| fs::write(source.join("workflow.json"), value.to_string()).unwrap();
    write(&value);
    let package = crate::workflow::load_from_directory(&source).unwrap();
    assert_eq!(
        serde_json::to_value(package).unwrap()["contributes"],
        value["contributes"]
    );
    let store = crate::workflow::WorkflowStore::new(root.0.join("installed"));
    store.install_from_directory(&source).unwrap();
    let read = || {
        let mut catalog = catalog_with_plugins(&[], vec![]).unwrap();
        append_workflow_store(&mut catalog, &[], &store);
        catalog
    };
    let first = read();
    let item = first
        .items
        .iter()
        .find(|item| item.source_id == "com.example.help-workflow")
        .unwrap();
    assert_eq!(item.source_state, "installed");
    assert_eq!(item.entry.subject_kind, "workflow");
    let sha = item.content_sha256.clone();
    store
        .set_enabled("com.example.help-workflow", false)
        .unwrap();
    assert!(read()
        .items
        .iter()
        .find(|item| item.source_id == "com.example.help-workflow")
        .unwrap()
        .blocked_reasons
        .iter()
        .any(|reason| reason.contains("未启用")));
    value["version"] = json!("1.1.0");
    write(&value);
    let updated = store.install_from_directory(&source).unwrap();
    let catalog = read();
    let items: Vec<_> = catalog
        .items
        .iter()
        .filter(|item| item.source_id == "com.example.help-workflow")
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].source_version, "1.1.0");
    assert_ne!(items[0].content_sha256, sha);
    fs::write(
        updated.package.source_root.join("help/run-check.md"),
        "tampered",
    )
    .unwrap();
    let damaged = read();
    assert!(!damaged
        .items
        .iter()
        .any(|item| item.source_id == "com.example.help-workflow"));
    assert!(damaged
        .issues
        .iter()
        .any(|issue| issue["source_id"] == "com.example.help-workflow"));
    store.remove("com.example.help-workflow").unwrap();
    let removed = read();
    assert!(!removed
        .items
        .iter()
        .any(|item| item.source_id == "com.example.help-workflow"));
    assert!(!removed
        .issues
        .iter()
        .any(|issue| issue["source_id"] == "com.example.help-workflow"));
}

struct Package(std::path::PathBuf);
impl Package {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "himind-help-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(path.join("help")).unwrap();
        Self(path)
    }
    fn write(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }
}
impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn entry() -> HelpEntry {
    serde_json::from_value(json!({
        "id":"example","kind":"task","title":"示例任务","summary":"说明",
        "content_path":"help/guide.md","prompt_template":"整理 {{date}}：{{request}}",
        "arguments_schema":{"type":"object","properties":{
            "date":{"type":"string","format":"date"},
            "request":{"type":"string","minLength":1,"maxLength":100}
        },"required":["date","request"],"additionalProperties":false},
        "expected_output":"请求草稿"
    }))
    .unwrap()
}
fn item(entry: HelpEntry) -> HelpItem {
    make_item(
        entry,
        "正文".into(),
        "com.example",
        "示例",
        "1.0.0",
        "extension",
        None,
        None,
        &[],
    )
}
fn index_value() -> Value {
    json!({"schema_version":1,"entries":[{
        "id":"example","kind":"task","title":"示例","summary":"说明","content_path":"help/guide.md",
        "prompt_template":"查看状态","expected_output":"状态摘要","required_capabilities":["example.status"]
    }]})
}

#[test]
fn embedded_manual_and_templates_are_valid() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../contracts/help/v1/help-index.schema.json"
    ))
    .unwrap();
    assert!(jsonschema::validator_for(&schema)
        .unwrap()
        .is_valid(&serde_json::from_str::<Value>(CORE_INDEX).unwrap()));
    let index = parse_index(CORE_INDEX).unwrap();
    assert_eq!(
        index
            .entries
            .iter()
            .filter(|entry| entry.kind == "topic")
            .count(),
        5
    );
    assert_eq!(
        index
            .entries
            .iter()
            .filter(|entry| entry.kind == "task")
            .count(),
        2
    );
    for entry in index.entries {
        assert!(!core_content(&entry.content_path).unwrap().is_empty());
        if entry.kind == "task" {
            assert!(!render_item(&item(entry), &json!({})).unwrap().is_empty());
        }
    }
}

#[test]
fn cross_type_help_v2_contract_accepts_all_declared_subjects_and_rejects_runtime_claims() {
    let source_schema: Value = serde_json::from_str(include_str!(
        "../../contracts/help/v2/help-source.schema.json"
    ))
    .unwrap();
    let source_validator = jsonschema::validator_for(&source_schema).unwrap();
    assert!(source_validator.is_valid(&json!({"schema_version":2,"entry":"help/index.json"})));
    assert!(
        source_validator.is_valid(&json!({"schema_version":1,"entry":"help/index.json"})) == false
    );
    for invalid_source in [
        "../help/index.json",
        "/help/index.json",
        "C:/help/index.json",
    ] {
        assert!(!source_validator.is_valid(&json!({"schema_version":2,"entry":invalid_source})));
    }

    let schema: Value = serde_json::from_str(include_str!(
        "../../contracts/help/v2/help-contribution.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for subject_kind in [
        "plugin",
        "skill",
        "workflow",
        "expert",
        "instruction",
        "asset_pack",
    ] {
        let value = json!({
            "schema_version": 2,
            "entries": [{
                "id": "basic-help",
                "subject_kind": subject_kind,
                "kind": "topic",
                "title": "查看适用范围",
                "question": "这个扩展适合什么场景？",
                "scenario": "用户需要判断何时使用以及有哪些条件。",
                "summary": "阅读适用范围和前置条件。",
                "content_path": "help/basic.md",
                "action": "read",
                "capability_refs": [],
                "prerequisites": [],
                "limitations": ["静态说明不代表当前已就绪。"],
                "expected_result": "适用场景和限制说明"
            }]
        });
        assert!(
            validator.is_valid(&value),
            "{subject_kind}: {:?}",
            validator.iter_errors(&value).collect::<Vec<_>>()
        );
    }
    let mut false_ready_claim = json!({
        "schema_version": 2,
        "entries": [{
            "id": "request-task",
            "subject_kind": "workflow",
            "kind": "task",
            "title": "请求运行流程",
            "question": "请按什么条件运行？",
            "scenario": "用户已确认工作区并希望执行现有工作流。",
            "summary": "生成待确认的对话请求。",
            "content_path": "help/run.md",
            "action": "draft",
            "arguments_schema": {"type":"object","properties":{},"additionalProperties":false},
            "capability_refs": ["workflow.run.start"],
            "prerequisites": ["已绑定正确工作区。"],
            "limitations": ["用户仍需确认发送并按流程审批。"],
            "expected_result": "一段待用户检查的对话草稿",
            "prompt_template": "请按现有工作流处理；不要跳过审批。"
        }]
    });
    assert!(validator.is_valid(&false_ready_claim));
    false_ready_claim["entries"][0]["ready"] = json!(true);
    assert!(!validator.is_valid(&false_ready_claim));
}

fn plugin_v2_index_value() -> Value {
    json!({"schema_version":2,"entries":[{
        "id":"run-check",
        "subject_kind":"plugin",
        "kind":"task",
        "title":"检查项目",
        "question":"如何检查这个项目？",
        "scenario":"用户要查看当前项目状态。",
        "summary":"生成一段待检查的请求。",
        "content_path":"help/run-check.md",
        "action":"draft",
        "arguments_schema":{"type":"object","properties":{},"additionalProperties":false},
        "capability_refs":["example.status"],
        "prerequisites":["已打开项目。"],
        "limitations":["不执行写入操作。"],
        "expected_result":"状态摘要",
        "prompt_template":"检查项目状态。"
    }]})
}

fn plugin_manifest(help_version: u32) -> PluginManifest {
    serde_json::from_value(json!({
        "id":"com.example.help-v2",
        "name":"帮助 v2 测试",
        "version":"1.2.3",
        "storage":"managed-v1",
        "capabilities":[{"id":"example.status","description":"读取状态"}],
        "contributes":{"help":{"schema_version":help_version,"entry":"help/index.json"}}
    }))
    .unwrap()
}

fn plugin_item(root: &Path, enabled: bool, version: &str) -> PluginRegistryItem {
    PluginRegistryItem {
        id: "com.example.help-v2".into(),
        name: "帮助 v2 测试".into(),
        author_name: "测试作者".into(),
        description: "说明".into(),
        release_notes: "初始版本".into(),
        version: version.into(),
        runtime: "process-jsonrpc-stdio".into(),
        min_agent_version: "0.3.95".into(),
        governance: "optional".into(),
        package_role: "extension".into(),
        availability: "local".into(),
        source: "local:test-source".into(),
        status: if enabled { "installed" } else { "disabled" }.into(),
        enabled,
        kind: "plugin".into(),
        path: root.to_string_lossy().into(),
        development: false,
        entry: "plugin.exe".into(),
        entry_modified_at: None,
        entry_size: None,
        previous_version: None,
        rollback_available: false,
        overrides_installed_version: None,
        capabilities: Vec::new(),
        credentials: Vec::new(),
        permissions: Vec::new(),
        plugin_dependencies: Vec::new(),
        capability_dependencies: Vec::new(),
        environment: Vec::new(),
        views: Vec::new(),
        commands: Vec::new(),
        icon: None,
        error: None,
        failure_count: 0,
        circuit_open: false,
        last_failure_at: None,
    }
}

#[test]
fn plugin_v1_rejects_v2_author_fields_and_v2_validates_template_semantics() {
    for field in [
        "subject_kind",
        "question",
        "scenario",
        "action",
        "capability_refs",
        "limitations",
        "expected_result",
    ] {
        let mut legacy = index_value();
        legacy["entries"][0][field] = json!("not legacy");
        assert!(parse_index(&legacy.to_string()).is_err(), "{field}");
    }
    let mut v2 = plugin_v2_index_value();
    v2["entries"][0]["prompt_template"] = json!("{{undeclared}}");
    assert!(parse_index_v2(&v2.to_string(), "plugin").is_err());
    v2 = plugin_v2_index_value();
    v2["entries"][0]["arguments_schema"]["required"] = json!(["not-declared"]);
    assert!(parse_index_v2(&v2.to_string(), "plugin").is_err());
    v2 = plugin_v2_index_value();
    let duplicate = v2["entries"][0].clone();
    v2["entries"].as_array_mut().unwrap().push(duplicate);
    assert!(parse_index_v2(&v2.to_string(), "plugin").is_err());
}

#[test]
fn plugin_catalog_v2_tracks_host_version_payload_identity_disable_update_and_removal() {
    let root = Package::new();
    let manifest = plugin_manifest(2);
    root.write("plugin.json", &serde_json::to_string(&manifest).unwrap());
    root.write("help/index.json", &plugin_v2_index_value().to_string());
    root.write("help/run-check.md", "说明");
    let catalog = catalog_with_plugins(&[], vec![plugin_item(&root.0, true, "1.2.3")]).unwrap();
    let entry = catalog
        .items
        .iter()
        .find(|item| item.source_id == manifest.id)
        .unwrap();
    assert_eq!(entry.id, "help:plugin:com.example.help-v2:run-check");
    assert_eq!(entry.source_version, "1.2.3");
    assert_eq!(
        entry.package_sha256_scope.as_deref(),
        Some("installed_payload")
    );
    assert_eq!(entry.package_sha256.as_ref().unwrap().len(), 64);
    assert_ne!(
        entry.package_sha256.as_ref().unwrap(),
        &entry.content_sha256
    );
    let before_package = entry.package_sha256.clone();
    let before_content = entry.content_sha256.clone();
    root.write("help/run-check.md", "更新后的说明");
    let mut updated_manifest = manifest.clone();
    updated_manifest.version = "1.2.4".into();
    root.write(
        "plugin.json",
        &serde_json::to_string(&updated_manifest).unwrap(),
    );
    let updated = catalog_with_plugins(&[], vec![plugin_item(&root.0, true, "1.2.4")]).unwrap();
    let entry = updated
        .items
        .iter()
        .find(|item| item.source_id == manifest.id)
        .unwrap();
    assert_eq!(entry.source_version, "1.2.4");
    assert_ne!(before_package, entry.package_sha256);
    assert_ne!(before_content, entry.content_sha256);
    assert_ne!(catalog.generation, updated.generation);
    let disabled = catalog_with_plugins(&[], vec![plugin_item(&root.0, false, "1.2.4")]).unwrap();
    let entry = disabled
        .items
        .iter()
        .find(|item| item.source_id == manifest.id)
        .unwrap();
    assert_eq!(entry.status, "blocked");
    assert!(mcp_prompt_get_item(entry.clone(), &json!({})).is_err());
    let removed = catalog_with_plugins(&[], Vec::new()).unwrap();
    assert!(!removed
        .items
        .iter()
        .any(|item| item.source_id == manifest.id));
}

#[test]
fn guide_freshness_hash_binds_the_package_and_host_version() {
    let normalized = parse_index_v2(&plugin_v2_index_value().to_string(), "plugin")
        .unwrap()
        .entries
        .remove(0);
    let make = |version: &str, digest: &str| {
        make_item(
            normalized.clone(),
            "同一份指南文字".into(),
            "com.example.help-v2",
            "帮助 v2 测试",
            version,
            "extension",
            Some(digest.into()),
            None,
            &[],
        )
    };
    let first = make("1.0.0", &"a".repeat(64));
    let changed_package = make("1.0.0", &"b".repeat(64));
    let changed_version = make("1.0.1", &"a".repeat(64));
    assert_ne!(first.content_sha256, changed_package.content_sha256);
    assert_ne!(first.content_sha256, changed_version.content_sha256);
}

#[test]
fn legacy_help_ids_and_v2_ids_do_not_collide() {
    let legacy = parse_index(&index_value().to_string())
        .unwrap()
        .entries
        .remove(0);
    let mut v2_value = plugin_v2_index_value();
    v2_value["entries"][0]["id"] = json!("example");
    let v2 = parse_index_v2(&v2_value.to_string(), "plugin")
        .unwrap()
        .entries
        .remove(0);
    let legacy = item(legacy);
    let v2 = item(v2);
    assert_eq!(legacy.id, "help:com.example:example");
    assert_eq!(v2.id, "help:plugin:com.example:example");
    assert_ne!(legacy.id, v2.id);
}

#[test]
fn plugin_catalog_reports_bad_packages_and_paths_without_ghost_entries() {
    let root = Package::new();
    let plugin = plugin_item(&root.0, true, "1.2.3");
    root.write("plugin.json", "{bad JSON");
    let broken = catalog_with_plugins(&[], vec![plugin.clone()]).unwrap();
    assert!(broken.items.iter().all(|item| item.source_id != plugin.id));
    assert_eq!(broken.issues[0]["code"], "plugin_manifest_invalid");
    root.write(
        "plugin.json",
        &serde_json::to_string(&plugin_manifest(2)).unwrap(),
    );
    let mut value = plugin_v2_index_value();
    value["entries"][0]["content_path"] = json!("../outside.md");
    root.write("help/index.json", &value.to_string());
    let broken = catalog_with_plugins(&[], vec![plugin.clone()]).unwrap();
    assert!(broken.items.iter().all(|item| item.source_id != plugin.id));
    assert_eq!(broken.issues[0]["code"], "plugin_help_contribution_invalid");
    fs::remove_file(root.0.join("plugin.json")).unwrap();
    let removed_package = catalog_with_plugins(&[], vec![plugin]).unwrap();
    assert!(removed_package
        .items
        .iter()
        .all(|item| item.source_id != "com.example.help-v2"));
    assert_eq!(removed_package.issues[0]["code"], "plugin_manifest_invalid");
}

#[test]
fn plugin_help_v2_is_parsed_normalized_and_bound_to_host_source_identity() {
    let root = Package::new();
    root.write("help/index.json", &plugin_v2_index_value().to_string());
    root.write("help/run-check.md", "适用限制与说明。");
    let manifest = plugin_manifest(2);
    validate_plugin_help(&root.0, &manifest).unwrap();
    let index = plugin_help_index(&root.0, &manifest).unwrap().unwrap();
    let normalized = index.entries.into_iter().next().unwrap();
    assert_eq!(normalized.schema_version, 2);
    assert_eq!(normalized.subject_kind, "plugin");
    assert_eq!(normalized.question, "如何检查这个项目？");
    assert_eq!(normalized.scenario, "用户要查看当前项目状态。");
    assert_eq!(normalized.action, "draft");
    assert_eq!(normalized.capability_refs, ["example.status"]);
    assert_eq!(normalized.limitations, ["不执行写入操作。"]);
    assert_eq!(normalized.expected_result, "状态摘要");

    let item = make_item(
        normalized,
        "适用限制与说明。".into(),
        "com.example.help-v2",
        "帮助 v2 测试",
        "1.2.3",
        "extension",
        Some("b".repeat(64)),
        None,
        &[],
    );
    let output = serde_json::to_value(item).unwrap();
    assert_eq!(output["id"], "help:plugin:com.example.help-v2:run-check");
    assert_eq!(output["source_version"], "1.2.3");
    assert_eq!(output["package_sha256"], "b".repeat(64));
    assert_eq!(output["question"], "如何检查这个项目？");
    assert_eq!(output["scenario"], "用户要查看当前项目状态。");
    assert_eq!(output["action"], "draft");
    assert_eq!(output["capability_refs"], json!(["example.status"]));
    assert_eq!(output["expected_result"], "状态摘要");
}

#[test]
fn plugin_help_v2_rejects_wrong_subject_undeclared_capabilities_and_version_mismatch() {
    let root = Package::new();
    root.write("help/run-check.md", "说明");
    let mut value = plugin_v2_index_value();
    value["entries"][0]["subject_kind"] = json!("workflow");
    root.write("help/index.json", &value.to_string());
    let manifest = plugin_manifest(2);
    assert!(validate_plugin_help(&root.0, &manifest)
        .unwrap_err()
        .to_string()
        .contains("subject_kind"));

    value = plugin_v2_index_value();
    value["entries"][0]["capability_refs"] = json!(["example.not-declared"]);
    root.write("help/index.json", &value.to_string());
    assert!(validate_plugin_help(&root.0, &manifest)
        .unwrap_err()
        .to_string()
        .contains("未声明的能力"));

    root.write("help/index.json", &index_value().to_string());
    assert!(validate_plugin_help(&root.0, &manifest)
        .unwrap_err()
        .to_string()
        .contains("必须指向 v2 index"));

    value = plugin_v2_index_value();
    value["entries"][0]["ready"] = json!(true);
    root.write("help/index.json", &value.to_string());
    assert!(validate_plugin_help(&root.0, &manifest).is_err());
}

#[test]
fn plugin_help_v2_uses_canonical_package_sha_not_entry_content_sha() {
    let root = Package::new();
    root.write("plugin.json", "manifest");
    root.write("help/index.json", "index");
    root.write("help/run-check.md", "guide");
    let first = package_payload_sha256(&root.0).unwrap();
    assert_eq!(first.len(), 64);
    root.write("help/run-check.md", "updated guide");
    let second = package_payload_sha256(&root.0).unwrap();
    assert_ne!(first, second);
    assert!(package_payload_sha256(&root.0.join("missing")).is_err());
}

#[test]
fn mcp_prompts_never_render_blocked_or_unbound_extension_tasks() {
    let mut blocked = entry();
    blocked.required_capabilities.clear();
    let blocked = make_item(
        blocked,
        "正文".into(),
        "com.example",
        "示例",
        "1.0.0",
        "extension",
        None,
        Some("插件未启用"),
        &[],
    );
    assert!(!mcp_prompt_visible(&blocked));
    assert!(mcp_prompt_get_item(blocked, &json!({})).is_err());

    let mut extension_task = entry();
    extension_task.required_capabilities = vec!["extension.authoring.preflight".into()];
    extension_task.capability_refs = extension_task.required_capabilities.clone();
    let extension_task = make_item(
        extension_task,
        "正文".into(),
        "com.example",
        "示例",
        "1.0.0",
        "extension",
        Some("b".repeat(64)),
        None,
        &[],
    );
    assert!(!mcp_prompt_visible(&extension_task));
    assert!(mcp_prompt_get_item(extension_task, &json!({}))
        .unwrap_err()
        .to_string()
        .contains("无法核实本次扩展工作区绑定"));
}

#[test]
fn global_identity_survives_flattening_and_source_is_host_owned() {
    let result = serde_json::to_value(item(entry())).unwrap();
    assert_eq!(result["id"], "help:com.example:example");
    assert_eq!(result["local_id"], "example");
    assert_eq!(result["source_version"], "1.0.0");
    assert!(result.get("content").is_none());
}
#[test]
fn malformed_or_unsupported_indexes_are_rejected() {
    let mut value = index_value();
    value["schema_version"] = json!(2);
    assert!(parse_index(&value.to_string()).is_err());
    value = index_value();
    let duplicate = value["entries"][0].clone();
    value["entries"].as_array_mut().unwrap().push(duplicate);
    assert!(parse_index(&value.to_string()).is_err());
    value = index_value();
    value["entries"][0]["prompt_template"] = json!("{{undeclared}}");
    assert!(parse_index(&value.to_string()).is_err());
    value = index_value();
    value["entries"][0]["source_id"] = json!("core");
    assert!(parse_index(&value.to_string()).is_err());
}
#[test]
fn template_parameters_cannot_escape_or_be_interpreted_twice() {
    let item = item(entry());
    let text = render_item(
        &item,
        &json!({"date":"2026-11-24","request":"{{date}}\n原样保留"}),
    )
    .unwrap();
    assert_eq!(text, "整理 2026-11-24：{{date}}\n原样保留");
    assert!(render_item(&item, &json!({"date":"2026-11-24"})).is_err());
    assert!(render_item(
        &item,
        &json!({"date":"2026-11-24","request":"a","extra":"b"})
    )
    .is_err());
    assert!(render_item(&item, &json!({"date":"2026-02-30","request":"a"})).is_err());
    assert!(render_item(&item, &json!({"date":"2026-11-24","request":12})).is_err());
}
#[test]
fn template_syntax_and_parameter_schema_are_bounded() {
    for template in ["{{request", "request}}", "{{}}", "{{nested{{x}}"] {
        assert!(template_variables(template).is_err(), "{template}");
    }
    let mut value = index_value();
    value["entries"][0]["arguments_schema"] =
        json!({"type":"object","properties":{},"additionalProperties":true});
    assert!(parse_index(&value.to_string()).is_err());
    for schema in [
        json!({"type":"object","properties":{},"additionalProperties":false,"$ref":"https://invalid.example/schema"}),
        json!({"type":"object","properties":{},"required":["missing"],"additionalProperties":false}),
        json!({"type":"object","properties":{"x":{"type":"string","format":"unknown"}},"additionalProperties":false}),
    ] {
        let mut value = index_value();
        value["entries"][0]["arguments_schema"] = schema;
        assert!(parse_index(&value.to_string()).is_err());
    }
}
#[test]
fn package_help_paths_cannot_traverse_or_read_arbitrary_files() {
    let root = Package::new();
    root.write("help/guide.md", "使用说明");
    assert_eq!(
        read_package_text(&root.0, "help/guide.md").unwrap(),
        "使用说明"
    );
    for path in [
        "../outside",
        "/outside",
        "C:/outside",
        "help\\guide.md",
        "help/../guide.md",
        "",
        ".",
    ] {
        assert!(read_package_text(&root.0, path).is_err(), "{path}");
    }
    root.write("help/large.md", &"a".repeat(MAX_FILE_BYTES as usize + 1));
    assert!(read_package_text(&root.0, "help/large.md").is_err());
}
#[test]
fn legacy_plugins_need_no_help_and_new_guides_require_real_references() {
    let root = Package::new();
    let mut manifest: PluginManifest = serde_json::from_value(json!({
        "id":"com.example","name":"示例","version":"1.0.0",
        "storage":"managed-v1",
        "capabilities":[{"id":"example.status","description":"查看状态"}]
    }))
    .unwrap();
    assert!(validate_plugin_help(&root.0, &manifest).is_ok());
    manifest.contributes.help = Some(HelpContribution {
        schema_version: 1,
        entry: "help/index.json".into(),
    });
    root.write("help/index.json", &index_value().to_string());
    root.write("help/guide.md", "指南");
    assert!(validate_plugin_help(&root.0, &manifest).is_ok());
    manifest.capabilities.clear();
    assert!(validate_plugin_help(&root.0, &manifest).is_err());
    manifest
        .capability_dependencies
        .push("example.status".into());
    assert!(validate_plugin_help(&root.0, &manifest).is_ok());
}
#[test]
fn discovery_does_not_claim_runtime_readiness() {
    let mut entry = entry();
    let registered = item(entry.clone());
    assert_eq!(registered.status, "needs_check");
    entry.required_capabilities.push("missing.status".into());
    let missing = item(entry.clone());
    assert_eq!(missing.status, "blocked");
    assert!(!missing.blocked_reasons.is_empty());
    let disabled = make_item(
        entry,
        "正文".into(),
        "com.example",
        "示例",
        "1",
        "extension",
        None,
        Some("插件未启用"),
        &[],
    );
    assert!(disabled.blocked_reasons.contains(&"插件未启用".to_string()));
}
