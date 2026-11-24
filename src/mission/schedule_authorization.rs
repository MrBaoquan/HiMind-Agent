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
    pub(crate) fn validate(&self, now: u64) -> Result<(), Box<dyn Error>> {
        if self.schema_version != "scheduled_candidate_policy.v1"
            || self.delivery != "candidate_review"
            || self.overlap != "skip"
            || self.checks != ["host.diff-check.v1", "read-only-review.v1"]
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
        validate_scopes(&self.write_paths, true)?;
        if self.budget.max_rounds == 0
            || self.budget.max_rounds > 64
            || self.budget.max_minutes == 0
            || self.budget.max_minutes > 240
            || self.budget.max_repair_attempts != 0
            || self.budget.max_total_tokens.is_some_and(|value| value == 0)
            || self.budget.max_cost.is_some()
            || self.budget.currency.is_some()
        {
            return Err(
                "代码候选需 1–64 轮、1–240 分钟、禁止自动追加修复；首批不支持费用上限".into(),
            );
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
        for role in &self.roles {
            if role.executor != "personal.codex"
                || !role.service_id.is_empty()
                || !role.model.starts_with("cli:codex:")
                || role.model.len() <= "cli:codex:".len()
                || role.expert.is_none()
            {
                return Err("预授权要求每个职责固定 Codex、显式原生模型和专家内容版本".into());
            }
            super::validate_expert_pin(role.expert.as_ref().unwrap())?;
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
        if assigned.roles != self.roles
            || mission.workflow.as_ref() != Some(&self.workflow)
            || mission.workspace.permission_mode == "full_access"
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
                || task.execution.model != role.model
                || task.execution.service_id != role.service_id
                || task.execution.expert != role.expert
                || !task.repair_of.is_empty()
                || task.required_checks != [DIFF_CHECK]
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
}
