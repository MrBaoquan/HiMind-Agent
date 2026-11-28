//! Resource artifacts share market discovery and planning, but execute no code.
use super::*;
use crate::app::operation_plan::{PlanItem, PlanStep, PlanTarget, PLAN_SCHEMA_VERSION};

pub(super) fn items(input: &Value) -> Result<(Vec<MarketItem>, Vec<String>), Box<dyn Error>> {
    let catalog = crate::asset_pack::invoke(
        "catalog.list",
        &json!({"workspace_root":text(input,"workspace_root")}),
    )?;
    let warnings = catalog["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|warning| format!("素材包目录：{}", text(warning, "message")))
        .collect();
    Ok((
        catalog["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| MarketItem {
                kind: KIND_ASSET_PACK.into(),
                id: text(item, "id"),
                name: text(item, "name"),
                version: text(item, "version"),
                description: format!(
                    "{} · {}",
                    text(item, "license"),
                    if item["status"] == "published" {
                        "已发布素材包"
                    } else {
                        "待发布素材包"
                    }
                ),
                author: text(item, "source_name"),
                categories: vec!["asset-pack".into()],
                source: format!("local:{}", text(item, "catalog_path")),
                channel: "stable".into(),
                artifact_id: format!("{}@{}", text(item, "id"), text(item, "version")),
                sha256: text(item, "sha256"),
                size_bytes: item["file_size"].as_u64().unwrap_or(0),
                supported_clients: vec![],
                capability_ids: vec![],
                assignment: "optional".into(),
                management: "resource".into(),
                installed: item["installed"].as_bool().unwrap_or(false),
                installed_version: text(item, "installed_version"),
                update_available: item["update_available"].as_bool().unwrap_or(false),
                development: false,
                publication_status: Some(text(item, "status")),
            })
            .collect(),
        warnings,
    ))
}

pub(super) fn plan(input: &Value) -> Result<OperationPlan, Box<dyn Error>> {
    let catalog = crate::asset_pack::invoke(
        "catalog.list",
        &json!({"workspace_root":text(input,"workspace_root")}),
    )?;
    plan_from_catalog(
        input,
        &catalog,
        &crate::asset_pack::Store::host(input)?.install_root,
    )
}

fn plan_from_catalog(
    input: &Value,
    catalog: &Value,
    install_root: &std::path::Path,
) -> Result<OperationPlan, Box<dyn Error>> {
    let id = text(input, "id");
    let version = optional_text(input, "version");
    let mut matches: Vec<_> = catalog["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["id"] == id
                && version
                    .as_ref()
                    .is_none_or(|v| item["version"] == v.as_str())
        })
        .collect();
    matches.sort_by(|a, b| {
        crate::skill::resolver::compare_versions(&text(b, "version"), &text(a, "version"))
    });
    let item = matches
        .first()
        .ok_or("目录中未找到指定素材包；本地素材请先通过 asset.pack.package 打包")?;
    let version = text(item, "version");
    let source = format!("local:{}", text(item, "catalog_path"));
    let artifact = format!("{id}@{version}");
    let sha = text(item, "sha256");
    let mut blocked = Vec::new();
    if item["available"] != true {
        blocked.push("素材包尚未发布或缺少有效制品，不能下载".into());
    }
    if matches.iter().any(|other| {
        other["version"] == version
            && (other["sha256"] != item["sha256"]
                || other["download_url"] != item["download_url"]
                || other["status"] != item["status"])
    }) {
        blocked.push("素材包同版本制品存在来源冲突".into());
    }
    if optional_text(input, "sha256").is_some_and(|expected| expected != sha)
        || optional_text(input, "artifact_id").is_some_and(|expected| expected != artifact)
        || optional_text(input, "source").is_some_and(|expected| expected != source)
    {
        blocked.push("所选素材包制品身份已变化，请刷新目录".into());
    }
    let destination = install_root.join(&id).join(&version);
    Ok(OperationPlan {
        schema_version: PLAN_SCHEMA_VERSION.into(),
        operation: "install".into(),
        capability: KIND_ASSET_PACK.into(),
        item: PlanItem {
            id: id.clone(),
            name: text(item, "name"),
            version,
            description: text(item, "license"),
            source,
            artifact_id: artifact,
            sha256: sha,
            size_bytes: item["file_size"].as_u64().unwrap_or(0),
        },
        targets: vec![PlanTarget {
            kind: "agent".into(),
            id: "asset-packs".into(),
            label: "Agent素材包目录".into(),
            destination: destination.display().to_string(),
            scope: "user".into(),
            strategy: "extract".into(),
            detected: item["installed"] == true,
        }],
        dependencies: vec![],
        steps: vec![
            PlanStep {
                id: "verify".into(),
                title: "校验制品身份和完整性".into(),
                detail: "核对目录摘要与每个资源文件".into(),
                mutating: false,
            },
            PlanStep {
                id: "install".into(),
                title: "安装固定版本".into(),
                detail: "版本并存，安装不执行包内资源".into(),
                mutating: true,
            },
        ],
        ready: blocked.is_empty(),
        blocked_reasons: blocked,
        warnings: vec!["使用与再分发授权由消费工具核验".into()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_pack_plans_block_prepared_releases_and_bind_published_identity() {
        let mut catalog = json!({"assets":[{"id":"brand-one","name":"测试品牌","version":"1.0.0","status":"prepared","available":false,"catalog_path":"source/catalog.json","sha256":"a".repeat(64)}]});
        let input = json!({"id":"brand-one","version":"1.0.0"});
        let root = std::env::temp_dir().join("asset-plan-only");
        assert!(!plan_from_catalog(&input, &catalog, &root).unwrap().ready);
        catalog["assets"][0]["available"] = json!(true);
        catalog["assets"][0]["status"] = json!("published");
        let plan = plan_from_catalog(&input, &catalog, &root).unwrap();
        assert!(plan.ready);
        assert_eq!(plan.capability, "asset_pack");
        assert_eq!(
            std::path::PathBuf::from(&plan.targets[0].destination),
            root.join("brand-one/1.0.0")
        );
        let changed = json!({"id":"brand-one","version":"1.0.0","sha256":"b".repeat(64)});
        assert!(!plan_from_catalog(&changed, &catalog, &root).unwrap().ready);
        let duplicate = json!({"id":"brand-one","version":"1.0.0","status":"published","available":true,"sha256":"b".repeat(64)});
        catalog["assets"].as_array_mut().unwrap().push(duplicate);
        assert!(!plan_from_catalog(&input, &catalog, &root).unwrap().ready);
    }
}
