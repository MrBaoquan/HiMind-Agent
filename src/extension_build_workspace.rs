//! MCP 扩展工作区构建。按依赖顺序测试并确认候选，再经能力网关启用本机开发版。

use crate::app::extension_activation::{ActivationReceipt, ActivationStatus, ActivationStore};
use crate::capability::types::CapabilityDescriptor;
use crate::extension_build::{ExtensionBuildNode, ExtensionBuildPlan};
use crate::extension_projects::{ExtensionCandidate, ExtensionProjectKind};
use crate::skill::resolver::CapabilityFact;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

type Refresh<'a> =
    dyn Fn() -> Result<(Vec<CapabilityFact>, Vec<CapabilityDescriptor>), Box<dyn Error>> + 'a;
type Activate<'a> = dyn FnMut(&str, Value) -> Result<Value, Box<dyn Error>> + 'a;

/// 一次批量构建的结果账。
#[derive(Debug, Default)]
struct BuildTally {
    succeeded: Vec<Value>,
    failed: Vec<Value>,
    blocked: Vec<String>,
}

pub(crate) fn build_workspace(
    input: &Value,
    refresh: &Refresh<'_>,
    activate: &mut Activate<'_>,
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

    if let Some(ids) = input.get("project_ids") {
        if explicit.is_empty() || ids.as_array().map(Vec::len) != Some(explicit.len()) {
            return Err("project_ids 需提供非空项目 ID 列表".into());
        }
    }

    // 可信会话已选定的开发根也参与归属判断，导入过的上级目录不能抢占项目。
    let roots = registered_roots();
    let targets: Vec<String> = projects
        .iter()
        .filter(|project| {
            belongs_to_workspace(
                &normalize(&project.workspace_path),
                &normalized_root,
                &roots,
            )
        })
        .filter(|project| explicit.is_empty() || explicit.contains(&project.id))
        .map(|project| project.id.clone())
        .collect();

    if let Some(id) = explicit.iter().find(|id| !targets.contains(id)) {
        return Err(format!("所选工作区内找不到扩展项目 {id}").into());
    }
    let plan = crate::extension_build::plan(&targets)?;
    let mut tally = BuildTally::default();
    let authoring_root = Path::new(&workspace_root).canonicalize()?;
    build_in_order(&plan, scope, &authoring_root, refresh, activate, &mut tally)?;

    Ok(json!({
        "workspace_root": workspace_root,
        "scope": scope,
        "requested": targets.len(),
        "planned": plan.order.len(),
        "reused": plan.reused,
        "succeeded": tally.succeeded,
        "failed": tally.failed,
        "blocked": tally.blocked,
        "blockers": plan.blockers,
        "warnings": plan.warnings,
        "ok": tally.failed.is_empty() && tally.blocked.is_empty() && plan.blockers.is_empty(),
    }))
}

fn build_in_order(
    plan: &ExtensionBuildPlan,
    scope: &str,
    authoring_root: &Path,
    refresh: &Refresh<'_>,
    activate: &mut Activate<'_>,
    tally: &mut BuildTally,
) -> Result<(), Box<dyn Error>> {
    let mut snapshot = None;
    let mut unavailable = HashSet::new();
    let receipts = if scope == "incremental" {
        ActivationStore::new(
            crate::store::paths::agent_home().join("data/extension-activations.json"),
        )
        .load()
        .unwrap_or_default()
        .into_values()
        .filter(|r| {
            r.target.profile == crate::store::paths::profile_name()
                && r.status == ActivationStatus::Active
        })
        .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for node in &plan.nodes {
        if node.dependencies.iter().any(|id| unavailable.contains(id)) {
            unavailable.insert(node.extension_id.clone());
            tally.blocked.push(node.extension_id.clone());
            continue;
        }
        if scope == "incremental" && already_current(node, authoring_root, &receipts) {
            continue;
        }
        if snapshot.is_none() {
            snapshot = Some(refresh()?);
        }
        let (facts, capabilities) = snapshot.as_ref().expect("capability snapshot initialized");
        let result = build_confirmed(node, authoring_root, facts, capabilities)
            .and_then(|candidate| enable_candidate(node, candidate, authoring_root, activate));
        match result {
            Ok(candidate) => {
                if node.kind == ExtensionProjectKind::Plugin {
                    snapshot = None;
                }
                tally.succeeded.push(candidate);
            }
            Err(problem) => {
                unavailable.insert(node.extension_id.clone());
                if is_dependency_block(&text(&problem, "error")) {
                    tally.blocked.push(node.extension_id.clone());
                }
                tally.failed.push(problem);
            }
        }
    }
    Ok(())
}

fn already_current(node: &ExtensionBuildNode, root: &Path, receipts: &[ActivationReceipt]) -> bool {
    let id = &node.extension_id;
    let version = &node.version;
    let source = Path::new(&node.workspace_path);
    let matches = |sha: &str, path: &Path| {
        receipts.iter().any(|r| {
            r.kind.as_str() == node.kind.as_str()
                && &r.extension_id == id
                && &r.version == version
                && r.candidate_sha256 == sha
                && r.development_live()
                && normalize(&r.target.workspace_root) == normalize(&path.to_string_lossy())
        })
    };
    match node.kind {
        ExtensionProjectKind::Plugin => crate::plugin_authoring::read(id, version).is_ok_and(|d| {
            d.confirmed_at.is_some()
                && d.workspace_path.as_deref() == Some(root)
                && matches(&d.candidate_sha256, root)
        }),
        ExtensionProjectKind::Skill => crate::skill::authoring::read(id, version).is_ok_and(|d| {
            d.confirmed_at.is_some()
                && d.workspace_path.as_deref() == Some(root)
                && matches(&d.candidate_sha256, root)
        }),
        ExtensionProjectKind::Workflow => crate::workflow::read_authoring_draft(id, version)
            .is_ok_and(|d| {
                d.confirmed_at.is_some()
                    && d.authoring_workspace_root() == root
                    && matches(&d.candidate_sha256, source)
            }),
        ExtensionProjectKind::Expert => crate::expert::read_authoring_draft(id, version)
            .is_ok_and(|d| d.confirmed_at.is_some() && d.workspace_path.as_deref() == Some(source)),
        ExtensionProjectKind::Instruction => crate::instruction_pack::read(id, version)
            .is_ok_and(|d| d.confirmed_at.is_some() && d.workspace_path.as_deref() == Some(source)),
    }
}

// 激活会重新加锁并复核工作区和 SHA。不能跨网关调用持有候选锁。
fn build_confirmed(
    node: &ExtensionBuildNode,
    root: &Path,
    facts: &[CapabilityFact],
    capabilities: &[CapabilityDescriptor],
) -> Result<Value, Value> {
    let _guard =
        crate::app::extension_lifecycle::candidate_lock(node.kind.as_str(), &node.extension_id)
            .map_err(|e| failure(node, "candidate_lock", e.to_string()))?;
    let built = crate::extension_projects::build_in_workspace(&node.project_id, Some(root))
        .map_err(|e| failure(node, "build", e.to_string()))?;
    let (kind, id, version, sha) = match &built {
        ExtensionCandidate::Plugin(d) => (
            "plugin",
            &d.manifest.id,
            &d.manifest.version,
            &d.candidate_sha256,
        ),
        ExtensionCandidate::Skill(d) => (
            "skill",
            &d.manifest.id,
            &d.manifest.version,
            &d.candidate_sha256,
        ),
        ExtensionCandidate::Workflow(d) => {
            ("workflow", &d.package_id, &d.version, &d.candidate_sha256)
        }
        ExtensionCandidate::Expert(d) => (
            "expert",
            &d.definition.id,
            &d.definition.version,
            &d.candidate_sha256,
        ),
        ExtensionCandidate::Instruction(d) => (
            "instruction",
            &d.manifest.id,
            &d.manifest.version,
            &d.candidate_sha256,
        ),
    };
    if kind != node.kind.as_str() || id != &node.extension_id || version != &node.version {
        return Err(failure(
            node,
            "build",
            "扩展身份或版本已变化，请重新构建".into(),
        ));
    }
    let confirmed = verify_and_confirm_candidate(node, root, facts, capabilities)
        .map_err(|message| failure(node, "candidate_test_or_confirm", message))?;
    if confirmed["candidate_sha256"].as_str() != Some(sha.as_str()) {
        return Err(failure(
            node,
            "candidate_test_or_confirm",
            "候选 SHA 已变化，请重新构建".into(),
        ));
    }
    Ok(confirmed)
}

fn enable_candidate(
    node: &ExtensionBuildNode,
    mut candidate: Value,
    root: &Path,
    activate: &mut Activate<'_>,
) -> Result<Value, Value> {
    let capability = match node.kind {
        ExtensionProjectKind::Plugin => "extension.plugin.candidate.activate",
        ExtensionProjectKind::Skill => "extension.skill.candidate.activate",
        ExtensionProjectKind::Workflow => "extension.workflow.candidate.activate",
        ExtensionProjectKind::Expert | ExtensionProjectKind::Instruction => return Ok(candidate),
    };
    let input = json!({"workspace_root":root, "id":node.extension_id, "version":node.version,
        "candidate_sha256":candidate["candidate_sha256"]});
    let failed = |error: String| {
        let mut problem = failure(node, "activate", error);
        problem["version"] = json!(node.version);
        problem["candidate_sha256"] = candidate["candidate_sha256"].clone();
        problem
    };
    let result = activate(capability, input).map_err(|e| failed(e.to_string()))?;
    let receipt = &result["activation"];
    // 工作流按工程目录注册运行时，插件与技能按构建工作区注册。
    let target = if node.kind == ExtensionProjectKind::Workflow {
        Path::new(&node.workspace_path)
    } else {
        root
    };
    if receipt["kind"] != node.kind.as_str()
        || receipt["extension_id"] != node.extension_id
        || receipt["version"] != node.version
        || receipt["candidate_sha256"] != candidate["candidate_sha256"]
        || normalize(&text(&receipt["target"], "workspace_root"))
            != normalize(&target.to_string_lossy())
    {
        return Err(failed("本机启用收据与构建候选不匹配".into()));
    }
    if receipt["status"] != "active" {
        let mut problem = failed("本机开发版未完全启用，请检查激活记录".into());
        problem["activation"] = receipt.clone();
        return Err(problem);
    }
    candidate["state"] = json!("active");
    candidate["activation"] = receipt.clone();
    Ok(candidate)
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

/// 先冻结测试通过的候选，随后只能启用相同 SHA。
fn verify_and_confirm_candidate(
    node: &ExtensionBuildNode,
    authoring_root: &Path,
    facts: &[CapabilityFact],
    capabilities: &[CapabilityDescriptor],
) -> Result<Value, String> {
    let id = node.extension_id.as_str();
    let version = node.version.as_str();
    let fail = |error: Box<dyn Error>| error.to_string();
    match node.kind {
        ExtensionProjectKind::Plugin => {
            crate::plugin_authoring::test(id, version).map_err(fail)?;
            let draft = crate::plugin_authoring::confirm(id, version).map_err(fail)?;
            Ok(
                json!({"kind":"plugin","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}),
            )
        }
        ExtensionProjectKind::Skill => {
            crate::skill::authoring::test(id, version, facts).map_err(fail)?;
            let draft = crate::skill::authoring::confirm(id, version).map_err(fail)?;
            if draft.workspace_path.as_deref() != Some(authoring_root) {
                return Err("skill candidate workspace changed".into());
            }
            Ok(
                json!({"kind":"skill","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}),
            )
        }
        ExtensionProjectKind::Workflow => {
            crate::workflow::test_authoring_candidate_with_capabilities(id, version, capabilities)
                .map_err(fail)?;
            let draft = crate::workflow::confirm_authoring_candidate_with_capabilities(
                id,
                version,
                capabilities,
            )
            .map_err(fail)?;
            Ok(
                json!({"kind":"workflow","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}),
            )
        }
        ExtensionProjectKind::Expert => {
            crate::expert::test_authoring_draft(id, version).map_err(fail)?;
            let draft = crate::expert::confirm_authoring_draft(id, version).map_err(fail)?;
            Ok(
                json!({"kind":"expert","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}),
            )
        }
        ExtensionProjectKind::Instruction => {
            crate::instruction_pack::test(id, version).map_err(fail)?;
            let draft = crate::instruction_pack::confirm(id, version).map_err(fail)?;
            Ok(
                json!({"kind":"instruction","id":id,"version":version,"candidate_sha256":draft.candidate_sha256,"state":"confirmed_not_activated"}),
            )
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

/// 仅在本次选择的工作区内构建，跳过另行登记的嵌套工作区。
/// 这里只划分构建范围，不修改登记记录或授予工作区信任。
fn belongs_to_workspace(project: &str, selected: &str, roots: &[String]) -> bool {
    let contains = |root: &str| project == root || project.starts_with(&format!("{root}/"));
    contains(selected)
        && !roots
            .iter()
            .any(|root| root.len() > selected.len() && contains(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_development_root_outranks_imported_ancestors_but_respects_nested_roots() {
        let selected = normalize(r"F:\WebProjects\himind-extensions");
        let skill = normalize(r"\\?\F:\WebProjects\himind-extensions\skills\extension-authoring");
        let mut roots = vec!["f:/webprojects".to_string()];
        assert!(belongs_to_workspace(&skill, &selected, &roots));
        assert!(belongs_to_workspace(&skill, &skill, &roots));
        assert!(!belongs_to_workspace(
            "f:/webprojects/himind-extensions-copy",
            &selected,
            &roots
        ));
        roots.push(skill.clone());
        assert!(!belongs_to_workspace(&skill, &selected, &roots));
        assert!(belongs_to_workspace(&skill, &skill, &roots));
    }

    fn project(kind: ExtensionProjectKind) -> ExtensionBuildNode {
        ExtensionBuildNode {
            project_id: "local".into(),
            extension_id: "example".into(),
            name: "Example".into(),
            version: "1.0.1".into(),
            workspace_path: "/repo/source".into(),
            dependencies: vec![],
            warnings: vec![],
            kind,
        }
    }

    fn confirmed(node: &ExtensionBuildNode) -> Value {
        json!({"kind":node.kind, "id":node.extension_id, "version":node.version,
            "state":"confirmed_not_activated", "candidate_sha256":"a".repeat(64)})
    }

    fn response(node: &ExtensionBuildNode) -> Value {
        let path = if node.kind == ExtensionProjectKind::Workflow {
            "/repo/source"
        } else {
            "/repo"
        };
        json!({"activation":{"kind":node.kind,"extension_id":node.extension_id,
            "version":node.version,"candidate_sha256":"a".repeat(64),"status":"active",
            "target":{"workspace_root":path}}})
    }

    #[test]
    fn workspace_enables_only_the_confirmed_sha_through_its_kind_gateway() {
        for kind in [
            ExtensionProjectKind::Plugin,
            ExtensionProjectKind::Skill,
            ExtensionProjectKind::Workflow,
        ] {
            let node = project(kind);
            let result = enable_candidate(&node, confirmed(&node), Path::new("/repo"), &mut |id, input| {
                assert_eq!(id, format!("extension.{}.candidate.activate",kind.as_str()));
                assert_eq!(input,json!({"id":"example","version":"1.0.1","candidate_sha256":"a".repeat(64),"workspace_root":"/repo"}));
                Ok(response(&node))
            }).unwrap();
            assert_eq!(result["state"], "active");
            assert_eq!(result["activation"], response(&node)["activation"]);
        }
    }

    #[test]
    fn rejected_partial_or_unrelated_receipts_never_count_as_active() {
        let node = project(ExtensionProjectKind::Skill);
        for path in [
            "/activation/status",
            "/activation/candidate_sha256",
            "/activation/target/workspace_root",
            "/activation/version",
            "/activation/extension_id",
            "/activation/kind",
        ] {
            let mut result = response(&node);
            *result.pointer_mut(path).unwrap() = json!("partial");
            let problem =
                enable_candidate(&node, confirmed(&node), Path::new("/repo"), &mut |_, _| {
                    Ok(result.clone())
                })
                .unwrap_err();
            assert_eq!(problem["stage"], "activate");
            assert_eq!(problem["candidate_sha256"], "a".repeat(64));
        }
        let denied = enable_candidate(&node, confirmed(&node), Path::new("/repo"), &mut |_, _| {
            Err("denied".into())
        })
        .unwrap_err();
        assert_eq!(denied["error"], "denied");
    }

    #[test]
    fn workspace_does_not_publish_rules_or_switch_experts() {
        for kind in [
            ExtensionProjectKind::Expert,
            ExtensionProjectKind::Instruction,
        ] {
            let node = project(kind);
            let result = enable_candidate(
                &node,
                confirmed(&node),
                Path::new("/repo"),
                &mut |_, _| unreachable!(),
            )
            .unwrap();
            assert_eq!(result, confirmed(&node));
        }
    }
}
