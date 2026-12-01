use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Component, Path};

const MAX_ID_BYTES: usize = 160;
const MAX_TITLE_CHARS: usize = 240;
const MAX_SUMMARY_CHARS: usize = 2_000;
const MAX_PATH_CHARS: usize = 1_024;
const MAX_TASKS: usize = 128;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionStatus {
    Draft,
    AwaitingAssignment,
    Planned,
    AwaitingConfirmation,
    Active,
    Waiting,
    Completed,
    Failed,
    Canceled,
}

impl MissionStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::AwaitingAssignment => "awaiting_assignment",
            Self::Planned => "planned",
            Self::AwaitingConfirmation => "awaiting_confirmation",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value {
            "draft" => Ok(Self::Draft),
            "awaiting_assignment" => Ok(Self::AwaitingAssignment),
            "planned" => Ok(Self::Planned),
            "awaiting_confirmation" => Ok(Self::AwaitingConfirmation),
            "active" => Ok(Self::Active),
            "waiting" => Ok(Self::Waiting),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "canceled" => Ok(Self::Canceled),
            other => Err(format!("unknown mission status: {other}").into()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatus {
    Proposed,
    Blocked,
    Ready,
    Running,
    AwaitingVerification,
    Failed,
    Completed,
    Canceled,
}

impl TaskStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Blocked => "blocked",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::AwaitingVerification => "awaiting_verification",
            Self::Failed => "failed",
            Self::Completed => "completed",
            Self::Canceled => "canceled",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value {
            "proposed" => Ok(Self::Proposed),
            "blocked" => Ok(Self::Blocked),
            "ready" => Ok(Self::Ready),
            "running" => Ok(Self::Running),
            "awaiting_verification" => Ok(Self::AwaitingVerification),
            "failed" => Ok(Self::Failed),
            "completed" => Ok(Self::Completed),
            "canceled" => Ok(Self::Canceled),
            other => Err(format!("unknown task status: {other}").into()),
        }
    }
}

/// A Mission resolves an exact expert asset; changing the library cannot change
/// an already reviewed plan. The digest is part of each task's plan hash.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionExpertPin {
    pub expert_id: String,
    pub expert_version: String,
    pub expert_digest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_pins: Vec<MissionSkillPin>,
}

/// Exact installed Skill package content reviewed with the expert assignment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionSkillPin {
    pub skill_id: String,
    pub skill_version: String,
    pub skill_digest: String,
}

pub(super) fn validate_skill_pin_format(pin: &MissionExpertPin) -> Result<(), Box<dyn Error>> {
    if pin.skill_pins.len() > 16 {
        return Err("expert may pin at most 16 skills".into());
    }
    let mut ids = HashSet::new();
    for skill in &pin.skill_pins {
        require_id("skill_pin.skill_id", &skill.skill_id)?;
        crate::skill::manifest::validate_skill_id(&skill.skill_id)?;
        if !ids.insert(&skill.skill_id) {
            return Err("duplicate pinned skill dependency".into());
        }
        require_text(
            "skill_pin.skill_version",
            &skill.skill_version,
            MAX_ID_BYTES,
        )?;
        if skill.skill_version != skill.skill_version.trim()
            || !skill
                .skill_version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
            || !crate::path_guard::is_safe_dir_name(&skill.skill_version)
        {
            return Err("invalid skill_pin.skill_version".into());
        }
        let digest = skill
            .skill_digest
            .strip_prefix("sha256:")
            .ok_or("skill_pin.skill_digest must be sha256:<64 hex characters>")?;
        require_sha256(digest)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionBinding {
    /// Optional concrete configuration; omission retains historical routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_instance_id: Option<String>,
    /// Absent for generic experts and historical plans without an expert pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<MissionExpertPin>,
    pub executor: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub role_id: String,
    /// Optional service profile identity. Built-in model aliases already encode
    /// the service, but missions need to explain and audit the choice without
    /// parsing the alias. External runtimes may leave this empty.
    #[serde(default)]
    pub service_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionTaskSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub objective: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub read_paths: Vec<String>,
    #[serde(default)]
    pub write_paths: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub required_checks: Vec<String>,
    pub execution: ExecutionBinding,
    #[serde(default)]
    pub repair_of: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionBudget {
    pub max_rounds: u32,
    pub max_minutes: u32,
    pub max_repair_attempts: u32,
    #[serde(default)]
    pub max_total_tokens: Option<u64>,
    #[serde(default)]
    pub max_cost: Option<f64>,
    /// Explicit comparison unit. Legacy undeclared cost limits remain fail-closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionBudgetIncrease {
    pub request_id: String,
    pub expected_plan_sha256: String,
    #[serde(default)]
    pub additional_rounds: u32,
    #[serde(default)]
    pub additional_minutes: u32,
    #[serde(default)]
    pub additional_repair_attempts: u32,
    #[serde(default)]
    pub additional_tokens: Option<u64>,
    #[serde(default)]
    pub unlimited_tokens: bool,
    #[serde(default)]
    pub additional_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_verification_override: Option<MissionLegacyVerificationOverride>,
}

/// Observations only. Evidence references are opaque strings, never path grants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionFeedbackInput {
    pub request_id: String,
    pub expected_plan_sha256: String,
    pub target_task_ids: Vec<String>,
    pub message: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionFeedbackSubmit {
    pub mission_id: String,
    pub input: MissionFeedbackInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionMessageKind {
    Message,
    Question,
    Instruction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionMessageInput {
    pub request_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    pub kind: MissionMessageKind,
    #[serde(default)]
    pub target_task_ids: Vec<String>,
    pub message: String,
}

impl MissionMessageInput {
    /// Conservative routing for the unified composer. Ambiguous requests stay
    /// read-only and ask for clarification; they never grant change authority.
    pub(crate) fn resolved(&self) -> Self {
        let mut input = self.clone();
        if input.kind != MissionMessageKind::Message {
            return input;
        }
        let text = input.message.trim().to_lowercase();
        let ambiguous = [
            "能否",
            "是否可以",
            "可不可以",
            "要不要",
            "would you",
            "could we",
            "can we",
            "?",
            "？",
        ]
        .iter()
        .any(|part| text.contains(part));
        let question = [
            "为什么",
            "为何",
            "进展",
            "状态",
            "到哪",
            "还没开始",
            "what is",
            "why ",
            "status",
            "progress",
        ]
        .iter()
        .any(|part| text.contains(part));
        let imperative = [
            "请增加",
            "请新增",
            "请调整",
            "请修改",
            "请改为",
            "增加",
            "新增",
            "改为",
            "调整优先",
            "优先处理",
            "实现",
            "补充",
            "请支持",
            "add ",
            "change ",
            "implement ",
            "prioritize ",
        ]
        .iter()
        .any(|part| text.starts_with(part));
        input.kind = if imperative && !ambiguous {
            MissionMessageKind::Instruction
        } else if question && !imperative {
            MissionMessageKind::Question
        } else {
            MissionMessageKind::Message
        };
        input
    }
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        require_text("request_id", &self.request_id, 200)?;
        require_sha256(&self.expected_plan_sha256)?;
        require_text("message", &self.message, 8_000)?;
        if self.target_task_ids.len() > 32 {
            return Err("target_task_ids exceeds 32 items".into());
        }
        let mut ids = HashSet::new();
        for id in &self.target_task_ids {
            require_id("target_task_ids", id)?;
            if !ids.insert(id) {
                return Err("target_task_ids must be unique".into());
            }
        }
        if matches!(self.kind, MissionMessageKind::Instruction) && self.message.trim().is_empty() {
            return Err("instruction cannot be empty".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct MissionMessageResult {
    pub request_id: String,
    pub status: String,
    pub answer: String,
    pub plan_revision: u64,
    pub plan_sha256: String,
    pub event_sequence: u64,
    #[serde(default)]
    pub plan_change: Option<MissionPlanChangeProposal>,
}

/// A coordinator proposal is data only. The host revalidates every binding,
/// graph edge, budget and authorization before committing it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionPlanChangeProposal {
    #[serde(default)]
    pub mission_id: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub instruction_request_id: String,
    #[serde(default)]
    pub expected_plan_revision: u64,
    #[serde(default)]
    pub expected_plan_sha256: String,
    pub summary: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub added_roles: Vec<MissionRoleAssignment>,
    #[serde(default)]
    pub added_tasks: Vec<MissionTaskSpec>,
    #[serde(default)]
    pub updates: Vec<MissionPlanTaskUpdate>,
    #[serde(default)]
    pub cancel_task_ids: Vec<String>,
    #[serde(default)]
    pub required_acceptance: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionPlanTaskUpdate {
    pub task_id: String,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub objective: Option<String>,
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    #[serde(default)]
    pub acceptance_criteria: Option<Vec<String>>,
    #[serde(default)]
    pub required_checks: Option<Vec<String>>,
    #[serde(default)]
    pub role_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionPlanChangeAuthorization {
    #[serde(default)]
    pub read_paths: Vec<String>,
    #[serde(default)]
    pub write_paths: Vec<String>,
    pub authorized_by: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionPlanChangeApply {
    pub mission_id: String,
    pub request_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    #[serde(default)]
    pub authorization: Option<MissionPlanChangeAuthorization>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct MissionPlanChangeResult {
    pub request_id: String,
    pub status: String,
    pub summary: String,
    pub plan_revision: u64,
    pub plan_sha256: String,
    pub added_task_ids: Vec<String>,
    pub updated_task_ids: Vec<String>,
    pub canceled_task_ids: Vec<String>,
    pub authorization_read_paths: Vec<String>,
    pub authorization_write_paths: Vec<String>,
    pub event_sequence: u64,
}

impl MissionPlanChangeProposal {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        require_id("plan_change.mission_id", &self.mission_id)?;
        require_id("plan_change.request_id", &self.request_id)?;
        require_text(
            "plan_change.instruction_request_id",
            &self.instruction_request_id,
            200,
        )?;
        require_sha256(&self.expected_plan_sha256)?;
        require_text("plan_change.summary", &self.summary, 2_000)?;
        if self.rationale.chars().count() > 4_000 {
            return Err("plan_change.rationale exceeds 4000 characters".into());
        }
        if self.added_roles.len() > 16
            || self.added_tasks.len() > 8
            || self.updates.len() > 32
            || self.cancel_task_ids.len() > 32
            || self.required_acceptance.len() > 32
            || self.added_roles.is_empty()
                && self.added_tasks.is_empty()
                && self.updates.is_empty()
                && self.cancel_task_ids.is_empty()
        {
            return Err("plan_change operation count is empty or exceeds its limit".into());
        }
        for item in &self.required_acceptance {
            require_text("plan_change.required_acceptance", item, 2_000)?;
        }
        let mut roles = HashSet::new();
        for role in &self.added_roles {
            require_id("plan_change.role_id", &role.role_id)?;
            require_text("plan_change.role.label", &role.label, 240)?;
            require_text("plan_change.role.executor", &role.executor, MAX_ID_BYTES)?;
            if !roles.insert(&role.role_id) {
                return Err("plan_change role ids must be unique".into());
            }
            let pin = role
                .expert
                .as_ref()
                .ok_or("added roles require an exact installed expert pin")?;
            super::validate_expert_pin(pin)?;
        }
        let mut task_ids = HashSet::new();
        for task in &self.added_tasks {
            validate_execution_binding(task)?;
            if !task.repair_of.is_empty() {
                return Err(
                    "runtime plan additions cannot masquerade as failed-task repairs".into(),
                );
            }
            if !task_ids.insert(&task.id) {
                return Err("added task ids must be unique".into());
            }
        }
        let mut updated = HashSet::new();
        for update in &self.updates {
            require_id("plan_change.update.task_id", &update.task_id)?;
            if update.priority.is_some_and(|priority| priority > 100) {
                return Err("task priority must be 0..100".into());
            };
            if !updated.insert(&update.task_id) {
                return Err("updated task ids must be unique".into());
            }
            if let Some(title) = &update.title {
                require_text("plan_change.update.title", title, MAX_TITLE_CHARS)?;
            }
            if let Some(objective) = &update.objective {
                require_text("plan_change.update.objective", objective, 8_000)?;
            }
            if let Some(role_id) = &update.role_id {
                require_id("plan_change.update.role_id", role_id)?;
            }
            if let Some(dependencies) = &update.depends_on {
                if dependencies.len() > MAX_TASKS {
                    return Err("updated dependency list exceeds the task limit".into());
                }
                let mut unique = HashSet::new();
                for dependency in dependencies {
                    require_id("plan_change.update.depends_on", dependency)?;
                    if !unique.insert(dependency) {
                        return Err("updated dependencies must be unique".into());
                    }
                }
            }
            for (name, values) in [
                ("acceptance_criteria", &update.acceptance_criteria),
                ("required_checks", &update.required_checks),
            ] {
                if let Some(values) = values {
                    if !(1..=32).contains(&values.len()) {
                        return Err(format!("updated {name} requires 1..32 items").into());
                    }
                    for value in values {
                        require_text(name, value, 2_000)?;
                    }
                }
            }
            if let Some(checks) = &update.required_checks {
                for check in checks {
                    super::checks::validate_required_check(check)?;
                }
            }
        }
        let mut canceled = HashSet::new();
        for id in &self.cancel_task_ids {
            require_id("plan_change.cancel_task_id", id)?;
            if !canceled.insert(id) {
                return Err("canceled task ids must be unique".into());
            }
        }
        if updated.iter().any(|id| canceled.contains(id)) {
            return Err("one plan change cannot both update and cancel a task".into());
        }
        if task_ids
            .iter()
            .any(|id| updated.contains(id) || canceled.contains(id))
        {
            return Err("added task ids conflict with another change operation".into());
        }
        Ok(())
    }
}

impl MissionFeedbackInput {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        require_text("request_id", &self.request_id, 200)?;
        require_sha256(&self.expected_plan_sha256)?;
        if !(1..=8).contains(&self.target_task_ids.len()) {
            return Err("target_task_ids must contain 1..8 unique tasks".into());
        }
        let mut seen = HashSet::new();
        for id in &self.target_task_ids {
            require_id("target_task_ids", id)?;
            if !seen.insert(id) {
                return Err("target_task_ids must be unique".into());
            }
        }
        // Review notes may contain line breaks; preserve the exact payload.
        if self.message.trim().is_empty()
            || self.message.chars().count() > 8_000
            || self
                .message
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err("message must contain 1..8000 characters of review text".into());
        }
        if self.evidence_refs.len() > 16 {
            return Err("evidence_refs exceeds 16 items".into());
        }
        for reference in &self.evidence_refs {
            require_text("evidence_refs", reference, 1_024)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod feedback_tests {
    use super::*;

    fn input() -> MissionFeedbackInput {
        MissionFeedbackInput {
            request_id: "review".into(),
            expected_plan_sha256: "a".repeat(64),
            target_task_ids: vec!["task-1".into()],
            message: "待核实\nsecond line".into(),
            evidence_refs: vec![],
        }
    }

    #[test]
    fn mission_feedback_contract_enforces_character_and_collection_bounds() {
        let mut maximum = input();
        maximum.request_id = "界".repeat(200);
        maximum.message = "界".repeat(8_000);
        maximum.target_task_ids = (0..8).map(|n| format!("task-{n}")).collect();
        maximum.evidence_refs = vec!["界".repeat(1_024); 16];
        maximum.validate().unwrap();
        for field in [
            "request",
            "message",
            "targets",
            "refs",
            "reference",
            "duplicate",
            "empty_targets",
            "empty_message",
            "blank_message",
            "blank_request",
            "hash",
            "control",
        ] {
            let mut invalid = maximum.clone();
            match field {
                "request" => invalid.request_id.push('界'),
                "message" => invalid.message.push('界'),
                "targets" => invalid.target_task_ids.push("task-9".into()),
                "refs" => invalid.evidence_refs.push("extra".into()),
                "reference" => invalid.evidence_refs[0].push('界'),
                "duplicate" => invalid.target_task_ids[1] = invalid.target_task_ids[0].clone(),
                "empty_targets" => invalid.target_task_ids.clear(),
                "empty_message" => invalid.message.clear(),
                "blank_message" => invalid.message = " \n\t".into(),
                "blank_request" => invalid.request_id = " ".into(),
                "hash" => invalid.expected_plan_sha256 = "z".repeat(64),
                _ => invalid.message = "note\0injection".into(),
            }
            assert!(invalid.validate().is_err(), "{field}");
        }
        input().validate().unwrap();
    }

    #[test]
    fn mission_feedback_contract_rejects_unknown_envelope_and_input_fields() {
        let valid = serde_json::json!({"mission_id":"mission-test","input":input()});
        serde_json::from_value::<MissionFeedbackSubmit>(valid.clone()).unwrap();
        let mut invalid = valid.clone();
        invalid["approve_paths"] = serde_json::json!(["C:/private"]);
        assert!(serde_json::from_value::<MissionFeedbackSubmit>(invalid).is_err());
        let mut invalid = valid;
        invalid["input"]["passed"] = serde_json::json!(true);
        assert!(serde_json::from_value::<MissionFeedbackSubmit>(invalid).is_err());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionSourceBaseline {
    pub source_reference: String,
    pub captured_at: String,
    pub artifact_sha256: String,
    pub files: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionLegacyVerificationOverride {
    pub expected_pause_event_id: String,
    pub expected_runtime_failure_event_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionVerificationRetry {
    pub request_id: String,
    pub expected_plan_sha256: String,
    pub expected_verification_run_id: String,
    #[serde(default)]
    pub source_baseline: Option<MissionSourceBaseline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_verification_override: Option<MissionLegacyVerificationOverride>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionPlanProposal {
    /// Omitted historical plans retain serial scheduling and their original hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduling: Option<super::parallel::MissionScheduling>,
    pub summary: String,
    pub tasks: Vec<MissionTaskSpec>,
    pub required_acceptance: Vec<String>,
    pub budget: MissionBudget,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionPlanMode {
    Imported,
    Generated,
}

impl MissionPlanMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "imported",
            Self::Generated => "generated",
        }
    }
    pub(crate) fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value {
            "imported" => Ok(Self::Imported),
            "generated" => Ok(Self::Generated),
            other => Err(format!("unknown mission plan mode: {other}").into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionWorkflowPin {
    pub workflow_id: String,
    pub workflow_version: String,
    pub workflow_sha256: String,
    #[serde(default)]
    pub entrypoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionRoleAssignment {
    /// Optional concrete configuration; omission retains historical routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<MissionExpertPin>,
    /// Explicitly records whether this assignment selected a pinned specialist
    /// or the generic task lead. `None` is retained for historical records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert_selection: Option<MissionExpertSelection>,
    pub role_id: String,
    #[serde(default)]
    pub label: String,
    pub executor: String,
    #[serde(default)]
    pub service_id: String,
    #[serde(default)]
    pub model: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionExpertSelection {
    Generic,
    Specialized,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionTaskRoleMapping {
    pub task_id: String,
    pub role_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAssignment {
    pub roles: Vec<MissionRoleAssignment>,
    #[serde(default)]
    pub task_roles: Vec<MissionTaskRoleMapping>,
    pub applied_by: String,
    pub applied_at: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionHandoff {
    pub idempotency_key: String,
    pub source_client: String,
    pub source_reference: String,
    #[serde(default)]
    pub source_message_refs: Vec<String>,
    #[serde(default)]
    pub context_summary: String,
    pub request_sha256: String,
    pub received_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionHandoffInput {
    pub idempotency_key: String,
    pub source_client: String,
    pub source_reference: String,
    #[serde(default)]
    pub source_message_refs: Vec<String>,
    #[serde(default)]
    pub context_summary: String,
    pub title: String,
    #[serde(default)]
    pub objective: String,
    pub workspace: MissionWorkspace,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    pub workflow: MissionWorkflowPin,
    pub plan_mode: MissionPlanMode,
    #[serde(default)]
    pub imported_plan: Option<MissionPlanProposal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAssignmentInput {
    pub roles: Vec<MissionRoleAssignment>,
    #[serde(default)]
    pub task_roles: Vec<MissionTaskRoleMapping>,
    pub applied_by: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionAdjustmentMode {
    Automatic,
    ConfirmChanges,
}

impl Default for MissionAdjustmentMode {
    fn default() -> Self {
        Self::Automatic
    }
}

fn is_default_mission_adjustment_mode(mode: &MissionAdjustmentMode) -> bool {
    *mode == MissionAdjustmentMode::Automatic
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionWorkspace {
    pub root: String,
    /// Only an explicit native mode selects autonomous executor tools. Missing
    /// historical values retain the legacy route and their serialized hashes.
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_mission_execution_mode"
    )]
    pub execution_mode: String,
    /// Empty historical values retain workspace confinement. Full access is a
    /// user choice confirmed with the plan, never inferred from a tool error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub permission_mode: String,
    /// Historical missions default to scoped automatic adjustments. This field
    /// is omitted for that default so existing plan hashes remain stable.
    #[serde(default, skip_serializing_if = "is_default_mission_adjustment_mode")]
    pub adjustment_mode: MissionAdjustmentMode,
    #[serde(default)]
    pub read_scope: Vec<String>,
    #[serde(default)]
    pub write_scope: Vec<String>,
}

fn validate_mission_execution_mode(mode: &str) -> Result<(), &'static str> {
    if !matches!(mode, "" | "native_tools") {
        return Err("execution_mode must be empty (legacy) or native_tools");
    }
    Ok(())
}

fn deserialize_mission_execution_mode<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mode = String::deserialize(deserializer)?;
    validate_mission_execution_mode(&mode).map_err(serde::de::Error::custom)?;
    Ok(mode)
}

fn validate_workspace_execution_contract(
    workspace: &MissionWorkspace,
) -> Result<(), Box<dyn Error>> {
    validate_mission_execution_mode(&workspace.execution_mode)?;
    if workspace.execution_mode == "native_tools"
        && !matches!(
            workspace.permission_mode.as_str(),
            "read_only" | "workspace_write" | "full_access"
        )
    {
        return Err(
            "native_tools requires an explicit read_only, workspace_write or full_access permission_mode"
                .into(),
        );
    }
    if workspace.permission_mode == "read_only"
        && (workspace.execution_mode != "native_tools" || !workspace.write_scope.is_empty())
    {
        return Err("read_only requires native_tools and an empty workspace write scope".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionCreateInput {
    pub title: String,
    #[serde(default)]
    pub objective: String,
    pub workspace: MissionWorkspace,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionConfirmation {
    pub plan_sha256: String,
    pub selected_task_ids: Vec<String>,
    #[serde(default)]
    pub approved_read_paths: Vec<String>,
    #[serde(default)]
    pub approved_absolute_read_paths: Vec<String>,
    #[serde(default)]
    pub approved_absolute_write_paths: Vec<String>,
    pub approved_paths: Vec<String>,
    pub confirmed_by: String,
    pub confirmed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionTaskView {
    pub spec: MissionTaskSpec,
    pub status: TaskStatus,
    pub attempt_run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_resolution: Option<super::store::MissionAttemptResolution>,
    /// Verification run admitted by the host before execution. Results from any
    /// other run id are rejected, preventing caller self-certification.
    pub verification_run_id: String,
    pub verification_passed: Option<bool>,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct MissionCostUsage {
    pub buckets: std::collections::BTreeMap<String, f64>,
    pub unknown_runs: u64,
    pub comparable: bool,
}

/// Additive v1 DTO shared by list, inbox and detail; never grants permission.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct MissionEffectiveWait {
    pub contract_version: String,
    pub plan_sha256: String,
    pub cursor: u64,
    pub reason: String,
    pub actor: String,
    pub budget_reason: Option<String>,
    pub environment_blocked: bool,
    pub can_increase_budget: bool,
    pub can_resume: bool,
}

fn default_plan_mode() -> MissionPlanMode {
    MissionPlanMode::Generated
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduling: Option<super::parallel::MissionScheduling>,
    pub schema_version: String,
    pub mission_id: String,
    pub title: String,
    pub objective: String,
    pub status: MissionStatus,
    pub workspace: MissionWorkspace,
    pub acceptance_criteria: Vec<String>,
    pub plan_revision: u64,
    pub plan_sha256: String,
    pub plan_summary: String,
    pub required_acceptance: Vec<String>,
    /// Tasks in the current plan revision before confirmation. These are a
    /// review projection only; they never make a task dispatchable.
    #[serde(default)]
    pub proposed_tasks: Vec<MissionTaskSpec>,
    pub budget: Option<MissionBudget>,
    #[serde(default)]
    pub cost_usage: MissionCostUsage,
    #[serde(default)]
    pub effective_wait: Option<MissionEffectiveWait>,
    /// Accumulated usage from dispatched LocalRuns. `None` keeps the distinction
    /// between "not declared" and "not reported"; an empty struct is not used to
    /// imply that a Runtime consumed zero tokens.
    #[serde(default)]
    pub usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    #[serde(default)]
    pub handoff: Option<MissionHandoff>,
    #[serde(default)]
    pub workflow: Option<MissionWorkflowPin>,
    #[serde(default)]
    pub assignment: Option<MissionAssignment>,
    #[serde(default = "default_plan_mode")]
    pub plan_mode: MissionPlanMode,
    pub confirmation: Option<MissionConfirmation>,
    pub tasks: Vec<MissionTaskView>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionEvent {
    pub event_id: String,
    pub mission_id: String,
    pub sequence: u64,
    pub event_type: String,
    #[serde(default)]
    pub task_id: String,
    pub summary: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    pub occurred_at: String,
}

pub(crate) fn validate_workflow_pin(pin: &MissionWorkflowPin) -> Result<(), Box<dyn Error>> {
    require_id("workflow.workflow_id", &pin.workflow_id)?;
    if pin.workflow_version.trim().is_empty() || pin.workflow_version.chars().count() > 80 {
        return Err(
            "workflow.workflow_version is required and must be at most 80 characters".into(),
        );
    }
    if !pin
        .workflow_version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return Err("workflow.workflow_version contains unsupported characters".into());
    }
    require_sha256(&pin.workflow_sha256)?;
    if pin.entrypoint.chars().count() > MAX_ID_BYTES {
        return Err("workflow.entrypoint exceeds 160 characters".into());
    }
    Ok(())
}

/// A role the selected workflow makes available for assignment. The resolver is
/// host-owned: client UI never invents role IDs or claims a service is usable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionRoleOption {
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub recommended_expert: Option<MissionExpertPin>,
    #[serde(default)]
    pub recommendation_reason: String,
    pub role_id: String,
    pub label: String,
    pub brief: String,
    /// Empty means the workflow leaves executor choice to the assignment UI.
    pub recommended_executor: String,
    /// Empty means the executor uses its own model configuration.
    pub recommended_service_id: String,
    pub recommended_model: String,
    pub model_override_supported: bool,
    pub availability: String,
    pub unavailable_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAssignmentOptions {
    #[serde(default)]
    pub recommendation_warnings: Vec<String>,
    pub workflow_id: String,
    pub workflow_version: String,
    pub workflow_sha256: String,
    pub roles: Vec<MissionRoleOption>,
    pub experts: Vec<crate::expert::ExpertSummary>,
    pub executors: Vec<crate::app::mission_commands::MissionExecutionOption>,
    pub source: String,
}

pub(crate) fn validate_assignment(
    assignment: &MissionAssignmentInput,
) -> Result<(), Box<dyn Error>> {
    require_text("assignment.applied_by", &assignment.applied_by, 160)?;
    if assignment.roles.is_empty() {
        return Err("assignment must contain at least one role".into());
    }
    if assignment.roles.len() > 32 {
        return Err("assignment may contain at most 32 roles".into());
    }
    let mut ids = HashSet::new();
    for role in &assignment.roles {
        require_id("assignment.role_id", &role.role_id)?;
        if let Some(pin) = &role.expert {
            validate_skill_pin_format(pin)?;
        }
        validate_role_expert_selection(role)?;
        if !ids.insert(role.role_id.as_str()) {
            return Err(format!("duplicate assigned role: {}", role.role_id).into());
        }
        let executor = role.executor.trim();
        require_text("assignment.executor", executor, MAX_ID_BYTES)?;
        let fixture_enabled = executor == "himind.fixture"
            && std::env::var("HIMIND_WORKFLOW_RUNTIME_FIXTURE").as_deref() == Ok("1");
        let supported = fixture_enabled
            || matches!(
                executor,
                "himind.builtin" | "personal.codex" | "personal.github-copilot"
            )
            || crate::runtime::acp::is_provider(executor);
        if !supported {
            return Err(format!(
                "assigned role {} uses unsupported executor: {executor}",
                role.role_id
            )
            .into());
        }
        crate::workflow::validate_runtime_instance(executor, role.runtime_instance_id.as_deref())?;
        if !role.model.trim().is_empty() {
            crate::workflow::validate_model_alias(&role.model)
                .map_err(|error| format!("assigned role {} model: {error}", role.role_id))?;
            crate::workflow::model_alias_matches_provider(executor, &role.model).map_err(
                |error| format!("assigned role {} model/provider: {error}", role.role_id),
            )?;
        }
        if !role.service_id.trim().is_empty() {
            let alias_service = if crate::runtime::acp::is_provider(executor) {
                require_text("assignment.service_id", &role.service_id, MAX_ID_BYTES)?;
                crate::workflow::acp_alias_catalog_service_id(executor, &role.model)?
            } else {
                require_id("assignment.service_id", &role.service_id)?;
                crate::workflow::model_alias_parts(&role.model)
                    .map(|(_, service, _)| service.to_string())
                    .unwrap_or_default()
            };
            if !alias_service.is_empty() && alias_service != role.service_id {
                return Err(format!(
                    "assigned role {} service_id does not match model alias",
                    role.role_id
                )
                .into());
            }
        }
    }
    let mut task_ids = HashSet::new();
    for mapping in &assignment.task_roles {
        require_id("assignment.task_roles.task_id", &mapping.task_id)?;
        require_id("assignment.task_roles.role_id", &mapping.role_id)?;
        if !ids.contains(mapping.role_id.as_str()) {
            return Err(format!(
                "task role mapping references unassigned role: {}",
                mapping.role_id
            )
            .into());
        }
        if !task_ids.insert(mapping.task_id.as_str()) {
            return Err(format!("duplicate task role mapping: {}", mapping.task_id).into());
        }
    }
    Ok(())
}

pub(crate) fn validate_role_expert_selection(
    role: &MissionRoleAssignment,
) -> Result<(), Box<dyn Error>> {
    if matches!(
        (role.expert_selection, role.expert.is_some()),
        (Some(MissionExpertSelection::Generic), true)
            | (Some(MissionExpertSelection::Specialized), false)
    ) {
        return Err(format!(
            "assigned role {} expert selection does not match its pinned expert",
            role.role_id
        )
        .into());
    }
    Ok(())
}

pub(crate) fn validate_handoff_input(input: &MissionHandoffInput) -> Result<(), Box<dyn Error>> {
    require_text("handoff.idempotency_key", &input.idempotency_key, 200)?;
    require_id("handoff.source_client", &input.source_client)?;
    require_text("handoff.source_reference", &input.source_reference, 1_000)?;
    if input.source_message_refs.len() > 200 {
        return Err("handoff may reference at most 200 source messages".into());
    }
    if input.context_summary.chars().count() > MAX_SUMMARY_CHARS {
        return Err(
            format!("handoff.context_summary exceeds {MAX_SUMMARY_CHARS} characters").into(),
        );
    }
    validate_create(&MissionCreateInput {
        title: input.title.clone(),
        objective: input.objective.clone(),
        workspace: input.workspace.clone(),
        acceptance_criteria: input.acceptance_criteria.clone(),
    })?;
    validate_workflow_pin(&input.workflow)?;
    match (input.plan_mode, input.imported_plan.as_ref()) {
        (MissionPlanMode::Imported, None) => {
            return Err("imported plan mode requires imported_plan".into());
        }
        (MissionPlanMode::Generated, Some(_)) => {
            return Err("generated plan mode must not include imported_plan".into());
        }
        (MissionPlanMode::Imported, Some(proposal)) => validate_proposal(proposal)?,
        (MissionPlanMode::Generated, None) => {}
    }
    Ok(())
}

pub(crate) fn apply_assignment_to_plan(
    proposal: &MissionPlanProposal,
    assignment: &MissionAssignmentInput,
) -> Result<MissionPlanProposal, Box<dyn Error>> {
    validate_assignment(assignment)?;
    let by_role = assignment
        .roles
        .iter()
        .map(|role| (role.role_id.as_str(), role))
        .collect::<HashMap<_, _>>();
    let mapped_roles = assignment
        .task_roles
        .iter()
        .map(|mapping| (mapping.task_id.as_str(), mapping.role_id.as_str()))
        .collect::<HashMap<_, _>>();
    let mut next = proposal.clone();
    for task in &mut next.tasks {
        let role_id = mapped_roles
            .get(task.id.as_str())
            .copied()
            .unwrap_or(task.execution.role_id.as_str());
        let role = by_role
            .get(role_id)
            .ok_or_else(|| format!("task {} uses unassigned role {}", task.id, role_id))?;
        task.execution.role_id = role.role_id.trim().to_string();
        task.execution.executor = role.executor.trim().to_string();
        task.execution.runtime_instance_id = role.runtime_instance_id.clone();
        task.execution.service_id = role.service_id.trim().to_string();
        task.execution.model = role.model.trim().to_string();
        task.execution.expert = role.expert.clone();
    }
    validate_proposal(&next)?;
    Ok(next)
}

pub(crate) fn validate_create(input: &MissionCreateInput) -> Result<(), Box<dyn Error>> {
    validate_workspace_execution_contract(&input.workspace)?;
    if !matches!(
        input.workspace.permission_mode.as_str(),
        "" | "read_only" | "workspace_write" | "full_access"
    ) {
        return Err("permission_mode must be read_only, workspace_write or full_access".into());
    }
    require_text("title", &input.title, MAX_TITLE_CHARS)?;
    if input.objective.chars().count() > MAX_SUMMARY_CHARS {
        return Err(format!("objective exceeds {MAX_SUMMARY_CHARS} characters").into());
    }
    require_text("workspace.root", &input.workspace.root, MAX_PATH_CHARS)?;
    validate_workspace_root(&input.workspace.root)?;
    validate_paths("workspace.read_scope", &input.workspace.read_scope)?;
    validate_paths("workspace.write_scope", &input.workspace.write_scope)?;
    validate_criteria("acceptance_criteria", &input.acceptance_criteria)?;
    Ok(())
}

pub(crate) fn validate_proposal(proposal: &MissionPlanProposal) -> Result<(), Box<dyn Error>> {
    if let Some(scheduling) = &proposal.scheduling {
        if !(1..=16).contains(&scheduling.max_active_tasks)
            || scheduling
                .executor_limits
                .values()
                .any(|limit| !(1..=16).contains(limit))
        {
            return Err("scheduling limits must be in 1..=16".into());
        }
        for (task_id, resources) in &scheduling.task_resources {
            if !proposal.tasks.iter().any(|task| &task.id == task_id) {
                return Err("scheduling references an unknown task".into());
            }
            for resource in resources {
                require_text("exclusive resource", resource, 160)?;
            }
        }
        for executor in scheduling.executor_limits.keys() {
            require_text("executor limit", executor, 160)?;
        }
    }
    require_text("plan.summary", &proposal.summary, MAX_SUMMARY_CHARS)?;
    if proposal.tasks.is_empty() {
        return Err("plan must contain at least one task".into());
    }
    if proposal.tasks.len() > MAX_TASKS {
        return Err(format!("plan may contain at most {MAX_TASKS} tasks").into());
    }
    validate_criteria("plan.required_acceptance", &proposal.required_acceptance)?;
    if proposal.budget.max_rounds == 0
        || proposal.budget.max_minutes == 0
        || proposal.budget.max_repair_attempts > 2
    {
        return Err("plan budget must be positive and repair attempts must be <= 2".into());
    }
    if proposal.budget.max_total_tokens == Some(0) {
        return Err("max_total_tokens must be positive when declared".into());
    }
    if proposal
        .budget
        .max_cost
        .is_some_and(|cost| !cost.is_finite() || cost <= 0.0)
    {
        return Err("max_cost must be a positive finite number when declared".into());
    }
    validate_task_graph(&proposal.tasks)
}

pub(crate) fn validate_task_graph(tasks: &[MissionTaskSpec]) -> Result<(), Box<dyn Error>> {
    let mut ids = HashSet::new();
    for task in tasks {
        require_id("task.id", &task.id)?;
        require_text("task.title", &task.title, MAX_TITLE_CHARS)?;
        validate_execution_binding(task)?;
        if !ids.insert(task.id.as_str()) {
            return Err(format!("duplicate task id: {}", task.id).into());
        }
        validate_paths("task.read_paths", &task.read_paths)?;
        validate_paths("task.write_paths", &task.write_paths)?;
        validate_criteria("task.acceptance_criteria", &task.acceptance_criteria)?;
        validate_criteria("task.required_checks", &task.required_checks)?;
        if task.required_checks.is_empty() || task.required_checks.len() > 32 {
            return Err("each task must declare 1 to 32 executable required checks".into());
        }
        for check in &task.required_checks {
            super::checks::validate_required_check(check)?;
        }
    }
    for task in tasks {
        for dependency in &task.depends_on {
            if !ids.contains(dependency.as_str()) {
                return Err(
                    format!("task {} depends on unknown task {}", task.id, dependency).into(),
                );
            }
        }
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let by_id = tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect::<HashMap<_, _>>();
    for task in tasks {
        visit_task(task.id.as_str(), &by_id, &mut visiting, &mut visited)?;
    }
    Ok(())
}

pub(crate) fn validate_execution_binding(task: &MissionTaskSpec) -> Result<(), Box<dyn Error>> {
    if let Some(pin) = &task.execution.expert {
        validate_skill_pin_format(pin)?;
    }
    let executor = task.execution.executor.trim();
    require_text("task.execution.executor", executor, MAX_ID_BYTES)?;
    require_id("task.execution.role_id", &task.execution.role_id)?;
    // `himind.fixture` is an execution-test provider, enabled only by the
    // explicit workflow fixture environment switch. It must still pass the
    // normal Workflow provider allowlist at dispatch time.
    let fixture_enabled = executor == "himind.fixture"
        && std::env::var("HIMIND_WORKFLOW_RUNTIME_FIXTURE").as_deref() == Ok("1");
    let supported = fixture_enabled
        || matches!(
            executor,
            "himind.builtin" | "personal.codex" | "personal.github-copilot"
        )
        || crate::runtime::acp::is_provider(executor);
    if !supported {
        return Err(format!("task {} uses unsupported executor: {executor}", task.id).into());
    }
    crate::workflow::validate_runtime_instance(
        executor,
        task.execution.runtime_instance_id.as_deref(),
    )?;
    if !task.execution.model.trim().is_empty() {
        crate::workflow::validate_model_alias(&task.execution.model)
            .map_err(|error| format!("task {} model binding: {error}", task.id))?;
        crate::workflow::model_alias_matches_provider(executor, &task.execution.model)
            .map_err(|error| format!("task {} model/provider binding: {error}", task.id))?;
    }
    Ok(())
}

/// Task paths may be relative selectors or absolute selectors. Absolute
/// selectors remain visible in the proposal and
/// require explicit read/write approval before the task can be dispatched.
pub(crate) fn validate_task_paths(
    tasks: &[MissionTaskSpec],
    _workspace_root: &str,
) -> Result<(), Box<dyn Error>> {
    for task in tasks {
        for (label, paths) in [
            ("read_paths", &task.read_paths),
            ("write_paths", &task.write_paths),
        ] {
            for raw in paths {
                require_text(label, raw, MAX_PATH_CHARS)?;
                let path = Path::new(raw.trim());
                if is_dangerous_path(raw) || has_parent_segment(path) {
                    return Err(format!(
                        "task {} {label} contains a path escape or dangerous path: {raw}",
                        task.id
                    )
                    .into());
                }
                if is_absolute_path(raw) {
                    if !has_normal_component(path) {
                        return Err(format!(
                            "task {} {label} cannot target a filesystem root: {raw}",
                            task.id
                        )
                        .into());
                    }
                } else if path
                    .components()
                    .any(|component| matches!(component, Component::RootDir | Component::Prefix(_)))
                {
                    return Err(format!(
                        "task {} {label} must be workspace-relative or a fully qualified absolute path: {raw}",
                        task.id
                    ).into());
                }
            }
        }
    }
    Ok(())
}

fn visit_task<'a>(
    id: &'a str,
    by_id: &HashMap<&'a str, &'a MissionTaskSpec>,
    visiting: &mut HashSet<&'a str>,
    visited: &mut HashSet<&'a str>,
) -> Result<(), Box<dyn Error>> {
    if visited.contains(id) {
        return Ok(());
    }
    if !visiting.insert(id) {
        return Err(format!("task dependency cycle includes {id}").into());
    }
    if let Some(task) = by_id.get(id) {
        for dependency in &task.depends_on {
            visit_task(dependency.as_str(), by_id, visiting, visited)?;
        }
    }
    visiting.remove(id);
    visited.insert(id);
    Ok(())
}

pub(crate) fn validate_selection_with_scopes(
    proposal: &MissionPlanProposal,
    selected: &std::collections::BTreeSet<String>,
    approved_write_paths: &[String],
    approved_absolute_read_paths: &[String],
    approved_absolute_write_paths: &[String],
) -> Result<(), Box<dyn Error>> {
    let all_ids = proposal
        .tasks
        .iter()
        .map(|task| task.id.as_str())
        .collect::<HashSet<_>>();
    if let Some(unknown) = selected.iter().find(|id| !all_ids.contains(id.as_str())) {
        return Err(format!("selected task is not in plan: {unknown}").into());
    }
    for task in proposal
        .tasks
        .iter()
        .filter(|task| selected.contains(&task.id))
    {
        if let Some(pin) = &task.execution.expert {
            super::validate_expert_pin(pin)?;
        }
    }
    validate_approved_paths("approved_paths", approved_write_paths)?;
    if approved_write_paths
        .iter()
        .any(|path| is_absolute_path(path))
    {
        return Err("approved_paths only accepts workspace-relative write scopes; use approved_absolute_write_paths for absolute paths".into());
    }
    validate_approved_paths("approved_absolute_read_paths", approved_absolute_read_paths)?;
    validate_approved_paths(
        "approved_absolute_write_paths",
        approved_absolute_write_paths,
    )?;
    if approved_absolute_read_paths
        .iter()
        .any(|path| !is_absolute_path(path))
        || approved_absolute_write_paths
            .iter()
            .any(|path| !is_absolute_path(path))
    {
        return Err("absolute path approvals must contain only absolute paths".into());
    }
    validate_absolute_approvals(
        "approved_absolute_read_paths",
        proposal
            .tasks
            .iter()
            .filter(|task| selected.contains(&task.id))
            .flat_map(|task| task.read_paths.iter()),
        approved_absolute_read_paths,
    )?;
    validate_absolute_approvals(
        "approved_absolute_write_paths",
        proposal
            .tasks
            .iter()
            .filter(|task| selected.contains(&task.id))
            .flat_map(|task| task.write_paths.iter()),
        approved_absolute_write_paths,
    )?;
    for task in proposal
        .tasks
        .iter()
        .filter(|task| selected.contains(&task.id))
    {
        for dependency in &task.depends_on {
            if !selected.contains(dependency) {
                return Err(format!(
                    "selected task {} requires unselected dependency {}",
                    task.id, dependency
                )
                .into());
            }
        }
        for path in &task.read_paths {
            if is_absolute_path(path) && !absolute_path_approved(path, approved_absolute_read_paths)
            {
                return Err(format!(
                    "selected task {} reads outside approved paths: {path}",
                    task.id
                )
                .into());
            }
        }
        for path in &task.write_paths {
            let allowed = if is_absolute_path(path) {
                absolute_path_approved(path, approved_absolute_write_paths)
            } else {
                path_allowed(path, approved_write_paths)
            };
            if !allowed {
                return Err(format!(
                    "selected task {} writes outside approved paths: {path}",
                    task.id
                )
                .into());
            }
        }
    }
    Ok(())
}

fn validate_absolute_approvals<'a>(
    name: &str,
    planned_paths: impl Iterator<Item = &'a String>,
    approved_paths: &[String],
) -> Result<(), Box<dyn Error>> {
    let planned = planned_paths
        .filter(|path| is_absolute_path(path))
        .map(|path| path_key(path))
        .collect::<HashSet<_>>();
    for path in approved_paths.iter().filter(|path| is_absolute_path(path)) {
        if !planned.contains(&path_key(path)) {
            return Err(format!(
                "{name} cannot authorize an absolute path absent from selected tasks: {path}"
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn plan_hash(
    mission_id: &str,
    workspace_root: &str,
    mission_acceptance: &[String],
    proposal: &MissionPlanProposal,
) -> Result<String, Box<dyn Error>> {
    let canonical = serde_json::json!({
        "schema_version": "mission_plan_hash.v1",
        "mission_id": mission_id,
        "workspace_root": workspace_root.replace('\\', "/"),
        "mission_acceptance": mission_acceptance,
        "summary": proposal.summary,
        "tasks": proposal.tasks,
        "required_acceptance": proposal.required_acceptance,
        "budget": proposal.budget,
    });
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&canonical)?)
    ))
}

pub(crate) fn plan_hash_for_workspace(
    mission_id: &str,
    workspace: &MissionWorkspace,
    mission_acceptance: &[String],
    proposal: &MissionPlanProposal,
) -> Result<String, Box<dyn Error>> {
    validate_workspace_execution_contract(workspace)?;
    let original = plan_hash(mission_id, &workspace.root, mission_acceptance, proposal)?;
    if workspace.execution_mode == "native_tools" {
        // Keep the legacy hash branches below unchanged. Native execution is a
        // new contract: every mutable workspace boundary is confirmed with it.
        return Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&serde_json::json!({
                "schema_version": "mission_plan_hash.v3",
                "plan_sha256": original,
                "execution_mode": workspace.execution_mode,
                "permission_mode": workspace.permission_mode,
                "adjustment_mode": workspace.adjustment_mode,
                "read_scope": workspace.read_scope,
                "write_scope": workspace.write_scope,
            }))?)
        ));
    }
    if workspace.permission_mode != "full_access" {
        return Ok(original);
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&serde_json::json!({
            "schema_version":"mission_plan_hash.v2", "plan_sha256":original, "permission_mode":"full_access"
        }))?)
    ))
}

pub(crate) fn normalized_paths(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect()
}

pub(crate) fn path_allowed(path: &str, approved: &[String]) -> bool {
    let path = path_key(path);
    approved.iter().any(|root| {
        let root = path_key(root);
        if root == "." && !is_absolute_path(&path) {
            return true;
        }
        path == root || path.starts_with(&format!("{root}/"))
    })
}

pub(crate) fn absolute_path_approved(path: &str, approved: &[String]) -> bool {
    is_absolute_path(path)
        && approved
            .iter()
            .any(|root| is_absolute_path(root) && path_key(path) == path_key(root))
}

pub(crate) fn validate_approved_paths(name: &str, paths: &[String]) -> Result<(), Box<dyn Error>> {
    validate_paths(name, paths)?;
    for raw in paths {
        let path = Path::new(raw.trim());
        if is_dangerous_path(raw) || has_parent_segment(path) {
            return Err(format!("{name} contains a path escape or dangerous path: {raw}").into());
        }
        if is_absolute_path(raw) {
            if !has_normal_component(path) {
                return Err(format!("{name} cannot authorize a filesystem root: {raw}").into());
            }
        } else if path
            .components()
            .any(|component| matches!(component, Component::RootDir | Component::Prefix(_)))
        {
            return Err(format!(
                "{name} must contain workspace-relative paths or workspace absolute paths: {raw}"
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn require_sha256(value: &str) -> Result<(), Box<dyn Error>> {
    if value.len() != 64 || !value.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err("plan_sha256 must be 64 hexadecimal characters".into());
    }
    Ok(())
}

pub(crate) fn require_id(name: &str, value: &str) -> Result<(), Box<dyn Error>> {
    require_text(name, value, MAX_ID_BYTES)?;
    if !value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    {
        return Err(format!("{name} contains unsupported characters: {value}").into());
    }
    Ok(())
}

pub(crate) fn require_text(
    name: &str,
    value: &str,
    max_chars: usize,
) -> Result<(), Box<dyn Error>> {
    if value.trim().is_empty() {
        return Err(format!("{name} is required").into());
    }
    if value.chars().count() > max_chars {
        return Err(format!("{name} exceeds {max_chars} characters").into());
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{name} contains control characters").into());
    }
    Ok(())
}

fn validate_paths(name: &str, paths: &[String]) -> Result<(), Box<dyn Error>> {
    for path in paths {
        require_text(name, path, MAX_PATH_CHARS)?;
        if path.contains('\0') {
            return Err(format!("{name} contains an invalid path").into());
        }
    }
    Ok(())
}

fn validate_workspace_root(root: &str) -> Result<(), Box<dyn Error>> {
    let path = Path::new(root.trim());
    if is_dangerous_path(root) || has_parent_segment(path) || !is_absolute_path(root) {
        return Err("workspace.root must be a safe absolute local path".into());
    }
    Ok(())
}

fn has_parent_segment(path: &Path) -> bool {
    path.to_string_lossy()
        .split(|character| character == '/' || character == '\\')
        .any(|component| component == "..")
}

pub(crate) fn is_absolute_path(raw: &str) -> bool {
    let normalized = normalize_path(raw);
    if cfg!(windows) {
        normalized.len() >= 3
            && normalized.as_bytes()[0].is_ascii_alphabetic()
            && normalized.as_bytes()[1] == b':'
            && normalized.as_bytes()[2] == b'/'
    } else {
        normalized.starts_with('/')
    }
}

fn is_dangerous_path(raw: &str) -> bool {
    let normalized = normalize_path(raw);
    normalized.starts_with("//")
        || normalized.starts_with("/dev/")
        || normalized == "/dev"
        || normalized.starts_with("/proc/")
        || normalized == "/proc"
        || normalized.starts_with("/sys/")
        || normalized == "/sys"
}

fn has_normal_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::Normal(_)))
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.trim().replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    normalized
}

fn path_key(path: &str) -> String {
    let normalized = normalize_path(path);
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn validate_criteria(name: &str, values: &[String]) -> Result<(), Box<dyn Error>> {
    for value in values {
        require_text(name, value, MAX_SUMMARY_CHARS)?;
    }
    Ok(())
}

#[cfg(test)]
mod workspace_execution_mode_tests {
    use super::*;

    fn proposal() -> MissionPlanProposal {
        MissionPlanProposal {
            scheduling: None,
            summary: "Implement the requested workspace feature".into(),
            tasks: vec![MissionTaskSpec {
                id: "implementation".into(),
                title: "Implement and test".into(),
                objective: "Use native tools within the selected workspace".into(),
                depends_on: vec![],
                read_paths: vec![".".into()],
                write_paths: vec!["src".into()],
                acceptance_criteria: vec!["The feature passes its functional tests".into()],
                required_checks: vec!["git diff --check".into()],
                execution: ExecutionBinding {
                    runtime_instance_id: None,
                    expert: None,
                    executor: "personal.codex".into(),
                    model: String::new(),
                    role_id: "implementation".into(),
                    service_id: String::new(),
                },
                repair_of: String::new(),
            }],
            required_acceptance: vec!["Review actual changes and test evidence".into()],
            budget: MissionBudget {
                max_rounds: 3,
                max_minutes: 20,
                max_repair_attempts: 1,
                max_total_tokens: None,
                max_cost: None,
                currency: None,
            },
        }
    }

    fn workspace() -> MissionWorkspace {
        MissionWorkspace {
            root: if cfg!(windows) {
                "C:/projects/native-contract".into()
            } else {
                "/projects/native-contract".into()
            },
            execution_mode: "native_tools".into(),
            permission_mode: "workspace_write".into(),
            adjustment_mode: MissionAdjustmentMode::Automatic,
            read_scope: vec![".".into()],
            write_scope: vec!["src".into()],
        }
    }

    fn create_input(workspace: MissionWorkspace) -> MissionCreateInput {
        MissionCreateInput {
            title: "Native execution contract".into(),
            objective: "Preserve the selected execution mode and boundaries".into(),
            workspace,
            acceptance_criteria: vec!["Retain native tool execution".into()],
        }
    }

    fn hash(workspace: &MissionWorkspace) -> String {
        plan_hash_for_workspace("mission-native-contract", workspace, &[], &proposal()).unwrap()
    }

    #[test]
    fn mission_workspace_missing_execution_mode_preserves_legacy_json_and_v1_hash() {
        for historical in [
            r#"{"root":"C:/projects/legacy","read_scope":["src"],"write_scope":["src"]}"#,
            r#"{"root":"C:/projects/legacy","permission_mode":"workspace_write","read_scope":["src"],"write_scope":["src"]}"#,
        ] {
            let workspace: MissionWorkspace = serde_json::from_str(historical).unwrap();
            assert!(workspace.execution_mode.is_empty());
            assert_eq!(serde_json::to_string(&workspace).unwrap(), historical);
            assert_eq!(
                hash(&workspace),
                plan_hash("mission-native-contract", &workspace.root, &[], &proposal()).unwrap()
            );
        }
    }

    #[test]
    fn mission_workspace_missing_execution_mode_preserves_legacy_full_access_v2_hash() {
        let historical = r#"{"root":"C:/projects/legacy","permission_mode":"full_access","read_scope":["src"],"write_scope":["src"]}"#;
        let workspace: MissionWorkspace = serde_json::from_str(historical).unwrap();
        assert!(workspace.execution_mode.is_empty());
        assert_eq!(serde_json::to_string(&workspace).unwrap(), historical);
        let original =
            plan_hash("mission-native-contract", &workspace.root, &[], &proposal()).unwrap();
        let legacy_full_access = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&serde_json::json!({
                    "schema_version": "mission_plan_hash.v2",
                    "plan_sha256": original,
                    "permission_mode": "full_access",
                }))
                .unwrap()
            )
        );
        assert_eq!(hash(&workspace), legacy_full_access);
    }

    #[test]
    fn mission_workspace_explicit_empty_execution_mode_is_not_persisted_as_native() {
        let mut workspace = workspace();
        workspace.execution_mode.clear();
        let value = serde_json::to_value(&workspace).unwrap();
        assert!(value.get("execution_mode").is_none());
        let round_trip: MissionWorkspace = serde_json::from_value(value).unwrap();
        assert!(round_trip.execution_mode.is_empty());
        assert_eq!(hash(&round_trip), hash(&workspace));
    }

    #[test]
    fn native_workspace_plan_hash_binds_mode_permission_scopes_and_adjustment() {
        let workspace = workspace();
        let native_hash = hash(&workspace);
        for changed_field in ["mode", "permission", "read", "write", "adjustment", "root"] {
            let mut changed = workspace.clone();
            match changed_field {
                "mode" => changed.execution_mode.clear(),
                "permission" => changed.permission_mode = "full_access".into(),
                "read" => changed.read_scope = vec!["src".into()],
                "write" => changed.write_scope = vec![".".into()],
                "adjustment" => {
                    changed.adjustment_mode = MissionAdjustmentMode::ConfirmChanges;
                }
                "root" => changed.root.push_str("-other"),
                _ => unreachable!(),
            }
            assert_ne!(hash(&changed), native_hash, "{changed_field}");
        }
        let persisted = serde_json::to_value(&workspace).unwrap();
        assert_eq!(persisted["execution_mode"], "native_tools");
        let round_trip: MissionWorkspace = serde_json::from_value(persisted).unwrap();
        assert_eq!(hash(&round_trip), native_hash);
        let mut native_full_access = workspace.clone();
        native_full_access.permission_mode = "full_access".into();
        let mut legacy_full_access = native_full_access.clone();
        legacy_full_access.execution_mode.clear();
        assert_ne!(hash(&native_full_access), hash(&legacy_full_access));
    }

    #[test]
    fn unknown_execution_mode_is_rejected_on_read_create_and_hash() {
        for invalid_mode in ["legacy_scoped", "native_tools ", "NATIVE_TOOLS", "other"] {
            let mut workspace = workspace();
            workspace.execution_mode = invalid_mode.into();
            assert!(
                serde_json::from_value::<MissionWorkspace>(
                    serde_json::to_value(&workspace).unwrap()
                )
                .is_err(),
                "{invalid_mode}"
            );
            assert!(
                validate_create(&create_input(workspace.clone())).is_err(),
                "{invalid_mode}"
            );
            assert!(
                plan_hash_for_workspace("mission-native-contract", &workspace, &[], &proposal())
                    .is_err(),
                "{invalid_mode}"
            );
        }
    }

    #[test]
    fn native_execution_requires_an_explicit_supported_permission() {
        // The fixture has a non-empty write scope, so it cannot claim read-only.
        for permission in ["", "read_only", "full-access"] {
            let mut workspace = workspace();
            workspace.permission_mode = permission.into();
            assert!(
                validate_create(&create_input(workspace.clone())).is_err(),
                "{permission}"
            );
            assert!(
                plan_hash_for_workspace("mission-native-contract", &workspace, &[], &proposal())
                    .is_err(),
                "{permission}"
            );
        }
    }

    #[test]
    fn native_workspace_and_module_scopes_keep_existing_safe_path_rules() {
        for permission in ["workspace_write", "full_access"] {
            for scope in [vec![".".into()], vec!["src".into(), "frontend/src".into()]] {
                let mut workspace = workspace();
                workspace.permission_mode = permission.into();
                workspace.read_scope = scope.clone();
                workspace.write_scope = scope;
                validate_create(&create_input(workspace.clone())).unwrap();
                validate_approved_paths("write_scope", &workspace.write_scope).unwrap();
                assert!(path_allowed("src/new-file.rs", &workspace.write_scope));
                assert!(!hash(&workspace).is_empty());
            }
        }
        for unsafe_path in [
            "../outside",
            "src/../../outside",
            "//server/share",
            "/dev/null",
        ] {
            assert!(validate_approved_paths("write_scope", &[unsafe_path.into()]).is_err());
        }
        assert!(!path_allowed("other/new-file.rs", &["src".into()]));
    }
}
