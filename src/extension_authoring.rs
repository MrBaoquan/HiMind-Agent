use serde::Serialize;
use serde_json::{json, Value};
use std::error::Error;
use std::fmt;

pub(crate) const AUTHORING_SKILL_ID: &str = "com.himind.skill.extension-authoring";
pub(crate) const AUTHORING_SKILL_MIN_VERSION: &str = "1.4.0";

pub(crate) fn required_authoring_tools(kind: &str) -> &'static [&'static str] {
    match kind {
        "plugin" => &[
            "extension.plugin.scaffold",
            "extension.plugin.validate",
            "extension.plugin.build",
            "extension.plugin.package",
            "extension.plugin.candidate.save",
            "extension.plugin.candidate.test",
            "extension.plugin.candidate.confirm",
            "extension.plugin.candidate.activate",
        ],
        "skill" => &[
            "extension.skill.scaffold",
            "extension.skill.validate",
            "extension.skill.package",
            "extension.skill.candidate.save",
            "extension.skill.candidate.test",
            "extension.skill.candidate.confirm",
            "extension.skill.candidate.activate",
        ],
        "workflow" => &[
            "extension.workflow.scaffold",
            "extension.workflow.validate",
            "extension.workflow.build",
            "extension.workflow.package",
            "extension.workflow.candidate.save",
            "extension.workflow.candidate.test",
            "extension.workflow.candidate.confirm",
            "extension.workflow.candidate.activate",
        ],
        _ => &[],
    }
}

/// 清单保持跨类型可发现；进入某一类型后，把该分支的能力契约作为必需项解析。
pub(crate) fn resolve_authoring_readiness(
    manifest: &crate::skill::types::SkillManifest,
    facts: &[crate::skill::resolver::CapabilityFact],
    agent_version: &str,
    kind: &str,
) -> crate::skill::resolver::SkillReadiness {
    let mut selected = manifest.clone();
    for id in required_authoring_tools(kind) {
        if let Some(capability) = selected.capabilities.iter_mut().find(|capability| capability.id == *id) {
            capability.required = true;
        } else {
            selected.capabilities.push(crate::skill::types::SkillCapabilityDependency {
                id: (*id).to_string(),
                required: true,
                min_version: Some("1.0.0".to_string()),
                max_version: None,
                provider: Some("agent".to_string()),
            });
        }
    }
    crate::skill::resolver::SkillReadiness::resolve(&selected, facts, agent_version, "himind-ai")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill::resolver::CapabilityFact;

    #[test]
    fn authoring_branch_checks_versions_without_requiring_unrelated_tools() {
        let manifest = serde_json::from_value(json!({
            "id": AUTHORING_SKILL_ID, "name": "扩展创作", "version": "1.0.0",
            "scope": "organization", "supported_clients": ["agent-skills"],
            "capabilities": [
                {"id":"extension.skill.package","required":false,"min_version":"1.4.3","provider":"agent"},
                {"id":"extension.skill.candidate.save","required":false,"min_version":"1.0.0","provider":"agent"},
                {"id":"extension.skill.candidate.test","required":false,"min_version":"1.1.0","provider":"agent"},
                {"id":"extension.skill.candidate.confirm","required":false,"min_version":"1.1.0","provider":"agent"},
                {"id":"extension.skill.candidate.activate","required":false,"min_version":"1.0.0","provider":"agent"}
            ]
        })).unwrap();
        let mut facts = vec![CapabilityFact {
            id: "extension.skill.package".to_string(),
            version: "1.4.3".to_string(),
            source: "builtin".to_string(),
        }];
        facts.extend([
            "extension.skill.candidate.save",
            "extension.skill.candidate.test",
            "extension.skill.candidate.confirm",
            "extension.skill.candidate.activate",
        ].into_iter().zip(["1.0.0", "1.1.0", "1.1.0", "1.0.0"]).map(|(id, version)| CapabilityFact {
            id: id.to_string(), version: version.to_string(), source: "builtin".to_string(),
        }));
        assert_eq!(
            resolve_authoring_readiness(&manifest, &facts, crate::VERSION, "skill").state,
            "ready"
        );
        let activation = facts
            .iter()
            .position(|fact| fact.id == "extension.skill.candidate.activate")
            .unwrap();
        let missing_activation = facts.remove(activation);
        assert_ne!(
            resolve_authoring_readiness(&manifest, &facts, crate::VERSION, "skill").state,
            "ready"
        );
        facts.insert(activation, missing_activation);
        assert_eq!(
            resolve_authoring_readiness(&manifest, &facts, crate::VERSION, "plugin").state,
            "blocked"
        );
        assert_eq!(
            resolve_authoring_readiness(&manifest, &facts, crate::VERSION, "workflow").state,
            "blocked"
        );
        facts[0].version = "1.4.2".to_string();
        assert_ne!(
            resolve_authoring_readiness(&manifest, &facts, crate::VERSION, "skill").state,
            "ready"
        );
    }
}

/// Stable diagnostic contract returned by Agent-owned extension authoring
/// orchestration capabilities. External AI clients can branch on `code` and
/// `stage` without parsing localized error text.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct AuthoringBlocker {
    pub code: String,
    pub stage: String,
    pub severity: String,
    pub message: String,
    pub remediation: String,
    pub retryable: bool,
}

#[derive(Debug)]
pub(crate) struct AuthoringError {
    payload: Value,
}

impl AuthoringError {
    pub(crate) fn new(payload: Value) -> Self {
        Self { payload }
    }
}

impl fmt::Display for AuthoringError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.payload)
    }
}

impl Error for AuthoringError {}

pub(crate) fn blocker(
    code: impl Into<String>,
    stage: impl Into<String>,
    message: impl Into<String>,
    remediation: impl Into<String>,
    retryable: bool,
) -> AuthoringBlocker {
    AuthoringBlocker {
        code: code.into(),
        stage: stage.into(),
        severity: "error".to_string(),
        message: message.into(),
        remediation: remediation.into(),
        retryable,
    }
}

pub(crate) fn warning(message: impl Into<String>) -> Value {
    json!({"message": message.into()})
}

pub(crate) fn success(kind: &str, details: Value) -> Value {
    let mut output = details;
    if let Some(object) = output.as_object_mut() {
        object.insert("state".to_string(), json!("passed"));
        object.insert("kind".to_string(), json!(kind));
        object.insert("blockers".to_string(), json!([]));
        object
            .entry("warnings".to_string())
            .or_insert_with(|| json!([]));
        object
            .entry("next_steps".to_string())
            .or_insert_with(|| json!([]));
    }
    output
}

pub(crate) fn blocked(
    kind: &str,
    blockers: Vec<AuthoringBlocker>,
    warnings: Vec<Value>,
    next_steps: Vec<String>,
) -> Value {
    json!({
        "state": "blocked",
        "kind": kind,
        "blockers": blockers,
        "warnings": warnings,
        "next_steps": next_steps,
    })
}

pub(crate) fn blocked_error(
    kind: &str,
    blockers: Vec<AuthoringBlocker>,
    warnings: Vec<Value>,
    next_steps: Vec<String>,
) -> Box<dyn Error> {
    Box::new(AuthoringError::new(blocked(
        kind, blockers, warnings, next_steps,
    )))
}

pub(crate) fn operation_error(
    kind: &str,
    stage: &str,
    error: impl std::fmt::Display,
    remediation: &str,
) -> Box<dyn Error> {
    operation_error_with_code(
        kind,
        stage,
        "extension_operation_failed",
        error,
        remediation,
    )
}

pub(crate) fn operation_error_with_code(
    kind: &str,
    stage: &str,
    code: &str,
    error: impl std::fmt::Display,
    remediation: &str,
) -> Box<dyn Error> {
    blocked_error(
        kind,
        vec![blocker(code, stage, error.to_string(), remediation, true)],
        Vec::new(),
        vec![format!("修复 {stage} 阶段后重新调用 extension.test")],
    )
}

pub(crate) fn payload_from_error(error: &dyn Error) -> Value {
    serde_json::from_str::<Value>(&error.to_string()).unwrap_or_else(|_| {
        blocked(
            "unknown",
            vec![blocker(
                "extension_operation_failed",
                "unknown",
                error.to_string(),
                "根据 message 修复后重试",
                true,
            )],
            Vec::new(),
            Vec::new(),
        )
    })
}
