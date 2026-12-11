use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

mod channel_versions;
pub(crate) use channel_versions::{
    channel_projection_is_local, require_dashboard_v1_projection, ChannelOriginReference,
    CHANNEL_INTERACTION_SCHEMA_VERSION, CHANNEL_LOCAL_RUN_SCHEMA_VERSION,
    CHANNEL_RUN_PROJECTION_SCHEMA_VERSION,
};
#[cfg(test)]
pub(crate) use channel_versions::{channel_test_projection, CHANNEL_ORIGIN_SCHEMA_VERSION};

pub(crate) const INTERACTION_ENVELOPE_SCHEMA_VERSION: &str = "interaction_envelope.v1";
pub(crate) const LOCAL_RUN_SCHEMA_VERSION: &str = "local_run.v1";
pub(crate) const RUNTIME_EVENT_SCHEMA_VERSION: &str = "runtime_event.v1";
pub(crate) const RUN_PROJECTION_SCHEMA_VERSION: &str = "run_projection.v1";
const MAX_AI_CLIENT_ID_BYTES: usize = 160;

/// Host-only, content-free diagnostics for a spent private delivery permit.
/// No deserializer or owned text: business input cannot supply an error body.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PrivateMissionSendError {
    pub(crate) code: &'static str,
    pub(crate) send_class: &'static str,
    pub(crate) cancel_code: Option<&'static str>,
}

impl std::fmt::Display for PrivateMissionSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CODEX_MISSION_PROPOSAL_SEND: {} ({})",
            self.code, self.send_class
        )
    }
}
impl std::error::Error for PrivateMissionSendError {}

impl PrivateMissionSendError {
    pub(crate) fn append_to(&self, payload: &mut Value) {
        // This is only diagnostic metadata, never a delivery or retry verdict.
        if !self.code.starts_with("CODEX_")
            || self.code.len() > 128
            || !self
                .code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'_')
            || !matches!(self.send_class, "hold" | "not_sent")
        {
            return;
        }
        payload["diagnostic_code"] = Value::from(self.code);
        payload["diagnostic_send_class"] = Value::from(self.send_class);
        if let Some(code) = self.cancel_code.filter(|code| {
            matches!(
                *code,
                "canceled_reader_error"
                    | "mission_stop"
                    | "authority_recheck_error"
                    | "authority_sqlite_busy"
                    | "authority_sqlite_locked"
            )
        }) {
            payload["diagnostic_cancel_code"] = Value::from(code);
        }
    }
}

/// Normalize protocol handshake metadata into a stable, non-secret audit ID.
pub(crate) fn external_ai_client_id(protocol: &str, name: &str, version: &str) -> String {
    let protocol = normalize_attribution_component(protocol, 24);
    let name = normalize_attribution_component(name, 96);
    if protocol.is_empty() || name.is_empty() {
        return String::new();
    }
    let version = normalize_attribution_component(version, 32);
    let value = if version.is_empty() {
        format!("{protocol}:{name}")
    } else {
        format!("{protocol}:{name}@{version}")
    };
    value.chars().take(MAX_AI_CLIENT_ID_BYTES).collect()
}

fn normalize_attribution_component(value: &str, max_bytes: usize) -> String {
    let mut normalized = String::new();
    let mut previous_separator = false;
    for character in value.trim().chars() {
        let character = character.to_ascii_lowercase();
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            normalized.push(character);
            previous_separator = false;
        } else if !normalized.is_empty() && !previous_separator {
            normalized.push('-');
            previous_separator = true;
        }
        if normalized.len() >= max_bytes {
            break;
        }
    }
    normalized.trim_matches('-').to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InteractionSource {
    Dashboard,
    Dingtalk,
    Mcp,
    Acp,
    Cli,
    Cron,
    Tauri,
    Local,
    Workflow,
    /// Generic IM origin, valid only in the explicit v2 contracts.
    /// Persisted attribution does not grant generic Workflow execution authority.
    Channel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InteractionTransport {
    Http,
    Websocket,
    Stdio,
    Local,
    Queue,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct InteractionPrincipal {
    pub local_principal_id: String,
    #[serde(default)]
    pub delegated_user_id: String,
    #[serde(default)]
    pub ai_client_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct InteractionEnvelope {
    pub schema_version: String,
    pub interaction_id: String,
    pub correlation_id: String,
    pub idempotency_key: String,
    pub source: InteractionSource,
    pub transport: InteractionTransport,
    pub principal: InteractionPrincipal,
    pub agent_id: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub workspace_ref: String,
    #[serde(default = "default_object")]
    pub business_context: Value,
    #[serde(default = "default_object")]
    pub reply_target: Value,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default = "default_object")]
    pub policy_context: Value,
    #[serde(default)]
    pub runtime_hint: String,
    pub created_at: String,
}

impl InteractionEnvelope {
    pub(crate) fn decode_persisted(payload: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let interaction: Self = serde_json::from_str(payload)?;
        interaction.validate().map_err(std::io::Error::other)?;
        Ok(interaction)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        channel_versions::validate_interaction(self)?;
        require_text("interaction_id", &self.interaction_id)?;
        require_text("correlation_id", &self.correlation_id)?;
        require_text("idempotency_key", &self.idempotency_key)?;
        require_text(
            "principal.local_principal_id",
            &self.principal.local_principal_id,
        )?;
        validate_optional_attribution(
            "principal.delegated_user_id",
            &self.principal.delegated_user_id,
            240,
        )?;
        validate_optional_attribution(
            "principal.ai_client_id",
            &self.principal.ai_client_id,
            MAX_AI_CLIENT_ID_BYTES,
        )?;
        validate_optional_attribution("device_id", &self.device_id, 240)?;
        require_text("agent_id", &self.agent_id)?;
        require_text("created_at", &self.created_at)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LocalRunStatus {
    Queued,
    Running,
    Waiting,
    Succeeded,
    Failed,
    Canceled,
}

impl LocalRunStatus {
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Canceled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LocalStepStatus {
    Pending,
    Running,
    Waiting,
    Succeeded,
    Failed,
    Canceled,
    Skipped,
}

/// 运行为什么停下来。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunPauseKind {
    /// 没停，或旧台账未记录。
    #[default]
    None,
    /// 用户主动暂停。
    User,
    /// 等待人工审批。
    Approval,
    /// 等待用户对循环给出反馈。
    Feedback,
    /// 等待外部系统状态。
    External,
}

impl RunPauseKind {
    /// 只有用户主动暂停才允许通过 resume 直接继续；
    /// 其余三种要各自的入口（批准、提交反馈、外部信号）。
    pub(crate) fn is_user_pause(self) -> bool {
        matches!(self, Self::User)
    }
}

/// 子运行为什么挂在父运行下面。
///
/// 二者都写 `parent_run_id`，但统计口径不同：重做算返工，委派算分工。
/// 靠「有没有父运行」推断语义会把多角色团队误报成返工率飙升。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LocalRunParentKind {
    /// 旧台账或顶层运行：未标注。
    #[default]
    Unspecified,
    /// 同一动作的下一轮（修复循环）。
    Retry,
    /// 交给另一份职责的子运行（角色分工）。
    Delegate,
}

impl LocalRunParentKind {
    /// 空父运行 ID 说明这是顶层运行，语义字段不参与判断。
    pub(crate) fn is_delegation(self) -> bool {
        matches!(self, Self::Delegate)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LocalApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRunStep {
    pub step_id: String,
    pub title: String,
    pub status: LocalStepStatus,
    #[serde(default)]
    pub capability_id: String,
    #[serde(default)]
    pub runtime_provider: String,
    /// 这一步实际使用的模型别名；空串表示没有调用模型或运行方未上报。
    ///
    /// 由 runner 从步骤输出里回填。之前只有 builtin 会在输出里带 model，
    /// 导致运行详情对 Codex / Copilot / ACP 步骤一律显示「无模型信息」。
    #[serde(default)]
    pub model: String,
    /// 执行这一步的角色。留空表示工作流没有声明角色；旧台账读出来就是空串。
    #[serde(default)]
    pub role_id: String,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub finished_at: String,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRunApproval {
    pub approval_id: String,
    pub capability_id: String,
    pub risk_level: String,
    pub status: LocalApprovalStatus,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRunArtifact {
    pub artifact_id: String,
    pub artifact_type: String,
    pub name: String,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRunUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub estimated_cost: f64,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub billing_owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRunExecutionPlan {
    pub workflow_id: String,
    pub execution_policy: String,
    pub entrypoint: String,
    pub exitpoint: String,
    pub entry_step_id: String,
    pub exit_step_id: String,
    #[serde(default)]
    pub active_step_ids: Vec<String>,
    #[serde(default)]
    pub seed_artifacts: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<String>,
    pub plan_digest: String,
}

impl LocalRunExecutionPlan {
    pub(crate) fn completion_mode(&self) -> String {
        if self.entrypoint == "full" && self.exitpoint == "full" {
            "full".to_string()
        } else {
            "partial".to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRun {
    pub schema_version: String,
    pub run_id: String,
    pub interaction_id: String,
    #[serde(default)]
    pub parent_run_id: String,
    /// 父子关系的语义，只在与 `parent_run_id` 同时存在时有意义。
    ///
    /// - `retry`：同一动作重跑一轮（例如修复循环的下一轮），统计上算返工；
    /// - `delegate`：另一份职责的委派（例如把审查交给 review 角色），统计上算分工。
    ///
    /// 缺省即 `unspecified`：旧台账没有这个字段，有父运行时按 `retry` 处理，
    /// 保持既有统计口径不变。
    #[serde(default)]
    pub parent_kind: LocalRunParentKind,
    pub source: InteractionSource,
    pub transport: InteractionTransport,
    pub status: LocalRunStatus,
    #[serde(default)]
    pub runtime_provider: String,
    #[serde(default)]
    pub workspace_ref: String,
    #[serde(default)]
    pub current_step_id: String,
    /// 停下来的原因。只在 `status == Waiting` 时有意义。
    ///
    /// 为什么不新增状态枚举值：旧台账里的状态是 `waiting`，新增变体会让反序列化失败、
    /// 已有记录全读不出来。`Waiting` 本来就表示「停住等人」，只是以前没说等谁。
    #[serde(default)]
    pub pause_kind: RunPauseKind,
    #[serde(default = "default_full_completion_mode")]
    pub completion_mode: String,
    #[serde(default)]
    pub execution_plan: Option<LocalRunExecutionPlan>,
    #[serde(default)]
    pub steps: Vec<LocalRunStep>,
    #[serde(default)]
    pub approvals: Vec<LocalRunApproval>,
    #[serde(default)]
    pub artifacts: Vec<LocalRunArtifact>,
    #[serde(default)]
    pub usage: Option<LocalRunUsage>,
    #[serde(default)]
    pub error: String,
    pub created_at: String,
    pub updated_at: String,
}

impl LocalRun {
    pub(crate) fn decode_persisted(payload: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let run: Self = serde_json::from_str(payload)?;
        run.validate().map_err(std::io::Error::other)?;
        Ok(run)
    }

    pub(crate) const DELIVERY_UNCERTAIN: &'static str = "MISSION_EXECUTOR_DELIVERY_UNCERTAIN";

    pub(crate) fn has_unstarted_workflow_launch(&self) -> bool {
        self.source == InteractionSource::Workflow
            && self.status == LocalRunStatus::Queued
            && self.current_step_id.is_empty()
            && self.steps.iter().all(|step| step.attempt == 0)
    }

    pub(crate) fn is_mission_workflow(&self) -> bool {
        self.execution_plan
            .as_ref()
            .is_some_and(|plan| plan.workflow_id.starts_with("com.himind.mission."))
    }

    pub(crate) fn awaits_delivery_reconciliation(&self) -> bool {
        self.status == LocalRunStatus::Waiting
            && self.pause_kind == RunPauseKind::External
            && self.error.starts_with(Self::DELIVERY_UNCERTAIN)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        channel_versions::validate_run_version(&self.schema_version, &self.source)?;
        require_text("run_id", &self.run_id)?;
        require_text("interaction_id", &self.interaction_id)?;
        require_text("created_at", &self.created_at)?;
        require_text("updated_at", &self.updated_at)?;
        if !matches!(self.completion_mode.as_str(), "full" | "partial") {
            return Err(format!(
                "local run completion_mode is invalid: {}",
                self.completion_mode
            ));
        }
        if let Some(plan) = self.execution_plan.as_ref() {
            for (name, value) in [
                ("execution_plan.workflow_id", plan.workflow_id.as_str()),
                (
                    "execution_plan.execution_policy",
                    plan.execution_policy.as_str(),
                ),
                ("execution_plan.entrypoint", plan.entrypoint.as_str()),
                ("execution_plan.exitpoint", plan.exitpoint.as_str()),
                ("execution_plan.entry_step_id", plan.entry_step_id.as_str()),
                ("execution_plan.exit_step_id", plan.exit_step_id.as_str()),
                ("execution_plan.plan_digest", plan.plan_digest.as_str()),
            ] {
                require_text(name, value)?;
            }
            let mut active = HashSet::new();
            for step_id in &plan.active_step_ids {
                require_text("execution_plan.active_step_id", step_id)?;
                if !active.insert(step_id.as_str()) {
                    return Err(format!(
                        "duplicate execution plan active step id: {step_id}"
                    ));
                }
            }
            if !active.contains(plan.entry_step_id.as_str())
                || !active.contains(plan.exit_step_id.as_str())
            {
                return Err("execution plan entry and exit steps must be active steps".to_string());
            }
        }

        let mut step_ids = HashSet::new();
        for step in &self.steps {
            require_text("step.step_id", &step.step_id)?;
            require_text("step.title", &step.title)?;
            if !step_ids.insert(step.step_id.as_str()) {
                return Err(format!("duplicate local run step id: {}", step.step_id));
            }
        }
        if !self.current_step_id.is_empty() && !step_ids.contains(self.current_step_id.as_str()) {
            return Err(format!(
                "current_step_id does not reference a run step: {}",
                self.current_step_id
            ));
        }

        let mut approval_ids = HashSet::new();
        for approval in &self.approvals {
            require_text("approval.approval_id", &approval.approval_id)?;
            require_text("approval.capability_id", &approval.capability_id)?;
            require_text("approval.risk_level", &approval.risk_level)?;
            if !approval_ids.insert(approval.approval_id.as_str()) {
                return Err(format!(
                    "duplicate local run approval id: {}",
                    approval.approval_id
                ));
            }
        }

        let mut artifact_ids = HashSet::new();
        for artifact in &self.artifacts {
            require_text("artifact.artifact_id", &artifact.artifact_id)?;
            require_text("artifact.artifact_type", &artifact.artifact_type)?;
            require_text("artifact.name", &artifact.name)?;
            if !artifact_ids.insert(artifact.artifact_id.as_str()) {
                return Err(format!(
                    "duplicate local run artifact id: {}",
                    artifact.artifact_id
                ));
            }
        }
        Ok(())
    }
}

fn default_full_completion_mode() -> String {
    "full".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeEventType {
    TurnStarted,
    TurnCompleted,
    MessageDelta,
    Message,
    Plan,
    Progress,
    ToolStarted,
    ToolCompleted,
    ApprovalRequested,
    ApprovalResolved,
    QuestionRequested,
    QuestionResolved,
    ArtifactCreated,
    UsageRecorded,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeEvent {
    pub schema_version: String,
    pub event_id: String,
    pub run_id: String,
    #[serde(default)]
    pub step_id: String,
    #[serde(default)]
    pub capability_id: String,
    pub sequence: u64,
    pub occurred_at: String,
    pub provider: String,
    pub event_type: RuntimeEventType,
    #[serde(default = "default_object")]
    pub payload: Value,
}

impl RuntimeEvent {
    pub(crate) fn validate(&self) -> Result<(), String> {
        require_schema_version(
            "runtime event",
            &self.schema_version,
            RUNTIME_EVENT_SCHEMA_VERSION,
        )?;
        require_text("event_id", &self.event_id)?;
        require_text("run_id", &self.run_id)?;
        require_text("occurred_at", &self.occurred_at)?;
        require_text("provider", &self.provider)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunProjection {
    pub schema_version: String,
    pub projection_id: String,
    pub idempotency_key: String,
    pub sent_at: String,
    pub interaction: InteractionEnvelope,
    pub run: LocalRun,
}

impl RunProjection {
    pub(crate) fn validate(&self) -> Result<(), String> {
        channel_versions::validate_projection_version(self)?;
        require_text("projection_id", &self.projection_id)?;
        require_text("idempotency_key", &self.idempotency_key)?;
        require_text("sent_at", &self.sent_at)?;
        self.interaction.validate()?;
        self.run.validate()?;
        if self.run.interaction_id != self.interaction.interaction_id {
            return Err("run projection interaction identity does not match".to_string());
        }
        Ok(())
    }
}

fn require_schema_version(name: &str, actual: &str, expected: &str) -> Result<(), String> {
    if actual != expected {
        return Err(format!(
            "{name} schema_version must be {expected}, received {actual}"
        ));
    }
    Ok(())
}

fn default_object() -> Value {
    Value::Object(serde_json::Map::new())
}

fn require_text(name: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{name} is required"));
    }
    Ok(())
}

fn validate_optional_attribution(name: &str, value: &str, max_bytes: usize) -> Result<(), String> {
    if value.len() > max_bytes {
        return Err(format!("{name} must not exceed {max_bytes} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{name} must not contain control characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn interaction() -> InteractionEnvelope {
        serde_json::from_value(json!({
            "schema_version": INTERACTION_ENVELOPE_SCHEMA_VERSION,
            "interaction_id": "int-1",
            "correlation_id": "corr-1",
            "idempotency_key": "idem-1",
            "source": "mcp",
            "transport": "stdio",
            "principal": {
                "local_principal_id": "ai-client:codex",
                "delegated_user_id": "",
                "ai_client_id": "codex"
            },
            "agent_id": "agent-1",
            "created_at": "2026-09-16T00:00:00Z"
        }))
        .unwrap()
    }

    fn run() -> LocalRun {
        serde_json::from_value(json!({
            "schema_version": LOCAL_RUN_SCHEMA_VERSION,
            "run_id": "run-1",
            "interaction_id": "int-1",
            "source": "mcp",
            "transport": "stdio",
            "status": "running",
            "runtime_provider": "himind.builtin",
            "current_step_id": "step-1",
            "steps": [{
                "step_id": "step-1",
                "title": "Inspect workspace",
                "status": "running",
                "capability_id": "workspace.inspect"
            }],
            "created_at": "2026-09-16T00:00:00Z",
            "updated_at": "2026-09-16T00:00:01Z"
        }))
        .unwrap()
    }

    #[test]
    fn interaction_envelope_roundtrip_is_valid() {
        interaction().validate().unwrap();
    }

    #[test]
    fn local_run_roundtrip_is_valid() {
        run().validate().unwrap();
    }

    #[test]
    fn channel_source_roundtrips_against_published_schemas_without_unknown_fallback() {
        let projection = channel_test_projection();
        projection.validate().unwrap();
        let envelope = projection.interaction;
        let local_run = projection.run;
        for (value, source, legacy, legacy_version) in [
            (
                serde_json::to_value(&envelope).unwrap(),
                include_str!("../contracts/agent-core/v2/interaction-envelope.schema.json"),
                include_str!("../contracts/agent-core/v1/interaction-envelope.schema.json"),
                INTERACTION_ENVELOPE_SCHEMA_VERSION,
            ),
            (
                serde_json::to_value(&local_run).unwrap(),
                include_str!("../contracts/agent-core/v2/local-run.schema.json"),
                include_str!("../contracts/agent-core/v1/local-run.schema.json"),
                LOCAL_RUN_SCHEMA_VERSION,
            ),
        ] {
            assert_eq!(value["source"], "channel");
            let schema: Value = serde_json::from_str(source).unwrap();
            jsonschema::validator_for(&schema)
                .unwrap()
                .validate(&value)
                .unwrap();
            let legacy: Value = serde_json::from_str(legacy).unwrap();
            let legacy = jsonschema::validator_for(&legacy).unwrap();
            assert!(legacy.validate(&value).is_err());
            let mut downgraded = value;
            downgraded["schema_version"] = Value::from(legacy_version);
            assert!(legacy.validate(&downgraded).is_err());
        }
        assert_eq!(
            serde_json::from_value::<InteractionEnvelope>(serde_json::to_value(envelope).unwrap())
                .unwrap()
                .source,
            InteractionSource::Channel,
        );
        assert_eq!(
            serde_json::from_value::<LocalRun>(serde_json::to_value(&local_run).unwrap())
                .unwrap()
                .source,
            InteractionSource::Channel,
        );
        let mut unknown = serde_json::to_value(local_run).unwrap();
        unknown["source"] = json!("future_unrecognized_origin");
        assert!(serde_json::from_value::<LocalRun>(unknown).is_err());
        assert!(
            serde_json::from_str::<InteractionSource>("\"future_unrecognized_origin\"").is_err()
        );
    }

    #[test]
    fn local_run_rejects_duplicate_step_ids() {
        let mut value = run();
        let mut duplicate = value.steps[0].clone();
        duplicate.title = "Second".to_string();
        value.steps.push(duplicate);
        assert!(value.validate().unwrap_err().contains("duplicate"));
    }

    #[test]
    fn local_run_rejects_current_step_outside_steps() {
        let mut value = run();
        value.current_step_id = "missing".to_string();
        assert!(value.validate().unwrap_err().contains("does not reference"));
    }

    #[test]
    fn runtime_event_roundtrip_is_valid() {
        let event: RuntimeEvent = serde_json::from_value(json!({
            "schema_version": RUNTIME_EVENT_SCHEMA_VERSION,
            "event_id": "event-1",
            "run_id": "run-1",
            "step_id": "step-1",
            "capability_id": "workspace.inspect",
            "sequence": 1,
            "occurred_at": "2026-09-16T00:00:01Z",
            "provider": "himind.builtin",
            "event_type": "tool_completed",
            "payload": {"ok": true}
        }))
        .unwrap();
        event.validate().unwrap();
    }

    #[test]
    fn agent_core_schema_files_are_valid_json() {
        for source in [
            include_str!("../contracts/agent-core/v1/interaction-envelope.schema.json"),
            include_str!("../contracts/agent-core/v1/local-run.schema.json"),
            include_str!("../contracts/agent-core/v1/runtime-event.schema.json"),
            include_str!("../contracts/agent-core/v1/run-projection.schema.json"),
            include_str!("../contracts/agent-core/v1/connector-manifest.schema.json"),
            include_str!("../contracts/agent-core/v1/connector-policy-bundle.schema.json"),
            include_str!("../contracts/agent-core/v1/extension-candidate.schema.json"),
            include_str!("../contracts/agent-core/v1/extension-lock.schema.json"),
            include_str!("../contracts/agent-core/v1/workflow-package.schema.json"),
            include_str!("../contracts/agent-core/v1/extension-release-manifest.schema.json"),
            include_str!("../contracts/agent-core/v1/client-capability-matrix.schema.json"),
        ] {
            let value: Value = serde_json::from_str(source).unwrap();
            assert!(value.get("$id").and_then(Value::as_str).is_some());
        }
    }

    #[test]
    fn shared_run_projection_fixture_is_valid() {
        let projection: RunProjection = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/examples/run-projection.example.json"
        ))
        .unwrap();
        projection.validate().unwrap();
    }

    #[test]
    fn serialized_runtime_runs_match_published_schema() {
        let schema: Value = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/local-run.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        // Serialize the actual runtime DTO, including defaulted fields and
        // null usage, rather than an older hand-written JSON fixture.
        let legacy = run();
        let mut assigned = run();
        assigned.parent_run_id = "parent-run".into();
        assigned.parent_kind = LocalRunParentKind::Delegate;
        assigned.status = LocalRunStatus::Waiting;
        assigned.pause_kind = RunPauseKind::Feedback;
        assigned.steps[0].runtime_provider = "personal.codex".into();
        assigned.steps[0].model = "cli:codex:gpt-6.1-sol".into();
        assigned.steps[0].role_id = "remediation.frontend".into();
        assigned.usage = Some(LocalRunUsage {
            input_tokens: 13,
            output_tokens: 5,
            estimated_cost: 0.0,
            currency: String::new(),
            billing_owner: "personal".into(),
        });
        for (index, runtime_run) in [legacy, assigned].into_iter().enumerate() {
            runtime_run.validate().unwrap();
            let value = serde_json::to_value(runtime_run).unwrap();
            if index == 0 {
                assert_eq!(value["parent_kind"], "unspecified");
                assert_eq!(value["pause_kind"], "none");
                assert_eq!(value["steps"][0]["model"], "");
                assert_eq!(value["steps"][0]["role_id"], "");
                assert_eq!(value.get("usage"), Some(&Value::Null));
            } else {
                assert_eq!(value["parent_kind"], "delegate");
                assert_eq!(value["pause_kind"], "feedback");
                assert_eq!(value["steps"][0]["model"], "cli:codex:gpt-6.1-sol");
                assert_eq!(value["steps"][0]["role_id"], "remediation.frontend");
            }
            let errors = validator
                .iter_errors(&value)
                .map(|error| error.to_string())
                .collect::<Vec<_>>();
            assert!(
                errors.is_empty(),
                "serialized runtime/schema drift: {errors:?}"
            );
            let mut unknown = value.clone();
            unknown["undeclared_runtime_field"] = json!(true);
            assert!(!validator.is_valid(&unknown));
            let mut invalid_model = value;
            invalid_model["steps"][0]["model"] = json!(42);
            assert!(!validator.is_valid(&invalid_model));
        }
    }

    #[test]
    fn workflow_package_schema_accepts_v1_compatibility_fixtures() {
        let schema: Value = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/workflow-package.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        for source in [
            include_str!("../contracts/agent-core/v1/examples/workflow-package.legacy-v1.json"),
            include_str!("../contracts/agent-core/v1/examples/workflow-package.roles-v1.json"),
            include_str!("../tests/fixtures/workflows/wechat-experience-upload/workflow.json"),
            include_str!("../tests/fixtures/workflows/engine-build/workflow.json"),
            include_str!("../tests/fixtures/workflows/software-delivery/workflow.json"),
            include_str!("../tests/fixtures/workflows/ui-craft-team/workflow.json"),
        ] {
            let fixture: Value = serde_json::from_str(source).unwrap();
            assert!(
                validator.is_valid(&fixture),
                "workflow package fixture failed schema validation: {fixture:#?}"
            );
        }
    }

    #[test]
    fn workflow_package_schema_rejects_future_versions_and_unknown_fields() {
        let schema: Value = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/workflow-package.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let mut future: Value = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/examples/workflow-package.legacy-v1.json"
        ))
        .unwrap();
        future["schema_version"] = Value::String("workflow_package.v2".to_string());
        assert!(!validator.is_valid(&future));

        let mut unknown: Value = serde_json::from_str(include_str!(
            "../contracts/agent-core/v1/examples/workflow-package.legacy-v1.json"
        ))
        .unwrap();
        unknown["future_extension"] = Value::Bool(true);
        assert!(!validator.is_valid(&unknown));
    }

    #[test]
    fn external_ai_client_ids_are_stable_and_audit_safe() {
        assert_eq!(
            external_ai_client_id("acp", "Claude Code", "1.2.3"),
            "acp:claude-code@1.2.3"
        );
        assert_eq!(
            external_ai_client_id("mcp", " Visual Studio Code ", ""),
            "mcp:visual-studio-code"
        );
        assert!(external_ai_client_id("acp", " ", "1.0.0").is_empty());
        assert!(external_ai_client_id("acp", &"x".repeat(500), "").len() <= MAX_AI_CLIENT_ID_BYTES);
    }
}
