//! 工作区级批量构建：MCP 与界面共用的入口。
//!
//! 界面上的「全量构建」原本只有 Tauri 命令一条路，脚本和 MCP 侧拿不到同样的批量语义。
//! 这里把它收敛成一次能力调用：按工作区枚举项目、算一次依赖计划、按计划顺序逐个构建，
//! 最后给出「成功 / 失败 / 依赖阻断」的账。计划先于执行生成且执行时会重新计算计划，
//! 因此这里不做「假装成功」的补偿——失败就是失败，逐项带回原因。

use crate::extension_build::{ExtensionBuildNode, ExtensionBuildPlan};
use crate::capability::types::CapabilityDescriptor;
use crate::skill::resolver::CapabilityFact;
use serde_json::{json, Value};
use std::error::Error;
use std::path::Path;

/// 一次批量构建的结果账。
#[derive(Debug, Default)]
struct BuildTally {
    succeeded: Vec<Value>,
    failed: Vec<Value>,
    blocked: Vec<String>,
}

pub(crate) fn build_workspace(
    input: &Value,
    facts: &[CapabilityFact],
    capabilities: &[CapabilityDescriptor],
) -> Result<Value, Box<dyn Error>> {
    let workspace_root = text(input, "workspace_root");
    if workspace_root.is_empty() {
        return Err("必须提供 workspace_root".into());
    }
    let scope = match text(input, "scope").as_str() {
        "" | "full" => "full",
        "incremental" => "incremental",
        other => return Err(format!("不支持的 scope：{other}").into()),
    };
    let projects = crate::extension_projects::list()?;
    let normalized_root = normalize(&workspace_root);
    let explicit = input
        .get("project_ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // 「工作区」取最近的已登记根：更深的命中归更深的那个工作区。否则把父目录当工作区传进来，
    // 会把整棵树里的所有历史登记都算成一次全量构建。
    let roots = registered_roots();
    let targets: Vec<String> = projects
        .iter()
        .filter(|project| {
            let project_root = normalize(&project.workspace_path);
            let Some(nearest) = nearest_root(&project_root, &roots) else {
                return project_root == normalized_root
                    || project_root.starts_with(&format!("{normalized_root}/"));
            };
            nearest == normalized_root
        })
        .filter(|project| explicit.is_empty() || explicit.contains(&project.id))
        .map(|project| project.id.clone())
        .collect();

    let plan = crate::extension_build::plan(&targets)?;
    let mut tally = BuildTally::default();
    let authoring_root = Path::new(&workspace_root).canonicalize()?;
    build_in_order(&plan, scope, &authoring_root, facts, capabilities, &mut tally);

    Ok(json!({
        "workspace_root": workspace_root,
        "scope": scope,
        "requested": targets.len(),
        "planned": plan.order.len(),
        "succeeded": tally.succeeded,
        "failed": tally.failed,
        "blocked": tally.blocked,
        "blockers": plan.blockers,
        "warnings": plan.warnings,
        "ok": tally.failed.is_empty() && tally.blocked.is_empty(),
    }))
}

fn build_in_order(
    plan: &ExtensionBuildPlan,
    scope: &str,
    authoring_root: &Path,
    facts: &[CapabilityFact],
    capabilities: &[CapabilityDescriptor],
    tally: &mut BuildTally,
) {
    use crate::extension_projects::ExtensionProjectKind;

    for project_id in &plan.order {
        let Some(node) = plan
            .nodes
            .iter()
            .find(|node| &node.project_id == project_id)
        else {
            continue;
        };
        // 增量模式只补工作流与技能：插件与专家在开发循环里通常是手工重建的入口。
        if scope == "incremental" && matches!(node.kind, ExtensionProjectKind::Plugin) {
            continue;
        }
        let candidate_lock = crate::app::extension_lifecycle::candidate_lock(
            node.kind.as_str(), &node.extension_id,
        );
        let _guard = match candidate_lock {
            Ok(guard) => guard,
            Err(error) => {
                tally.failed.push(failure(node, "candidate_lock", error.to_string()));
                continue;
            }
        };
        if let Err(error) = crate::extension_projects::build_in_workspace(project_id, Some(authoring_root)) {
            let message = error.to_string();
            if is_dependency_block(&message) {
                tally.blocked.push(node.extension_id.clone());
            }
            tally.failed.push(failure(node, "build", message));
            continue;
        }
        match verify_and_confirm_candidate(node, authoring_root, facts, capabilities) {
            Ok(candidate) => tally.succeeded.push(candidate),
            Err(message) => {
                if is_dependency_block(&message) {
                    tally.blocked.push(node.extension_id.clone());
                }
                tally.failed.push(failure(node, "candidate_test_or_confirm", message));
            }
        }
    }
}

fn failure(node: &ExtensionBuildNode, stage: &str, message: String) -> Value {
    json!({
        "project_id": node.project_id,
        "kind": node.kind,
        "id": node.extension_id,
        "name": node.name,
        "stage": stage,
        "error": message,
    })
}

/// 工作区构建只冻结经验证的候选，不安装、不激活、不投影到客户端。
fn verify_and_confirm_candidate(
    node: &ExtensionBuildNode,
    authoring_root: &Path,
    facts: &[CapabilityFact],
    capabilities: &[CapabilityDescriptor],
) -> Result<Value, String> {
    use crate::extension_projects::ExtensionProjectKind;

    let id = node.extension_id.as_str();
    let version = node.version.as_str();
    let fail = |error: Box<dyn Error>| error.to_string();
    match node.kind {
        ExtensionProjectKind::Plugin => {
            crate::plugin_authoring::test(id, version).map_err(fail)?;
            let draft = crate::plugin_authoring::confirm(id, version).map_err(fail)?;
            Ok(json!({"kind":"plugin","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}))
        }
        ExtensionProjectKind::Skill => {
            let draft = crate::skill::authoring::read(id, version).map_err(fail)?;
            let location = draft
                .workspace_path
                .as_ref()
                .map(|path| path.to_string_lossy().to_string());
            let sync = || {
                crate::app::commands::with_skill_location(location.as_deref(), || {
                    crate::skill::authoring::test(id, version, facts).map_err(fail)?;
                    let draft = crate::skill::authoring::confirm(id, version).map_err(fail)?;
                    if draft.workspace_path.as_deref() != Some(authoring_root) {
                        return Err("skill candidate workspace changed".into());
                    }
                    Ok(draft.candidate_sha256)
                })
            };
            match sync() {
                Ok(sha256) => Ok(json!({"kind":"skill","id":id,"version":version,"candidate_sha256":sha256,"state":"confirmed_not_activated"})),
                Err(error) => Err(error),
            }
        }
        ExtensionProjectKind::Workflow => {
            crate::workflow::test_authoring_candidate_with_capabilities(id, version, capabilities).map_err(fail)?;
            let draft = crate::workflow::confirm_authoring_candidate_with_capabilities(id, version, capabilities).map_err(fail)?;
            Ok(json!({"kind":"workflow","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}))
        }
        ExtensionProjectKind::Expert => {
            crate::expert::test_authoring_draft(id, version).map_err(fail)?;
            let draft = crate::expert::confirm_authoring_draft(id, version).map_err(fail)?;
            Ok(json!({"kind":"expert","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}))
        }
        ExtensionProjectKind::Instruction => {
            crate::instruction_pack::test(id, version).map_err(fail)?;
            let draft = crate::instruction_pack::confirm(id, version).map_err(fail)?;
            Ok(json!({"kind":"instruction","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}))
        }
    }
}

/// 依赖未就绪导致的失败与真实构建失败要分开报：前者该去补依赖，后者该看日志。
fn is_dependency_block(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("unavailable")
        || lowered.contains("未通过")
        || message.contains("依赖")
        || message.contains("跳过")
}

fn text(input: &Value, key: &str) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn normalize(path: &str) -> String {
    path.trim_start_matches(r"\\?\")
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// 已登记的工作区根（归一化后）。
fn registered_roots() -> Vec<String> {
    crate::workspace_registry::Registry::load()
        .map(|registry| {
            registry
                .workspaces
                .iter()
                .map(|workspace| normalize(&workspace.path))
                .collect()
        })
        .unwrap_or_default()
}

/// 距离项目最近的祖先工作区根：更深的优先，避免父目录吞掉子工作区。
fn nearest_root(project_root: &str, roots: &[String]) -> Option<String> {
    roots
        .iter()
        .filter(|root| {
            project_root == root.as_str() || project_root.starts_with(&format!("{root}/"))
        })
        .max_by_key(|root| root.len())
        .cloned()
}
