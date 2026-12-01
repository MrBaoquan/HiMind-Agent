//! Immutable authorization contract for scheduled candidate delivery.
//! This is business authorization; it does not claim an OS read sandbox.

use super::{
    MissionBudget, MissionPlanProposal, MissionRoleAssignment, MissionView, MissionWorkflowPin,
};
use crate::approval::types::ApprovalSubject;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Component, Path};

pub(crate) const SUBJECT_KIND: &str = "schedule.mission.authorization";
pub(crate) const DIFF_CHECK: &str = "git diff --check";
pub(crate) const LEGACY_POLICY: &str = "scheduled_candidate_policy.v1";
pub(crate) const NATIVE_POLICY: &str = "scheduled_candidate_policy.v2";

/// The approved native profile describes the actual adapter mapping. It does not
/// promise network isolation, interactive native approvals, or plugin support.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeExecutionPolicy {
    pub execution_mode: String,
    pub permission_mode: String,
    pub runtime_profile: String,
    pub approval_policy: String,
    pub network_policy: String,
    pub required_checks: Vec<String>,
}

impl NativeExecutionPolicy {
    pub(crate) fn codex(permission_mode: &str, required_checks: Vec<String>) -> Self {
        Self {
            execution_mode: "native_tools".into(),
            permission_mode: permission_mode.into(),
            runtime_profile: "codex_cli.v1".into(),
            approval_policy: "never".into(),
            network_policy: "config_default_not_isolated".into(),
            required_checks,
        }
    }

    pub(crate) fn for_roles(
        roles: &[MissionRoleAssignment],
        permission_mode: &str,
        required_checks: Vec<String>,
    ) -> Result<Self, Box<dyn Error>> {
        use super::native_runtime::Provider;
        let provider = roles
            .first()
            .and_then(|role| Provider::from_id(&role.executor))
            .ok_or("原生预授权需要固定的受支持执行器团队")?;
        for role in roles {
            if role.executor != provider.id() {
                return Err(
                    "当前原生预授权要求团队使用同一执行器；不能隐式合并不同原生配置".into(),
                );
            }
            crate::workflow::validate_runtime_instance(
                &role.executor,
                role.runtime_instance_id.as_deref(),
            )?;
            crate::workflow::validate_native_pinned_model(provider, &role.model, &role.service_id)?;
        }
        let value = if provider == Provider::Codex {
            Self::codex(permission_mode, required_checks)
        } else {
            Self {
                execution_mode: "native_tools".into(),
                permission_mode: permission_mode.into(),
                runtime_profile: provider.policy_profile().into(),
                approval_policy: provider.policy_approval(permission_mode).into(),
                network_policy: "config_default_not_isolated".into(),
                required_checks,
            }
        };
        value.validate()?;
        Ok(value)
    }

    /// Resolve the native mapping while creating a new approval subject. A
    /// persisted approval resolves only its own immutable profile identifier.
    pub(crate) fn for_new_schedule(
        roles: &[MissionRoleAssignment],
        permission_mode: &str,
        required_checks: Vec<String>,
    ) -> Result<Self, Box<dyn Error>> {
        use crate::runtime::acp::opencode_policy::NativeProfile;
        let mut policy = Self::for_roles(roles, permission_mode, required_checks)?;
        if policy.provider()? != super::native_runtime::Provider::OpenCode {
            return Ok(policy);
        }
        let mut selected = None;
        let mut instances = BTreeSet::new();
        for role in roles {
            if !instances.insert(role.runtime_instance_id.as_deref()) {
                continue;
            }
            let profile = role
                .runtime_instance_id
                .as_deref()
                .map(NativeProfile::for_mission_instance)
                .transpose()?
                .unwrap_or(NativeProfile::CURRENT);
            if selected.is_some_and(|original| original != profile) {
                return Err("原生预授权要求 OpenCode 团队实例使用同一权限配置".into());
            }
            selected = Some(profile);
        }
        if let Some(profile) = selected {
            policy.runtime_profile = profile.id().into();
        }
        policy.validate()?;
        Ok(policy)
    }

    /// The original persisted policy, never a Workflow input or mutable launch
    /// profile, selects this pre-session adapter constraint.
    pub(crate) fn opencode_profile(
        &self,
    ) -> Option<crate::runtime::acp::opencode_policy::NativeProfile> {
        crate::runtime::acp::opencode_policy::NativeProfile::from_id(&self.runtime_profile)
    }

    pub(crate) fn provider(&self) -> Result<super::native_runtime::Provider, Box<dyn Error>> {
        super::native_runtime::Provider::from_policy_profile(&self.runtime_profile)
            .ok_or_else(|| "原生预授权执行器配置不受支持，不能推断或替换执行器".into())
    }

    fn validate(&self) -> Result<(), Box<dyn Error>> {
        let provider = self.provider()?;
        let read_only = self.permission_mode == "read_only";
        if self.execution_mode != "native_tools"
            || !matches!(
                self.permission_mode.as_str(),
                "read_only" | "workspace_write" | "full_access"
            )
            || self.approval_policy != provider.policy_approval(&self.permission_mode)
            || self.network_policy != "config_default_not_isolated"
        {
            return Err(
                "原生预授权需要与固定执行器一致的原生权限、审批映射和默认非隔离网络配置".into(),
            );
        }
        provider.permissions(
            "native_tools",
            &self.permission_mode,
            if read_only { "" } else { &self.permission_mode },
            false,
            read_only,
        )?;
        if read_only {
            if self.required_checks != [DIFF_CHECK] {
                return Err("原生只读预授权只支持宿主候选完整性检查".into());
            }
            return Ok(());
        }
        if self.required_checks.is_empty() || self.required_checks.len() > 32 {
            return Err("原生预授权需要 1–32 项已冻结的真实检查".into());
        }
        let mut seen = BTreeSet::new();
        let mut functional = false;
        for command in &self.required_checks {
            if command.trim() != command || !seen.insert(command) {
                return Err("原生预授权检查必须去重且不含首尾空白".into());
            }
            functional |= super::checks::is_functional_required_check(command)?;
        }
        if !functional {
            return Err("原生预授权必须包含功能检查；git diff --check 不能替代功能验证".into());
        }
        Ok(())
    }
}

pub(crate) fn path_in_scope(path: &str, scopes: &[String]) -> bool {
    super::contract::path_allowed(path, scopes)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizationRef {
    pub id: String,
    pub revision: u64,
    pub policy_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidatePolicy {
    pub schema_version: String,
    pub schedule_id: String,
    pub schedule_sha256: String,
    pub project_id: String,
    pub workspace_id: String,
    pub source_root: String,
    pub title: String,
    pub objective: String,
    pub acceptance_criteria: Vec<String>,
    pub workflow: MissionWorkflowPin,
    pub roles: Vec<MissionRoleAssignment>,
    pub read_paths: Vec<String>,
    pub write_paths: Vec<String>,
    pub max_tasks: u32,
    pub budget: MissionBudget,
    pub expires_at: u64,
    pub max_occurrences: u32,
    pub delivery: String,
    pub checks: Vec<String>,
    pub overlap: String,
    /// Omitted for all historical policies, preserving their exact JSON/hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeExecutionPolicy>,
}

pub(crate) fn sha256<T: Serialize>(value: &T) -> Result<String, Box<dyn Error>> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

pub(crate) fn validate_scopes(paths: &[String], allow_root: bool) -> Result<(), Box<dyn Error>> {
    if paths.is_empty() || paths.len() > 128 {
        return Err("预授权需要明确的相对路径范围".into());
    }
    let mut seen = BTreeSet::new();
    for path in paths {
        if allow_root && path == "." {
            continue;
        }
        if path.is_empty()
            || path.contains('\\')
            || path.contains(':')
            || path.chars().any(char::is_control)
            || Path::new(path)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || Path::new(path).components().any(|part| {
                part.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(".git")
            })
            || !seen.insert(path.to_lowercase())
        {
            return Err(
                "预授权范围只接受唯一的工作区相对文件或目录，禁止 .git、绝对路径和上级跳转".into(),
            );
        }
    }
    Ok(())
}

impl CandidatePolicy {
    pub(crate) fn is_native(&self) -> bool {
        self.schema_version == NATIVE_POLICY && self.native.is_some()
    }

    pub(crate) fn execution_mode(&self) -> &str {
        self.native
            .as_ref()
            .filter(|_| self.is_native())
            .map_or("", |native| native.execution_mode.as_str())
    }

    pub(crate) fn permission_mode(&self) -> &str {
        self.native
            .as_ref()
            .filter(|_| self.is_native())
            .map_or("workspace_write", |native| native.permission_mode.as_str())
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.permission_mode() == "read_only"
    }

    pub(crate) fn required_checks(&self) -> &[String] {
        static LEGACY_CHECKS: std::sync::LazyLock<[String; 1]> =
            std::sync::LazyLock::new(|| [DIFF_CHECK.into()]);
        self.native
            .as_ref()
            .filter(|_| self.is_native())
            .map_or(LEGACY_CHECKS.as_slice(), |native| {
                native.required_checks.as_slice()
            })
    }

    pub(crate) fn validate(&self, now: u64) -> Result<(), Box<dyn Error>> {
        self.validate_with_minutes_limit(now, 240)
    }

    /// One explicitly approved continuation retains cumulative Mission usage.
    /// Its new execution window is bounded independently from the original
    /// confirmation clock; this does not widen a recurring authorization.
    pub(crate) fn validate_continuation(&self, now: u64) -> Result<(), Box<dyn Error>> {
        if !self.is_native()
            || self.is_read_only()
            || self.expires_at > now.saturating_add(240 * 60)
        {
            return Err("原生候选续跑需要独立的四小时内有效期".into());
        }
        self.validate_with_minutes_limit(now, 525_600)
    }

    fn validate_with_minutes_limit(
        &self,
        now: u64,
        max_minutes: u32,
    ) -> Result<(), Box<dyn Error>> {
        let native = match (self.schema_version.as_str(), &self.native) {
            (LEGACY_POLICY, None) => false,
            (NATIVE_POLICY, Some(native)) => {
                native.validate()?;
                true
            }
            _ => return Err("预授权版本与执行合同不匹配；旧合同不会授予原生工具权限".into()),
        };
        let delivery = if self.is_read_only() {
            "read_only_result"
        } else {
            "candidate_review"
        };
        if (!native && self.schema_version != LEGACY_POLICY)
            || self.delivery != delivery
            || self.overlap != "skip"
            || (!native && self.checks != ["host.diff-check.v1", "read-only-review.v1"])
            || (native && self.checks != ["host.required-checks.v1", "read-only-review.v1"])
        {
            return Err(
                "首批预授权只支持隔离代码候选、固定差异检查与只读复核，重叠触发跳过".into(),
            );
        }
        for (name, id) in [
            ("schedule_id", &self.schedule_id),
            ("project_id", &self.project_id),
            ("workspace_id", &self.workspace_id),
        ] {
            super::require_id(name, id)?;
        }
        super::contract::require_sha256(&self.schedule_sha256)?;
        super::contract::validate_workflow_pin(&self.workflow)?;
        if self.title.trim().is_empty()
            || self.objective.trim().is_empty()
            || self.acceptance_criteria.is_empty()
            || self.max_tasks == 0
            || self.max_tasks > 16
            || self.max_occurrences == 0
            || self.max_occurrences > 1000
            || self.expires_at <= now
            || self.expires_at.saturating_sub(now) > 366 * 86400
        {
            return Err(
                "预授权需要需求、验收标准、1–16 个任务、有限运行次数及一年内的到期时间".into(),
            );
        }
        if !Path::new(&self.source_root).is_absolute() || self.source_root.trim().is_empty() {
            return Err("预授权必须绑定宿主解析的完整工作区路径".into());
        }
        validate_scopes(&self.read_paths, true)?;
        if self.is_read_only() {
            if !self.write_paths.is_empty() {
                return Err("只读预授权的写入范围必须为空".into());
            }
        } else {
            validate_scopes(&self.write_paths, true)?;
        }
        // Native tools may iterate and repair within an admitted turn. The
        // scheduled cross-attempt repair admission is not wired yet: reject a
        // nonzero request rather than silently ignoring it or replaying work.
        if native && self.budget.max_repair_attempts != 0 {
            return Err("当前原生定时合同尚未接入跨执行尝试的自动 repair；可在原生轮次内测试修复，但本版 max_repair_attempts 必须为 0".into());
        }
        if self.budget.max_rounds == 0
            || self.budget.max_rounds > 64
            || self.budget.max_minutes == 0
            || self.budget.max_minutes > max_minutes
            || self.budget.max_repair_attempts != 0
            || self.budget.max_total_tokens.is_some_and(|value| value == 0)
            || self.budget.max_cost.is_some()
            || self.budget.currency.is_some()
        {
            return Err(format!(
                "代码候选需 1–64 轮、1–{max_minutes} 分钟、禁止自动追加修复；首批不支持费用上限"
            )
            .into());
        }
        let assignment = super::MissionAssignmentInput {
            roles: self.roles.clone(),
            task_roles: vec![],
            applied_by: "schedule-policy".into(),
            recommended: false,
        };
        super::contract::validate_assignment(&assignment)?;
        if !self.roles.iter().any(|role| role.role_id == "reviewer") || self.roles.len() < 2 {
            return Err("预授权必须固定实现职责及独立复核职责".into());
        }
        let provider = if native {
            self.native
                .as_ref()
                .ok_or("原生预授权配置缺失")?
                .provider()?
        } else {
            super::native_runtime::Provider::Codex
        };
        for role in &self.roles {
            if native && role.executor != provider.id() {
                return Err("预授权职责执行器与已冻结原生配置不一致".into());
            }
            if native {
                crate::workflow::validate_native_pinned_model(
                    provider,
                    &role.model,
                    &role.service_id,
                )?;
            } else if role.executor != "personal.codex"
                || !role.service_id.is_empty()
                || !role.model.starts_with("cli:codex:")
                || role.model.len() <= "cli:codex:".len()
            {
                return Err("预授权要求每个职责固定 Codex 和显式原生模型；专家可选".into());
            }
            if let Some(pin) = role.expert.as_ref() {
                super::validate_expert_pin(pin)?;
            }
        }
        Ok(())
    }

    pub(crate) fn subject(
        &self,
        id: &str,
        revision: u64,
    ) -> Result<ApprovalSubject, Box<dyn Error>> {
        Ok(ApprovalSubject {
            kind: SUBJECT_KIND.into(),
            id: id.into(),
            revision,
            sha256: sha256(self)?,
        })
    }

    /// Validate the entire generated proposal. A task selection is never used
    /// to hide an unauthorized task from the host's review.
    pub(crate) fn validate_plan(
        &self,
        mission: &MissionView,
        proposal: &MissionPlanProposal,
    ) -> Result<(), Box<dyn Error>> {
        super::contract::validate_proposal(proposal)?;
        let assigned = mission
            .assignment
            .as_ref()
            .ok_or("代码候选尚未指派固定团队")?;
        if !self.matches_roles(&assigned.roles)
            || mission.workflow.as_ref() != Some(&self.workflow)
            || (!self.is_native()
                && (mission.workspace.permission_mode == "full_access"
                    || !mission.workspace.execution_mode.is_empty()))
            || (self.is_native()
                && (mission.workspace.execution_mode != self.execution_mode()
                    || mission.workspace.permission_mode != self.permission_mode()
                    || mission.workspace.read_scope != self.read_paths
                    || mission.workspace.write_scope != self.write_paths))
            || crate::workspace_registry::paths_equal(&mission.workspace.root, &self.source_root)
            || proposal.tasks.is_empty()
            || proposal.tasks.len() > self.max_tasks as usize
        {
            return Err("生成计划的团队、方法、候选工作区或任务数量不在预授权合同内".into());
        }
        if proposal.scheduling.as_ref().is_some_and(|scheduling| {
            scheduling.max_active_tasks != 1
                || !scheduling.task_resources.is_empty()
                || !scheduling.executor_limits.is_empty()
        }) {
            return Err("首批定时代码候选按任务串行生成，并保留独立只读复核".into());
        }
        if self
            .acceptance_criteria
            .iter()
            .any(|criterion| !proposal.required_acceptance.contains(criterion))
        {
            return Err("生成计划未保留已授权的完整验收标准".into());
        }
        let budget = &proposal.budget;
        if budget.max_rounds > self.budget.max_rounds
            || budget.max_minutes > self.budget.max_minutes
            || budget.max_repair_attempts != 0
            || budget.max_cost.is_some()
            || budget.currency.is_some()
            || self
                .budget
                .max_total_tokens
                .is_some_and(|limit| budget.max_total_tokens.is_none_or(|value| value > limit))
        {
            return Err("生成计划预算超出预授权合同".into());
        }
        for task in &proposal.tasks {
            if self.is_read_only() && (task.read_paths.is_empty() || !task.write_paths.is_empty()) {
                return Err("只读预授权任务必须有读取范围且不授予写入权限".into());
            }
            if !task.read_paths.is_empty() {
                validate_scopes(&task.read_paths, true)?;
            }
            if !task.write_paths.is_empty() {
                validate_scopes(&task.write_paths, true)?;
            }
            let role = self
                .roles
                .iter()
                .find(|role| role.role_id == task.execution.role_id)
                .ok_or("生成计划含未授权职责")?;
            if task.execution.executor != role.executor
                || task.execution.runtime_instance_id != role.runtime_instance_id
                || task.execution.model != role.model
                || task.execution.service_id != role.service_id
                || task.execution.expert != role.expert
                || !task.repair_of.is_empty()
                || task.required_checks.as_slice() != self.required_checks()
                || task
                    .read_paths
                    .iter()
                    .any(|path| !super::contract::path_allowed(path, &self.read_paths))
                || task
                    .write_paths
                    .iter()
                    .any(|path| !super::contract::path_allowed(path, &self.write_paths))
            {
                return Err("生成计划的执行器、模型、专家、范围或检查不在预授权合同内".into());
            }
        }
        Ok(())
    }

    pub(crate) fn matches_roles(&self, roles: &[MissionRoleAssignment]) -> bool {
        self.roles.len() == roles.len()
            && self.roles.iter().zip(roles).all(|(frozen, applied)| {
                // A pre-existing authorization may omit the selection field.
                // Compare the effective selection without altering its digest.
                let selection = |role: &MissionRoleAssignment| {
                    role.expert_selection.unwrap_or(if role.expert.is_some() {
                        super::MissionExpertSelection::Specialized
                    } else {
                        super::MissionExpertSelection::Generic
                    })
                };
                frozen.role_id == applied.role_id
                    && frozen.label == applied.label
                    && frozen.expert == applied.expert
                    && selection(frozen) == selection(applied)
                    && frozen.executor == applied.executor
                    && frozen.runtime_instance_id == applied.runtime_instance_id
                    && frozen.service_id == applied.service_id
                    && frozen.model == applied.model
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_JSON: &str = r#"{"schema_version":"scheduled_candidate_policy.v1","schedule_id":"schedule","schedule_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","project_id":"project","workspace_id":"workspace","source_root":"C:/fixture","title":"Legacy","objective":"Preserve authority","acceptance_criteria":["review"],"workflow":{"workflow_id":"workflow","workflow_version":"1.0.0","workflow_sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","entrypoint":""},"roles":[],"read_paths":["."],"write_paths":["src"],"max_tasks":2,"budget":{"max_rounds":4,"max_minutes":10,"max_repair_attempts":0,"max_total_tokens":null,"max_cost":null},"expires_at":1900000000,"max_occurrences":2,"delivery":"candidate_review","checks":["host.diff-check.v1","read-only-review.v1"],"overlap":"skip"}"#;

    #[test]
    fn legacy_policy_json_and_subject_hash_remain_byte_identical() {
        let policy: CandidatePolicy = serde_json::from_str(LEGACY_JSON).unwrap();
        assert!(!policy.is_native());
        assert_eq!(policy.execution_mode(), "");
        assert_eq!(policy.permission_mode(), "workspace_write");
        assert_eq!(policy.required_checks(), &[DIFF_CHECK.to_string()]);
        assert_eq!(serde_json::to_string(&policy).unwrap(), LEGACY_JSON);
        let digest = format!("{:x}", Sha256::digest(LEGACY_JSON.as_bytes()));
        assert_eq!(sha256(&policy).unwrap(), digest);
        assert_eq!(policy.subject("legacy", 1).unwrap().sha256, digest);
    }

    #[test]
    fn policy_versions_never_promote_legacy_or_missing_native_authority() {
        let mut policy: CandidatePolicy = serde_json::from_str(LEGACY_JSON).unwrap();
        policy.native = Some(NativeExecutionPolicy::codex(
            "full_access",
            vec!["node --test tests/check.mjs".into()],
        ));
        assert!(policy.validate(1).unwrap_err().to_string().contains("版本"));
        policy.native = None;
        policy.schema_version = NATIVE_POLICY.into();
        assert!(policy.validate(1).unwrap_err().to_string().contains("版本"));
        policy.schema_version = "scheduled_candidate_policy.v3".into();
        assert!(policy.validate(1).is_err());
        let mut raw: serde_json::Value = serde_json::from_str(LEGACY_JSON).unwrap();
        raw["native_override"] = serde_json::json!(true);
        assert!(serde_json::from_value::<CandidatePolicy>(raw).is_err());
    }

    #[test]
    fn native_v2_profile_requires_real_permission_and_functional_checks() {
        let valid = NativeExecutionPolicy::codex(
            "full_access",
            vec![
                "git diff --check".into(),
                "node --test tests/check.mjs".into(),
            ],
        );
        valid.validate().unwrap();
        for mutation in [
            "mode",
            "permission",
            "profile",
            "approval",
            "network",
            "diff_only",
            "empty",
            "duplicate",
            "shell",
            "whitespace",
        ] {
            let mut native = valid.clone();
            match mutation {
                "mode" => native.execution_mode.clear(),
                "permission" => native.permission_mode = "read_only".into(),
                "profile" => native.runtime_profile = "unknown".into(),
                "approval" => native.approval_policy = "on_request".into(),
                "network" => native.network_policy = "isolated".into(),
                "diff_only" => native.required_checks = vec![DIFF_CHECK.into()],
                "empty" => native.required_checks.clear(),
                "duplicate" => native
                    .required_checks
                    .push(native.required_checks[0].clone()),
                "shell" => native.required_checks = vec!["node check.mjs && echo pass".into()],
                "whitespace" => {
                    native.required_checks = vec![" node --test tests/check.mjs".into()]
                }
                _ => unreachable!(),
            }
            assert!(native.validate().is_err(), "{mutation}");
        }
        NativeExecutionPolicy::codex("workspace_write", valid.required_checks)
            .validate()
            .unwrap();
    }

    #[test]
    fn native_v2_subject_hash_binds_profile_permission_and_checks() {
        let mut policy: CandidatePolicy = serde_json::from_str(LEGACY_JSON).unwrap();
        policy.schema_version = NATIVE_POLICY.into();
        policy.native = Some(NativeExecutionPolicy::codex(
            "full_access",
            vec!["node --test tests/check.mjs".into()],
        ));
        let original = sha256(&policy).unwrap();
        for mutation in [
            "mode",
            "permission",
            "profile",
            "approval",
            "network",
            "checks",
            "repair",
        ] {
            let mut changed = policy.clone();
            let native = changed.native.as_mut().unwrap();
            match mutation {
                "mode" => native.execution_mode = "changed".into(),
                "permission" => native.permission_mode = "workspace_write".into(),
                "profile" => native.runtime_profile = "changed".into(),
                "approval" => native.approval_policy = "changed".into(),
                "network" => native.network_policy = "changed".into(),
                "checks" => native.required_checks.push(DIFF_CHECK.into()),
                "repair" => changed.budget.max_repair_attempts = 1,
                _ => unreachable!(),
            }
            assert_ne!(sha256(&changed).unwrap(), original, "{mutation}");
        }
    }

    fn roles(provider: super::super::native_runtime::Provider) -> Vec<MissionRoleAssignment> {
        let model = match provider {
            super::super::native_runtime::Provider::Codex => "cli:codex:fixture-model",
            super::super::native_runtime::Provider::Claude => "acp:claude:fixture-model",
            super::super::native_runtime::Provider::OpenCode => "acp:opencode:fixture-model",
            super::super::native_runtime::Provider::Harness => {
                r#"acp:deepseek-harness:["fixture-route","fixture-model"]"#
            }
        };
        ["implementer", "reviewer"]
            .into_iter()
            .map(|role| {
                serde_json::from_value(serde_json::json!({
                    "role_id":role,"executor":provider.id(),"model":model
                }))
                .unwrap()
            })
            .collect()
    }

    fn native_policy(provider: super::super::native_runtime::Provider) -> CandidatePolicy {
        let mut policy: CandidatePolicy = serde_json::from_str(LEGACY_JSON).unwrap();
        policy.schema_version = NATIVE_POLICY.into();
        policy.expires_at = 1_795_580_000 + 3600;
        policy.roles = roles(provider);
        policy.native = Some(
            NativeExecutionPolicy::for_roles(
                &policy.roles,
                "full_access",
                vec!["node --test tests/check.mjs".into()],
            )
            .unwrap(),
        );
        policy.checks = vec![
            "host.required-checks.v1".into(),
            "read-only-review.v1".into(),
        ];
        policy
    }

    #[test]
    fn read_only_preauthorization_freezes_empty_writes_and_host_check() {
        use super::super::native_runtime::Provider;
        let mut policy = native_policy(Provider::Codex);
        policy.native = Some(
            NativeExecutionPolicy::for_roles(&policy.roles, "read_only", vec![DIFF_CHECK.into()])
                .unwrap(),
        );
        policy.delivery = "read_only_result".into();
        let now = 1_795_580_000;
        assert!(policy.validate(now).is_err());
        policy.write_paths.clear();
        policy.validate(now).unwrap();
        assert!(policy.validate_continuation(now).is_err());
        let authorized = policy.subject("fixture", 1).unwrap().sha256;
        assert!(NativeExecutionPolicy::for_roles(
            &policy.roles,
            "read_only",
            vec!["node check.js".into()]
        )
        .is_err());
        policy.read_paths = vec!["docs".into()];
        assert_ne!(policy.subject("fixture", 1).unwrap().sha256, authorized);
        policy.delivery = "candidate_review".into();
        assert!(policy.validate(now).is_err());
    }

    #[test]
    fn native_role_factory_preserves_codex_json_and_original_policy_subject() {
        use super::super::native_runtime::Provider;
        let checks = vec!["node --test tests/check.mjs".into()];
        let old = NativeExecutionPolicy::codex("full_access", checks.clone());
        let actual =
            NativeExecutionPolicy::for_roles(&roles(Provider::Codex), "full_access", checks)
                .unwrap();
        assert_eq!(actual, old);
        const CODEX_JSON: &str = r#"{"execution_mode":"native_tools","permission_mode":"full_access","runtime_profile":"codex_cli.v1","approval_policy":"never","network_policy":"config_default_not_isolated","required_checks":["node --test tests/check.mjs"]}"#;
        assert_eq!(serde_json::to_string(&actual).unwrap(), CODEX_JSON);
        let mut policy = native_policy(Provider::Codex);
        policy.validate(1_795_580_000).unwrap();
        let original = policy.subject("fixed-original", 1).unwrap();
        policy.native = Some(old);
        assert_eq!(policy.subject("fixed-original", 1).unwrap(), original);
    }

    #[test]
    fn native_profiles_bind_exact_acp_adapter_approval_and_original_permission_mapping() {
        use super::super::native_runtime::Provider;
        for provider in [Provider::Claude, Provider::OpenCode] {
            let policy = native_policy(provider);
            policy.validate(1_795_580_000).unwrap();
            let profile = policy.native.as_ref().unwrap();
            assert_eq!(profile.provider().unwrap(), provider);
            assert_eq!(profile.runtime_profile, provider.policy_profile());
            assert_eq!(profile.approval_policy, "allow_once");
            assert_eq!(profile.network_policy, "config_default_not_isolated");
            // Entry support does not substitute for the durable grant. The
            // policy/profile/model/permission checks below remain independent.
            assert!(provider.scheduled_admitted());
            assert_eq!(
                NativeExecutionPolicy::for_roles(
                    &policy.roles,
                    "workspace_write",
                    profile.required_checks.clone()
                )
                .unwrap_err()
                .to_string(),
                crate::runtime::acp::validate_native_workflow_access(
                    provider.id(),
                    "workspace_write"
                )
                .unwrap_err()
                .to_string()
            );
            for field in ["approval", "network", "adapter", "model"] {
                let mut changed = policy.clone();
                match field {
                    "approval" => changed.native.as_mut().unwrap().approval_policy = "never".into(),
                    "network" => {
                        changed.native.as_mut().unwrap().network_policy = "isolated".into()
                    }
                    "adapter" => changed
                        .native
                        .as_mut()
                        .unwrap()
                        .runtime_profile
                        .push_str("-other-version"),
                    "model" => changed.roles[0].model = "acp:foreign:model".into(),
                    _ => unreachable!(),
                }
                assert!(changed.validate(1_795_580_000).is_err(), "{field}");
                assert_ne!(sha256(&changed).unwrap(), sha256(&policy).unwrap());
            }
        }
    }

    #[test]
    fn audited_opencode_policy_requires_a_new_subject_and_keeps_old_json_unchanged() {
        use super::super::native_runtime::Provider;
        use crate::runtime::acp::opencode_policy::NativeProfile;
        const LEGACY: &str = r#"{"execution_mode":"native_tools","permission_mode":"full_access","runtime_profile":"opencode_acp_2.4.0.v1","approval_policy":"allow_once","network_policy":"config_default_not_isolated","required_checks":["node --test tests/check.mjs"]}"#;
        let frozen: NativeExecutionPolicy = serde_json::from_str(LEGACY).unwrap();
        frozen.validate().unwrap();
        assert_eq!(frozen.provider().unwrap(), Provider::OpenCode);
        assert_eq!(frozen.opencode_profile(), Some(NativeProfile::Legacy240));
        assert_eq!(serde_json::to_string(&frozen).unwrap(), LEGACY);
        let current = NativeExecutionPolicy::for_roles(
            &roles(Provider::OpenCode),
            "full_access",
            frozen.required_checks.clone(),
        )
        .unwrap();
        assert_eq!(current.opencode_profile(), Some(NativeProfile::CURRENT));
        assert_ne!(current.runtime_profile, frozen.runtime_profile);
        let mut policy = native_policy(Provider::OpenCode);
        let current_subject = policy.subject("same-schedule", 1).unwrap();
        policy.native.as_mut().unwrap().runtime_profile = NativeProfile::Session242.id().into();
        policy.validate(1_795_580_000).unwrap();
        let session_subject = policy.subject("same-schedule", 1).unwrap();
        assert_ne!(session_subject, current_subject);
        assert_eq!(
            policy.native.as_ref().unwrap().opencode_profile(),
            Some(NativeProfile::Session242)
        );
        policy.native.as_mut().unwrap().runtime_profile = frozen.runtime_profile.clone();
        policy.validate(1_795_580_000).unwrap();
        let legacy_subject = policy.subject("same-schedule", 1).unwrap();
        assert_ne!(legacy_subject, current_subject);
        assert_ne!(legacy_subject, session_subject);
        assert_eq!(serde_json::to_string(&frozen).unwrap(), LEGACY);
        for provider in [Provider::Codex, Provider::Claude] {
            assert_eq!(
                native_policy(provider).native.unwrap().opencode_profile(),
                None
            );
        }
    }

    #[test]
    fn native_role_profile_rejects_mixed_executors_empty_models_and_service_substitution() {
        use super::super::native_runtime::Provider;
        for provider in [Provider::Codex, Provider::Claude, Provider::OpenCode] {
            for field in ["mixed", "empty", "bare", "service", "unsupported"] {
                let mut roles = roles(provider);
                match field {
                    "mixed" => {
                        roles[1].executor = if provider == Provider::Codex {
                            "acp.claude"
                        } else {
                            "personal.codex"
                        }
                        .into()
                    }
                    "empty" => roles[0].model.clear(),
                    "bare" => roles[0].model = "unbound-model".into(),
                    "service" => roles[0].service_id = "foreign-service".into(),
                    "unsupported" => roles[0].executor = "acp.unknown".into(),
                    _ => unreachable!(),
                }
                assert!(
                    NativeExecutionPolicy::for_roles(
                        &roles,
                        "full_access",
                        vec!["node --test test.mjs".into()]
                    )
                    .is_err(),
                    "{provider:?}: {field}"
                );
            }
        }
        assert!(NativeExecutionPolicy::for_roles(
            &[],
            "full_access",
            vec!["node --test test.mjs".into()]
        )
        .is_err());
    }

    #[test]
    fn original_codex_policy_never_authorizes_replaced_acp_team_or_profile() {
        use super::super::native_runtime::Provider;
        let original = native_policy(Provider::Codex);
        original.validate(1_795_580_000).unwrap();
        let subject = original.subject("original-grant", 1).unwrap();
        for provider in [Provider::Claude, Provider::OpenCode] {
            let mut changed = original.clone();
            changed.roles = roles(provider);
            assert!(
                changed.validate(1_795_580_000).is_err(),
                "old Codex profile cannot change executor"
            );
            changed.native = Some(
                NativeExecutionPolicy::for_roles(
                    &changed.roles,
                    "full_access",
                    original.required_checks().to_vec(),
                )
                .unwrap(),
            );
            changed.validate(1_795_580_000).unwrap();
            assert_ne!(
                changed.subject("original-grant", 1).unwrap().sha256,
                subject.sha256,
                "a different approved subject is required; an old grant cannot be reused"
            );
        }
    }

    #[test]
    fn instance_selection_changes_policy_subject_and_never_matches_omission() {
        let mut policy = native_policy(super::super::native_runtime::Provider::OpenCode);
        let original = policy.subject("instance", 1).unwrap();
        let original_roles = policy.roles.clone();
        policy.roles[0].runtime_instance_id = Some("acp.implementation".into());
        policy.roles[1].runtime_instance_id = Some("acp.reviewer".into());
        policy.validate(1_795_580_000).unwrap();
        assert_ne!(original, policy.subject("instance", 1).unwrap());
        assert!(!policy.matches_roles(&original_roles));
        assert!(policy.matches_roles(&policy.roles));
        for instance in [None, Some("acp.other".into()), Some("acp.opencode".into())] {
            let mut applied = policy.roles.clone();
            applied[0].runtime_instance_id = instance;
            assert!(!policy.matches_roles(&applied));
        }
        let mut proposal: MissionPlanProposal = serde_json::from_value(serde_json::json!({
            "summary":"Exact instance", "tasks":[{"id":"work","title":"Work","read_paths":["."],"write_paths":["src"],
            "required_checks":["node --test tests/check.mjs"],"execution":{"executor":"acp.opencode","role_id":"implementer","model":"acp:opencode:fixture-model","runtime_instance_id":"acp.implementation"}}],
            "required_acceptance":policy.acceptance_criteria,"budget":policy.budget
        })).unwrap();
        let mission: MissionView = serde_json::from_value(serde_json::json!({
            "schema_version":"mission.v1","mission_id":"fixture","title":"fixture","objective":"fixture","status":"active",
            "workspace":{"root":"C:/separate-candidate","read_scope":policy.read_paths,"write_scope":policy.write_paths,
                "execution_mode":"native_tools","permission_mode":"full_access"},
            "workflow":policy.workflow,"assignment":{"roles":policy.roles,"applied_by":"fixture","applied_at":"now"},
            "acceptance_criteria":[],"plan_revision":1,"plan_sha256":"plan","plan_summary":"fixture","required_acceptance":[],
            "budget":null,"confirmation":null,"proposed_tasks":[],"tasks":[],"created_at":"now","updated_at":"now"
        })).unwrap();
        policy.validate_plan(&mission, &proposal).unwrap();
        // A planner's cosmetic rewrite still changes the approved contract.
        // Preserve the R474 rejection boundary even when prompting for verbatim
        // copies; never normalize a provider response into authorized content.
        policy.acceptance_criteria =
            vec!["自然定时只触发一次，固定acp.opencode实例/模型；unknown不重发".into()];
        proposal.required_acceptance = policy.acceptance_criteria.clone();
        policy.validate_plan(&mission, &proposal).unwrap();
        for rewritten in [
            "自然定时只触发一次，固定 acp.opencode 实例/模型；unknown 不重发",
            "自然定时只触发一次,固定acp.opencode实例/模型;unknown不重发",
            "自然定时只触发一次，固定acp.opencode实例/模型",
        ] {
            proposal.required_acceptance = vec![rewritten.into()];
            assert_eq!(
                policy
                    .validate_plan(&mission, &proposal)
                    .unwrap_err()
                    .to_string(),
                "生成计划未保留已授权的完整验收标准"
            );
        }
        proposal.required_acceptance = policy.acceptance_criteria.clone();
        for instance in [None, Some("acp.other".into()), Some("acp.opencode".into())] {
            proposal.tasks[0].execution.runtime_instance_id = instance;
            assert!(policy.validate_plan(&mission, &proposal).is_err());
        }
    }
    #[test]
    fn harness_policy_is_new_explicit_authority_with_mode_specific_approval() {
        use super::super::native_runtime::Provider;
        let full = native_policy(Provider::Harness);
        full.validate(1_795_580_000).unwrap();
        let native = full.native.as_ref().unwrap();
        assert_eq!(native.provider().unwrap(), Provider::Harness);
        assert_eq!(native.runtime_profile, "deepseek_harness_acp_launch.v1");
        assert_eq!(native.approval_policy, "never");
        assert_eq!(native.opencode_profile(), None);
        let mut workspace = full.clone();
        workspace.native = Some(
            NativeExecutionPolicy::for_roles(
                &workspace.roles,
                "workspace_write",
                native.required_checks.clone(),
            )
            .unwrap(),
        );
        assert_eq!(workspace.native.as_ref().unwrap().approval_policy, "ask");
        workspace.validate(1_795_580_000).unwrap();
        assert_ne!(
            full.subject("same-occurrence", 1).unwrap().sha256,
            workspace.subject("same-occurrence", 1).unwrap().sha256
        );
        for original in [&full, &workspace] {
            for field in ["approval", "profile", "model", "service", "instance"] {
                let mut changed = original.clone();
                match field {
                    "approval" => {
                        changed.native.as_mut().unwrap().approval_policy = "allow_once".into()
                    }
                    "profile" => {
                        changed.native.as_mut().unwrap().runtime_profile = "codex_cli.v1".into()
                    }
                    "model" => {
                        changed.roles[0].model = "acp:deepseek-harness:unpaired-model".into()
                    }
                    "service" => changed.roles[0].service_id = "unrelated-service".into(),
                    "instance" => changed.roles[0].runtime_instance_id = Some("acp.other".into()),
                    _ => unreachable!(),
                }
                assert!(changed.validate(1_795_580_000).is_err(), "{field}");
                assert_ne!(sha256(&changed).unwrap(), sha256(original).unwrap());
            }
        }
        for provider in [Provider::Codex, Provider::Claude, Provider::OpenCode] {
            let mut old = native_policy(provider);
            let old_subject = old.subject("original-authority", 1).unwrap();
            old.roles = roles(Provider::Harness);
            assert!(old.validate(1_795_580_000).is_err());
            old.native = full.native.clone();
            old.validate(1_795_580_000).unwrap();
            assert_ne!(
                old_subject.sha256,
                old.subject("original-authority", 1).unwrap().sha256
            );
        }
    }
}
