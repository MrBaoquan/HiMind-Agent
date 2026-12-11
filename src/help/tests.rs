use super::*;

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
        Some("插件未启用"),
        &[],
    );
    assert!(disabled.blocked_reasons.contains(&"插件未启用".to_string()));
}
