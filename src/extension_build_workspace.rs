//! 工作区级批量构建：MCP 与界面共用的入口。
//!
//! 界面上的「全量构建」原本只有 Tauri 命令一条路，脚本和 MCP 侧拿不到同样的批量语义。
//! 这里把它收敛成一次能力调用：按工作区枚举项目、算一次依赖计划、按计划顺序逐个构建，
//! 最后给出「成功 / 失败 / 依赖阻断」的账。计划先于执行生成且执行时会重新计算计划，
//! 因此这里不做「假装成功」的补偿——失败就是失败，逐项带回原因。

use crate::extension_build::{ExtensionBuildNode, ExtensionBuildPlan};
use crate::skill::resolver::CapabilityFact;
use serde_json::{json, Value};
use std::error::Error;

/// 一次批量构建的结果账。
#[derive(Debug, Default)]
struct BuildTally {
    succeeded: Vec<String>,
    failed: Vec<Value>,
    blocked: Vec<String>,
}

pub(crate) fn build_workspace(
    input: &Value,
    facts: &[CapabilityFact],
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
    // 显式开关：工作区里被锁在旧版本的 Skill，只有用户点「更新工作区版本」才会升。
    // 批量构建不替用户做这个决定，除非调用方明确要求。
    let update_workspace_versions = input
        .get("update_workspace_versions")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut tally = BuildTally::default();
    build_in_order(&plan, scope, facts, update_workspace_versions, &mut tally);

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
    facts: &[CapabilityFact],
    update_workspace_versions: bool,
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
        if let Err(error) = crate::extension_projects::build(project_id) {
            let message = error.to_string();
            if is_dependency_block(&message) {
                tally.blocked.push(node.extension_id.clone());
            }
            tally.failed.push(failure(node, "build", message));
            continue;
        }
        // 构建之后必须把候选真正生效：界面上的「全量构建」一直是「构建并激活」，
        // 少了这一步，构建成功但投影/开发槽没换，等于什么都没发生。
        match activate(node, facts, update_workspace_versions) {
            Ok(state) => tally
                .succeeded
                .push(format!("{}@{} ({state})", node.extension_id, node.version)),
            Err(message) => {
                if is_dependency_block(&message) {
                    tally.blocked.push(node.extension_id.clone());
                }
                tally.failed.push(failure(node, "activate", message));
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

/// 让候选生效：插件/技能/专家/指令包走「测试 → 确认 → 激活」，工作流只到确认。
///
/// 技能的激活会按客户端投影，因此它同时是「投影生效」的那一步。
fn activate(
    node: &ExtensionBuildNode,
    facts: &[CapabilityFact],
    update_workspace_versions: bool,
) -> Result<&'static str, String> {
    use crate::extension_projects::ExtensionProjectKind;

    let id = node.extension_id.as_str();
    let version = node.version.as_str();
    let fail = |error: Box<dyn Error>| error.to_string();
    match node.kind {
        ExtensionProjectKind::Plugin => {
            crate::plugin_authoring::test(id, version).map_err(fail)?;
            crate::plugin_authoring::confirm(id, version).map_err(fail)?;
            crate::plugin_authoring::activate(id, version).map_err(fail)?;
            Ok("activated")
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
                    crate::skill::authoring::confirm(id, version).map_err(fail)?;
                    crate::skill::authoring::activate(id, version, facts).map_err(fail)?;
                    Ok(())
                })
            };
            match sync() {
                Ok(()) => Ok("activated"),
                // 工作区锁还在旧版本：这是「更新工作区版本」这个显式动作才能跨过的门，
                // 只有调用方明确要求时才代劳，并如实标注结果。
                Err(error) if update_workspace_versions && error.contains("已锁定 v") => {
                    crate::app::commands::with_skill_location(location.as_deref(), || {
                        let workspace = crate::skill::target::resolve_workspace_root(None)
                            .map_err(fail)?
                            .ok_or("更新工作区版本需要先选择项目工作区")?;
                        crate::skill::target::pin_workspace_skill_version(&workspace, id, version)
                            .map_err(fail)?;
                        Ok(())
                    })?;
                    sync()?;
                    Ok("activated (workspace version updated)")
                }
                Err(error) => Err(error),
            }
        }
        ExtensionProjectKind::Workflow => {
            crate::workflow::test_authoring_candidate(id, version).map_err(fail)?;
            crate::workflow::confirm_authoring_candidate(id, version).map_err(fail)?;
            Ok("confirmed")
        }
        ExtensionProjectKind::Expert => {
            crate::expert::test_authoring_draft(id, version).map_err(fail)?;
            crate::expert::confirm_authoring_draft(id, version).map_err(fail)?;
            crate::expert::activate_authoring_draft(id, version).map_err(fail)?;
            Ok("activated")
        }
        ExtensionProjectKind::Instruction => {
            crate::instruction_pack::test(id, version).map_err(fail)?;
            crate::instruction_pack::confirm(id, version).map_err(fail)?;
            crate::instruction_pack::activate(id, version).map_err(fail)?;
            Ok("activated")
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
