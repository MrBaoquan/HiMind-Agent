use fs4::fs_std::FileExt;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::{fs, io::Write, path::PathBuf};

use super::types::*;

const MAX_PENDING_APPROVALS: usize = 256;
const SCHEDULE_APPROVAL_KEY: &str = "schedule.mission.authorize";
pub(crate) const CHANNEL_ACTION_SUBJECT: &str = "channel.action.authorization";
const READ_ONLY_SCHEDULE_AUTO_APPROVED: &str = "read_only_schedule_full_access_auto_approved";
const FULL_ACCESS_AUTO_APPROVED: &str = "full_access_profile_auto_approved";
const APPROVAL_FACT_POLL_INTERVAL: Duration = Duration::from_secs(1);
pub(super) const MAX_APPROVAL_TEXT_BYTES: usize = 16 * 1024;

#[cfg(test)]
#[path = "bound_tests.rs"]
mod bound_tests;

#[cfg(test)]
#[path = "full_access_tests.rs"]
mod full_access_tests;

#[path = "scope.rs"]
mod scope;
pub(crate) use scope::ScopeContract;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogEntry {
    pub time: String,
    #[serde(default)]
    pub timestamp: u64,
    pub level: String,
    pub message: String,
}

pub struct ApprovalManager {
    pending: Mutex<Vec<PendingApproval>>,
    facts: Mutex<Vec<ApprovalFact>>,
    log_entries: Mutex<Vec<LogEntry>>,
    log_path: PathBuf,
    settings_path: PathBuf,
    facts_path: PathBuf,
    identity_path: PathBuf,
    instance_id: String,
    _instance_lock: Option<fs::File>,
}

impl ApprovalManager {
    pub(crate) fn instance_id(&self) -> &str {
        &self.instance_id
    }
    /// Persist an exact, purpose-bound review without holding a worker thread.
    /// Only effective full access can approve a new grant automatically.
    pub(crate) fn begin_subject_approval(
        &self,
        subject: ApprovalSubject,
        title: String,
        description: String,
    ) -> Result<ApprovalFact, String> {
        let request_type = match subject.kind.as_str() {
            CHANNEL_ACTION_SUBJECT => CHANNEL_ACTION_SUBJECT,
            "local.operation.scope" => "local.operation.scope",
            _ => SCHEDULE_APPROVAL_KEY,
        };
        self.begin_bound_approval(request_type, subject, title, description, false)
    }

    /// Persist a user-reviewed host contract under its own operation key.
    /// This keeps long-lived, scope-bound approvals distinct from one-shot
    /// capability prompts while sharing the durable subject ledger.
    pub(crate) fn begin_action_subject_approval(
        &self,
        subject: ApprovalSubject,
        title: String,
        description: String,
    ) -> Result<ApprovalFact, String> {
        if subject.kind != CHANNEL_ACTION_SUBJECT {
            return Err("群聊外发需要匹配的操作授权类型".into());
        }
        self.begin_bound_approval(CHANNEL_ACTION_SUBJECT, subject, title, description, false)
    }

    pub(crate) fn begin_read_only_schedule_approval(
        &self,
        subject: ApprovalSubject,
        title: String,
        description: String,
    ) -> Result<ApprovalFact, String> {
        self.begin_bound_approval(SCHEDULE_APPROVAL_KEY, subject, title, description, true)
    }

    fn begin_bound_approval(
        &self,
        request_type: &str,
        subject: ApprovalSubject,
        title: String,
        description: String,
        read_only_schedule: bool,
    ) -> Result<ApprovalFact, String> {
        use sha2::{Digest, Sha256};
        validate_approval_subject(&subject)?;
        if read_only_schedule && subject.kind != "schedule.mission.authorization" {
            return Err("只读定时审批策略只适用于定时计划合同".into());
        }
        if title.is_empty() || title.len() > 512 || description.len() > MAX_APPROVAL_TEXT_BYTES {
            return Err("审批标题或合同说明长度不合法".into());
        }
        if self._instance_lock.is_none() {
            return Err("审批进程身份未建立，不能申请定时授权".into());
        }
        let bytes = serde_json::to_vec(&subject).map_err(|error| error.to_string())?;
        let id = format!("subject:{:x}", Sha256::digest(bytes));
        let (mode, full_access_grant_id) = self.get_mode_for_key_with_source(
            request_type,
            ApprovalMode::Manual,
            true,
            Some("R3"),
            true,
        );
        let (status, reason) = match mode {
            ApprovalMode::AutoApprove => (ApprovalFactStatus::Approved, FULL_ACCESS_AUTO_APPROVED),
            ApprovalMode::AutoDeny => (ApprovalFactStatus::Rejected, "standard_policy_auto_denied"),
            _ => (ApprovalFactStatus::Pending, ""),
        };
        let _lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let mut facts = load_subject_facts(&self.facts_path)?;
        let existing = facts.iter().rposition(|fact| fact.id == id);
        if let Some(index) = existing {
            let existing = &facts[index];
            if existing.subject.as_ref() != Some(&subject) || existing.request_type != request_type
            {
                return Err("审批合同绑定不匹配，不能复用已有审批".into());
            }
            if existing.status != ApprovalFactStatus::Pending
                || status == ApprovalFactStatus::Pending
            {
                return Ok(existing.clone());
            }
        }
        if status == ApprovalFactStatus::Pending
            && facts
                .iter()
                .filter(|fact| fact.status == ApprovalFactStatus::Pending)
                .count()
                >= MAX_PENDING_APPROVALS
        {
            return Err("审批队列已满，请稍后重试".into());
        }
        let now = unix_now();
        let fact = ApprovalFact {
            schema_version: 2,
            id,
            request_type: request_type.into(),
            title,
            description,
            resolved_at_unix: if status == ApprovalFactStatus::Pending {
                0
            } else {
                now
            },
            status,
            created_at_unix: existing.map_or(now, |index| facts[index].created_at_unix),
            expires_at_unix: 0,
            resolution_reason: reason.into(),
            full_access_grant_id,
            owner_instance_id: self.instance_id.clone(),
            subject: Some(subject),
        };
        if let Some(index) = existing {
            facts[index] = fact.clone();
        } else {
            facts.push(fact.clone());
        }
        persist_facts_locked(&self.facts_path, &facts)?;
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts;
        }
        drop(_lock);
        let outcome = match fact.status {
            ApprovalFactStatus::Approved => "按本机完全放行策略批准合同",
            ApprovalFactStatus::Rejected => "按本机审批策略拒绝合同",
            _ => "等待合同审批",
        };
        self.add_log("info", &format!("{outcome}: {}", fact.title));
        // The existing global queue discovers this durable fact; there is no
        // detached request thread or receiver whose lifetime controls the grant.
        Ok(fact)
    }

    pub(crate) fn verify_subject_approval(
        &self,
        approval_id: &str,
        subject: &ApprovalSubject,
    ) -> Result<ApprovalFact, String> {
        self.verify_bound_approval(approval_id, subject, false)
    }

    pub(crate) fn verify_read_only_schedule_approval(
        &self,
        approval_id: &str,
        subject: &ApprovalSubject,
    ) -> Result<ApprovalFact, String> {
        self.verify_bound_approval(approval_id, subject, true)
    }

    pub(crate) fn subject_approval_fact(
        &self,
        approval_id: &str,
    ) -> Result<Option<ApprovalFact>, String> {
        self.reconcile_full_access_pending()?;
        let _lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        Ok(load_subject_facts(&self.facts_path)?
            .into_iter()
            .rev()
            .find(|fact| fact.id == approval_id))
    }

    fn verify_bound_approval(
        &self,
        approval_id: &str,
        subject: &ApprovalSubject,
        read_only_schedule: bool,
    ) -> Result<ApprovalFact, String> {
        validate_approval_subject(subject)?;
        let fact = self
            .subject_approval_fact(approval_id)?
            .ok_or("定时授权审批不存在")?;
        let request_type = match subject.kind.as_str() {
            CHANNEL_ACTION_SUBJECT => CHANNEL_ACTION_SUBJECT,
            "local.operation.scope" => "local.operation.scope",
            _ => SCHEDULE_APPROVAL_KEY,
        };
        if fact.schema_version < 2
            || fact.subject.as_ref() != Some(subject)
            || fact.request_type != request_type
            || fact.status != ApprovalFactStatus::Approved
            || fact.resolved_at_unix == 0
            || (fact.expires_at_unix != 0 && fact.expires_at_unix <= unix_now())
        {
            return Err("定时授权需要完全匹配且有效的合同审批".into());
        }
        match fact.resolution_reason.as_str() {
            "user_approved" => Ok(fact),
            FULL_ACCESS_AUTO_APPROVED => {
                // Each scheduled occurrence still verifies its durable contract
                // against the current posture before obtaining execution authority.
                let effective = if subject.kind == "schedule.mission.authorization" {
                    self.is_full_access()
                } else {
                    self.full_access_fact_is_current(&fact)
                };
                if !effective {
                    return Err("合同的完全放行授权已失效，自动执行已停止".into());
                }
                Ok(fact)
            }
            READ_ONLY_SCHEDULE_AUTO_APPROVED
                if read_only_schedule && subject.kind == "schedule.mission.authorization" =>
            {
                if !self.is_full_access() {
                    return Err("只读定时合同的完全放行授权已失效，自动执行已停止".into());
                }
                Ok(fact)
            }
            _ => Err("定时授权需要有效的合同审批来源".into()),
        }
    }

    pub(crate) fn approve_standard_workspace_operation(
        &self,
        workspace: &str,
        capability: &str,
        risk: &str,
        input: &serde_json::Value,
        title: &str,
        description: &str,
    ) -> Result<bool, String> {
        if !self.standard_workspace_operation(workspace, capability, risk, input) {
            return Ok(false);
        }
        let input_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(input).map_err(|e| e.to_string())?));
        self.record_immediate_fact(
            &generate_id(),
            capability,
            title,
            &format!("{description}\ninput_sha256={input_sha256}"),
            ApprovalFactStatus::Approved,
            "trusted_workspace_standard_auto_approved",
            None,
        )?;
        self.add_log("info", &format!("标准模式可信工作区自动批准: {capability}"));
        Ok(true)
    }

    /// All invocation adapters share one local queue so the desktop popup can
    /// approve requests raised by MCP, Tauri, local HTTP, or a worker.
    pub fn global() -> Arc<Self> {
        static INSTANCE: OnceLock<Arc<ApprovalManager>> = OnceLock::new();
        Arc::clone(INSTANCE.get_or_init(|| Arc::new(Self::new())))
    }

    pub fn new() -> Self {
        Self::new_in(crate::store::paths::agent_home())
    }

    fn new_in(agent_home: PathBuf) -> Self {
        let log_path = agent_home.join("logs").join("agent-events.jsonl");
        let settings_path = agent_home.join("approval-settings.json");
        let facts_path = agent_home.join("approval-requests.json");
        let identity_path = authorization_identity_path(&agent_home);
        let instance_id = generate_instance_id();
        let instance_lock = acquire_instance_lock(&agent_home, &instance_id);
        let log_entries = load_persisted_logs(&log_path);
        let (facts, interrupted) = recover_abandoned_facts(&agent_home, &facts_path)
            .unwrap_or_else(|_| (load_persisted_facts(&facts_path), 0));
        let manager = Self {
            pending: Mutex::new(Vec::new()),
            facts: Mutex::new(facts),
            log_entries: Mutex::new(log_entries),
            log_path,
            settings_path,
            facts_path,
            identity_path,
            instance_id,
            _instance_lock: instance_lock,
        };
        if interrupted > 0 {
            manager.add_log(
                "warn",
                &format!("Agent 重启时终结了 {interrupted} 条未完成审批；相关操作保持拒绝状态"),
            );
        }
        manager
    }

    pub fn request_approval(
        &self,
        request_type: RequestType,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        self.request_with_policy(
            request_type.key(),
            request_type.default_mode(),
            request_type.is_destructive(),
            Some(if request_type.is_destructive() {
                "R3"
            } else {
                "R2"
            }),
            title,
            description,
        )
    }

    pub(crate) fn request_approval_for_invocation(
        &self,
        invocation_id: &str,
        request_type: RequestType,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        self.request_with_policy_cancel_using_id(
            Some(invocation_id),
            None,
            request_type.key(),
            request_type.default_mode(),
            request_type.is_destructive(),
            false,
            Some(if request_type.is_destructive() { "R3" } else { "R2" }),
            title,
            description,
            &mut || Ok(false),
        )?
        .ok_or_else(|| "审批已取消".to_string())
    }

    pub fn request_capability_approval(
        &self,
        capability_id: &str,
        risk_level: &str,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        let risk_level = risk_level.trim().to_ascii_uppercase();
        let manual_only = super::policy::risk_rank(&risk_level) >= super::policy::risk_rank("R3");
        self.request_with_policy(
            capability_id,
            ApprovalMode::Manual,
            manual_only,
            Some(&risk_level),
            title,
            description,
        )
    }

    pub(crate) fn request_capability_approval_for_invocation(
        &self,
        invocation_id: &str,
        capability_id: &str,
        risk_level: &str,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        let risk_level = risk_level.trim().to_ascii_uppercase();
        let manual_only = super::policy::risk_rank(&risk_level) >= super::policy::risk_rank("R3");
        self.request_with_policy_cancel_using_id(
            Some(invocation_id),
            None,
            capability_id,
            ApprovalMode::Manual,
            manual_only,
            false,
            Some(&risk_level),
            title,
            description,
            &mut || Ok(false),
        )?
        .ok_or_else(|| "审批已取消".to_string())
    }

    /// Source reviews stay manual under ordinary profiles/rules. Effective
    /// full access is the user's explicit choice to approve all local reviews.
    pub(crate) fn request_explicit_capability_approval(
        &self,
        capability_id: &str,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        if self.approve_nested_scope_review(capability_id, &title, &description)? {
            return Ok(true);
        }
        self.request_with_policy_cancel_using_id(
            None,
            None,
            capability_id,
            ApprovalMode::Manual,
            true,
            true,
            Some("R3"),
            title,
            description,
            &mut || Ok(false),
        )?
        .ok_or_else(|| "审批已取消".to_string())
    }

    pub(crate) fn request_explicit_capability_approval_for_invocation(
        &self,
        invocation_id: &str,
        capability_id: &str,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        if self.approve_nested_scope_review(capability_id, &title, &description)? {
            return Ok(true);
        }
        self.request_with_policy_cancel_using_id(
            Some(invocation_id),
            None,
            capability_id,
            ApprovalMode::Manual,
            true,
            true,
            Some("R3"),
            title,
            description,
            &mut || Ok(false),
        )?
        .ok_or_else(|| "审批已取消".to_string())
    }

    pub fn request_capability_approval_with_cancel<F>(
        &self,
        capability_id: &str,
        risk_level: &str,
        title: String,
        description: String,
        mut is_canceled: F,
    ) -> Result<Option<bool>, String>
    where
        F: FnMut() -> Result<bool, String>,
    {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        let risk_level = risk_level.trim().to_ascii_uppercase();
        let manual_only = super::policy::risk_rank(&risk_level) >= super::policy::risk_rank("R3");
        self.request_with_policy_cancel(
            capability_id,
            ApprovalMode::Manual,
            manual_only,
            Some(&risk_level),
            title,
            description,
            &mut is_canceled,
        )
    }

    pub(crate) fn request_capability_approval_with_cancel_for_invocation<F>(
        &self,
        invocation_id: &str,
        capability_id: &str,
        risk_level: &str,
        title: String,
        description: String,
        mut is_canceled: F,
    ) -> Result<Option<bool>, String>
    where
        F: FnMut() -> Result<bool, String>,
    {
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        let risk_level = risk_level.trim().to_ascii_uppercase();
        let manual_only = super::policy::risk_rank(&risk_level) >= super::policy::risk_rank("R3");
        self.request_with_policy_cancel_using_id(
            Some(invocation_id),
            None,
            capability_id,
            ApprovalMode::Manual,
            manual_only,
            false,
            Some(&risk_level),
            title,
            description,
            &mut is_canceled,
        )
    }

    /// A full-access fact authorizes only while the same local posture remains
    /// effective. Call at the last host-owned boundary before beginning side effects.
    pub(crate) fn ensure_full_access_decision_current(&self, id: &str) -> Result<(), String> {
        let Some(fact) = self.latest_fact(id)? else {
            return Ok(());
        };
        if fact.status == ApprovalFactStatus::Approved
            && fact.resolution_reason == FULL_ACCESS_AUTO_APPROVED
            && !self.full_access_fact_is_current(&fact)
        {
            return Err("APPROVAL_POLICY_CHANGED: 完全放行已撤销或到期，未执行的操作需按标准重新判断".into());
        }
        Ok(())
    }

    /// Workflow approvals use a stable, run-scoped ID so every local surface
    /// observes and resolves the same durable request.
    ///
    /// Standard keeps R3+ workflow steps in the local review queue. Effective
    /// full access resolves them through the same durable policy facts as
    /// capability approvals, including work that is already pending.
    pub fn request_workflow_approval_with_cancel<F>(
        &self,
        approval_id: &str,
        capability_id: &str,
        risk_level: &str,
        title: String,
        description: String,
        mut is_canceled: F,
    ) -> Result<Option<bool>, String>
    where
        F: FnMut() -> Result<bool, String>,
    {
        let approval_id = approval_id.trim();
        if approval_id.is_empty() || approval_id.len() > 512 {
            return Err("Workflow 审批 ID 不能为空且长度不能超过 512 个字符".to_string());
        }
        let capability_id = capability_id.trim();
        if capability_id.is_empty() || capability_id.len() > 240 {
            return Err("Capability ID 不能为空且长度不能超过 240 个字符".to_string());
        }
        let risk_level = risk_level.trim().to_ascii_uppercase();

        if let Some(fact) = self.latest_fact(approval_id)? {
            match fact.status {
                ApprovalFactStatus::Approved
                    if fact.resolution_reason != FULL_ACCESS_AUTO_APPROVED
                        || self.full_access_fact_is_current(&fact) =>
                {
                    return Ok(Some(true));
                }
                ApprovalFactStatus::Approved => {}
                ApprovalFactStatus::Rejected => return Ok(Some(false)),
                ApprovalFactStatus::Pending => {
                    let agent_home = self
                        .facts_path
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new("."));
                    if approval_owner_is_alive(agent_home, &fact.owner_instance_id) {
                        return self.wait_for_existing_decision_with_cancel(
                            approval_id,
                            &title,
                            &mut is_canceled,
                        );
                    }
                    let _ = self.resolve_fact(
                        approval_id,
                        ApprovalFactStatus::Interrupted,
                        "agent_restarted",
                    );
                }
                ApprovalFactStatus::Expired | ApprovalFactStatus::Interrupted => {}
            }
        }

        self.request_with_policy_cancel_using_id(
            Some(approval_id),
            Some(0),
            capability_id,
            ApprovalMode::Manual,
            true,
            false,
            Some(&risk_level),
            title,
            description,
            &mut is_canceled,
        )
    }

    fn request_with_policy(
        &self,
        request_key: &str,
        default_mode: ApprovalMode,
        manual_only: bool,
        risk_level: Option<&str>,
        title: String,
        description: String,
    ) -> Result<bool, String> {
        match self.request_with_policy_cancel(
            request_key,
            default_mode,
            manual_only,
            risk_level,
            title,
            description,
            &mut || Ok(false),
        )? {
            Some(approved) => Ok(approved),
            None => Err("审批已取消".to_string()),
        }
    }

    fn request_with_policy_cancel(
        &self,
        request_key: &str,
        default_mode: ApprovalMode,
        manual_only: bool,
        risk_level: Option<&str>,
        title: String,
        description: String,
        is_canceled: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<Option<bool>, String> {
        self.request_with_policy_cancel_using_id(
            None,
            None,
            request_key,
            default_mode,
            manual_only,
            false,
            risk_level,
            title,
            description,
            is_canceled,
        )
    }

    fn request_with_policy_cancel_using_id(
        &self,
        request_id: Option<&str>,
        timeout_override: Option<u64>,
        request_key: &str,
        default_mode: ApprovalMode,
        manual_only: bool,
        force_manual: bool,
        risk_level: Option<&str>,
        title: String,
        description: String,
        is_canceled: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<Option<bool>, String> {
        if title.len() > 512 {
            return Err("审批标题长度不能超过 512 字节".to_string());
        }
        if description.len() > MAX_APPROVAL_TEXT_BYTES {
            return Err(format!(
                "审批说明长度不能超过 {MAX_APPROVAL_TEXT_BYTES} 字节"
            ));
        }
        if is_canceled()? {
            return Ok(None);
        }
        let configured = self.get_mode_for_key_with_source(
            request_key,
            default_mode,
            manual_only,
            risk_level,
            false,
        );
        // Standard policy does not let legacy rules skip this review.
        // Effective full access is the only profile-wide automatic decision.
        let (mode, full_access_grant_id) = if force_manual
            && configured.1.is_none()
            && !matches!(&configured.0, ApprovalMode::AutoDeny)
        {
            (ApprovalMode::Manual, None)
        } else {
            configured
        };

        match mode {
            ApprovalMode::AutoApprove => {
                let full_access_profile_auto_approved = full_access_grant_id.is_some();
                let resolution_reason = if full_access_profile_auto_approved {
                    "full_access_profile_auto_approved"
                } else {
                    "standard_policy_auto_approved"
                };
                let id = request_id.map(str::to_string).unwrap_or_else(generate_id);
                self.record_immediate_fact(
                    &id,
                    request_key,
                    &title,
                    &description,
                    ApprovalFactStatus::Approved,
                    resolution_reason,
                    full_access_grant_id,
                )?;
                self.ensure_full_access_decision_current(&id)?;
                let log_message = if full_access_profile_auto_approved {
                    format!("完全放行自动批准: {title}")
                } else {
                    format!("自动批准: {title}")
                };
                self.add_log("info", &log_message);
                return Ok(Some(true));
            }
            ApprovalMode::AutoDeny => {
                let id = request_id.map(str::to_string).unwrap_or_else(generate_id);
                self.record_immediate_fact(
                    &id,
                    request_key,
                    &title,
                    &description,
                    ApprovalFactStatus::Rejected,
                    "standard_policy_auto_denied",
                    None,
                )?;
                self.add_log("warn", &format!("自动拒绝: {title}"));
                return Ok(Some(false));
            }
            ApprovalMode::Manual => {}
        }

        let timeout = self.get_settings().timeout_seconds;
        let timeout = timeout_override.unwrap_or(timeout);

        let id = request_id.map(str::to_string).unwrap_or_else(generate_id);
        let (tx, rx) = mpsc::channel();

        let request = ApprovalRequest {
            id: id.clone(),
            request_type: request_key.to_string(),
            title: title.clone(),
            description: description.clone(),
            timeout_seconds: timeout,
            remaining_seconds: timeout,
            created_at: now_string(),
            created_at_unix: unix_now(),
        };

        self.append_pending_fact(&request)?;

        let pending = PendingApproval {
            request: request.clone(),
            respond_tx: tx,
            created: Instant::now(),
            timeout_seconds: timeout,
        };

        let mut list = self
            .pending
            .lock()
            .map_err(|_| "审批队列锁已损坏".to_string())?;
        list.retain(|item| {
            item.timeout_seconds == 0 || item.created.elapsed().as_secs() < item.timeout_seconds
        });
        if list.len() >= MAX_PENDING_APPROVALS {
            drop(list);
            let _ = self.resolve_fact(
                &request.id,
                ApprovalFactStatus::Rejected,
                "approval_queue_full",
            );
            self.add_log("warn", "审批队列已满，新的请求已拒绝");
            return Err("审批队列已满，请稍后重试".to_string());
        }
        list.push(pending);
        drop(list);

        let timeout_label = if timeout == 0 {
            "等待人工决定".to_string()
        } else {
            format!("超时 {timeout}s")
        };
        self.add_log("info", &format!("等待审批: {title} ({timeout_label})"));

        // 推送到已配置的外部通道（钉钉/飞书等）。
        //
        // 必须在独立线程里做并立刻返回：投递是网络操作，最多等 8 秒；
        // 放在这里同步调会把审批线程堵住，而通知失败绝不该影响审批本身。
        spawn_notification(
            id.clone(),
            title.clone(),
            description.clone(),
            risk_level.unwrap_or_default().to_string(),
        );

        let decision = self.wait_for_decision_with_cancel(&id, &title, timeout, rx, is_canceled)?;
        if decision == Some(true) {
            self.ensure_full_access_decision_current(&id)?;
        }
        Ok(decision)
    }

    pub fn respond(&self, id: &str, approved: bool) -> Result<(), String> {
        if !self.resolve_fact(
            id,
            if approved {
                ApprovalFactStatus::Approved
            } else {
                ApprovalFactStatus::Rejected
            },
            if approved {
                "user_approved"
            } else {
                "user_rejected"
            },
        )? {
            return Err(format!("审批请求已处理或不存在: {id}"));
        }
        let mut list = self.pending.lock().map_err(|e| e.to_string())?;
        if let Some(index) = list.iter().position(|p| p.request.id == id) {
            let approval = list.remove(index);
            if approval.respond_tx.send(approved).is_err() {
                drop(list);
                let _ = self.interrupt_resolved_fact(id, "approval_channel_disconnected");
                return Err("审批调用已经中断，操作未执行".to_string());
            }
            return Ok(());
        }
        // A request owned by another process has no in-memory sender here. Its
        // caller observes the durable decision while polling the fact store.
        Ok(())
    }

    pub fn interrupt(&self, id: &str, reason: &str) -> Result<bool, String> {
        let interrupted = self.resolve_fact(id, ApprovalFactStatus::Interrupted, reason.trim())?;
        let mut list = self.pending.lock().map_err(|error| error.to_string())?;
        if let Some(index) = list.iter().position(|pending| pending.request.id == id) {
            let pending = list.remove(index);
            let _ = pending.respond_tx.send(false);
        }
        Ok(interrupted)
    }

    pub fn list_pending(&self) -> Vec<ApprovalRequest> {
        if let Err(error) = self.reconcile_full_access_pending() {
            self.add_log("error", &format!("完全放行待审同步失败: {error}"));
        }
        let mut result = Vec::new();
        let mut expired_ids = Vec::new();
        if let Ok(mut list) = self.pending.lock() {
            list.retain(|pending| {
                let active = pending.timeout_seconds == 0
                    || pending.created.elapsed().as_secs() < pending.timeout_seconds;
                if !active {
                    expired_ids.push(pending.request.id.clone());
                }
                active
            });
            result = list
                .iter()
                .map(|pending| {
                    let mut request = pending.request.clone();
                    request.remaining_seconds = if pending.timeout_seconds == 0 {
                        0
                    } else {
                        pending
                            .timeout_seconds
                            .saturating_sub(pending.created.elapsed().as_secs())
                    };
                    request
                })
                .collect();
        }
        for id in expired_ids {
            if let Err(error) =
                self.resolve_fact(&id, ApprovalFactStatus::Expired, "approval_timeout")
            {
                self.add_log("error", &format!("审批过期事实保存失败: {error}"));
            }
        }
        let mut known = result
            .iter()
            .map(|request| request.id.clone())
            .collect::<HashSet<_>>();
        let now = unix_now();
        let facts = self.load_latest_facts().unwrap_or_default();
        let pending_ids: HashSet<_> = facts
            .iter()
            .filter(|fact| fact.status == ApprovalFactStatus::Pending)
            .map(|fact| fact.id.as_str())
            .collect();
        result.retain(|request| pending_ids.contains(request.id.as_str()));
        for fact in facts {
            if fact.status != ApprovalFactStatus::Pending || known.contains(&fact.id) {
                continue;
            }
            let agent_home = self
                .facts_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            if !approval_owner_is_alive(agent_home, &fact.owner_instance_id) {
                let _ = self.resolve_fact(
                    &fact.id,
                    ApprovalFactStatus::Interrupted,
                    "owner_process_exited",
                );
                continue;
            }
            if fact.expires_at_unix != 0 && fact.expires_at_unix <= now {
                let _ =
                    self.resolve_fact(&fact.id, ApprovalFactStatus::Expired, "approval_timeout");
                continue;
            }
            let timeout_seconds = if fact.expires_at_unix == 0 {
                0
            } else {
                fact.expires_at_unix.saturating_sub(fact.created_at_unix)
            };
            known.insert(fact.id.clone());
            result.push(ApprovalRequest {
                id: fact.id,
                request_type: fact.request_type,
                title: fact.title,
                description: fact.description,
                timeout_seconds,
                remaining_seconds: if timeout_seconds == 0 {
                    0
                } else {
                    fact.expires_at_unix.saturating_sub(now)
                },
                created_at: format_unix_time(fact.created_at_unix),
                created_at_unix: fact.created_at_unix,
            });
        }
        result.sort_by_key(|request| request.created_at_unix);
        result
    }

    pub fn list_recent_facts(&self) -> Vec<ApprovalFact> {
        if let Err(error) = self.reconcile_full_access_pending() {
            self.add_log("error", &format!("完全放行待审同步失败: {error}"));
        }
        self.load_latest_facts()
            .unwrap_or_default()
            .into_iter()
            .rev()
            .take(500)
            .collect()
    }

    /// The file is the authority shared by desktop, MCP and workers. Never
    /// reuse a cached grant: revocation must take effect on the next request.
    /// Mutations hold this same lock until the atomic write completes, so an
    /// unrelated update cannot restore another process's stale permissions.
    fn lock_settings(
        &self,
    ) -> Result<(crate::store::atomic_file::AtomicFileLock, ApprovalSettings), String> {
        let lock = crate::store::atomic_file::lock(&self.settings_path)
            .map_err(|error| format!("锁定审批设置失败: {error}"))?;
        let mut settings = match fs::read(&self.settings_path) {
            Ok(content) => serde_json::from_slice::<ApprovalSettings>(&content)
                .map_err(|error| format!("读取审批设置失败: {error}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ApprovalSettings::default()
            }
            Err(error) => return Err(format!("读取审批设置失败: {error}")),
        };
        if settings.schema_version > 2 {
            return Err(format!(
                "审批设置版本 {} 高于当前支持版本 2；已按标准策略拒绝读取且未改写原文件",
                settings.schema_version
            ));
        }
        if settings.schema_version != 2
            || !settings.rules.is_empty()
            || !matches!(settings.profile.as_str(), "standard" | "full_access")
        {
            let archive = self
                .settings_path
                .with_file_name("approval-settings.legacy-v1.json");
            if self.settings_path.exists() && !archive.exists() {
                crate::store::atomic_file::atomic_write(
                    &archive,
                    &fs::read(&self.settings_path).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
            }
            if settings.profile != "full_access" || !settings.risk_acknowledgement_valid(unix_now())
            {
                settings.profile = "standard".into();
                settings.risk_acknowledged_at = 0;
                settings.full_access_grant_id = None;
                settings.risk_acknowledged_duration_seconds = 0;
            }
            settings.schema_version = 2;
            settings.rules.clear();
            persist_settings_locked(&self.settings_path, &settings)?;
        }
        Ok((lock, settings))
    }

    pub fn get_settings(&self) -> ApprovalSettings {
        self.lock_settings()
            .map(|(_, settings)| settings)
            .unwrap_or_default()
    }

    pub fn effective_mode_for_risk(&self, risk_level: &str) -> ApprovalMode {
        let risk_level = risk_level.trim().to_ascii_uppercase();
        let manual_only = super::policy::risk_rank(&risk_level) >= super::policy::risk_rank("R3");
        self.get_mode_for_key(
            "approval.settings.summary",
            ApprovalMode::Manual,
            manual_only,
            Some(&risk_level),
        )
    }

    /// Bind the local approval posture to the Dashboard user and Agent that
    /// confirmed it. A changed identity invalidates risk acknowledgement and
    /// returns the local profile to standard until the new user chooses again.
    pub fn bind_identity(&self, user_id: &str, agent_id: &str) -> Result<bool, String> {
        let user_id = user_id.trim();
        let agent_id = agent_id.trim();
        if user_id.is_empty() || agent_id.is_empty() {
            return Err("审批身份绑定需要 Dashboard 用户和 Agent 标识".to_string());
        }
        let (_file_lock, mut settings) = self.lock_settings()?;
        if settings.owner_user_id == user_id && settings.agent_id == agent_id {
            return Ok(false);
        }
        // An empty binding is the normal state after logout, independent-mode
        // startup, or a transient authorization recovery. It does not prove
        // that another user is taking over this Agent, so keep the locally
        // confirmed posture when the same user binds again. Only a switch
        // between two concrete identities invalidates elevated approval.
        let (previous_user_id, previous_agent_id) =
            if !settings.owner_user_id.trim().is_empty() && !settings.agent_id.trim().is_empty() {
                (settings.owner_user_id.as_str(), settings.agent_id.as_str())
            } else {
                (
                    settings.last_bound_user_id.as_str(),
                    settings.last_bound_agent_id.as_str(),
                )
            };
        let had_previous_identity =
            !previous_user_id.trim().is_empty() && !previous_agent_id.trim().is_empty();
        let identity_changed =
            had_previous_identity && (previous_user_id != user_id || previous_agent_id != agent_id);
        settings.owner_user_id = user_id.to_string();
        settings.agent_id = agent_id.to_string();
        settings.last_bound_user_id = user_id.to_string();
        settings.last_bound_agent_id = agent_id.to_string();
        settings.binding_updated_at = unix_now();
        if identity_changed {
            settings.risk_acknowledged_at = 0;
            settings.full_access_grant_id = None;
            settings.risk_acknowledged_duration_seconds = 0;
            reset_identity_sensitive_rules(&mut settings);
            settings.profile = "standard".to_string();
        }
        persist_settings_locked(&self.settings_path, &settings)?;
        drop(settings);
        let message = if identity_changed {
            format!(
                "审批身份已切换为 Dashboard 用户 {user_id} / Agent {agent_id}；完全放行已撤销并回到标准"
            )
        } else {
            format!(
                "审批身份已绑定为 Dashboard 用户 {user_id} / Agent {agent_id}；保留本机审批档位"
            )
        };
        self.add_log("warn", &message);
        Ok(true)
    }

    /// Remove the Dashboard binding when the workbench authorization is
    /// revoked, expires, or the Agent leaves connected mode.
    ///
    /// The local approval posture deliberately survives: the Agent must stay
    /// fully usable without the workbench, and silently downgrading would turn
    /// an explicit 完全放行 / 完全信任 choice back into approval popups. Only
    /// identity-scoped grant rules are tied to the account.
    pub fn clear_identity(&self) -> Result<bool, String> {
        let (_file_lock, mut settings) = self.lock_settings()?;
        if settings.owner_user_id.is_empty() && settings.agent_id.is_empty() {
            return Ok(false);
        }
        if !settings.owner_user_id.trim().is_empty() && !settings.agent_id.trim().is_empty() {
            settings.last_bound_user_id = settings.owner_user_id.clone();
            settings.last_bound_agent_id = settings.agent_id.clone();
        }
        settings.owner_user_id.clear();
        settings.agent_id.clear();
        settings.binding_updated_at = unix_now();
        // Local posture (profile + risk acknowledgement) is intentionally kept.
        reset_identity_sensitive_rules(&mut settings);
        persist_settings_locked(&self.settings_path, &settings)?;
        drop(settings);
        self.add_log(
            "info",
            "工作台账号已解除绑定；本机审批档位保持不变，只收回账号级授权规则",
        );
        Ok(true)
    }

    pub fn should_show_popup(&self) -> bool {
        self.get_settings().notification_mode == "popup"
    }

    pub fn update_profile(&self, profile: &str, confirmed: bool) -> Result<(), String> {
        self.update_profile_with_duration(profile, confirmed, None)
    }

    pub fn update_profile_with_duration(
        &self,
        profile: &str,
        confirmed: bool,
        duration_seconds: Option<u64>,
    ) -> Result<(), String> {
        let profile = profile.trim();
        if !matches!(profile, "standard" | "full_access") {
            return Err(format!("不支持的审批档位: {profile}"));
        }
        if profile == "full_access" && !confirmed {
            return Err("启用完全放行必须记录明确授权".to_string());
        }
        let duration = duration_seconds.unwrap_or(3600);
        if profile == "full_access" && !matches!(duration, 0 | 3_600 | 10_800 | 86_400) {
            return Err("风险授权有效期仅支持 1 小时、3 小时、1 天或永久".to_string());
        }
        let (_file_lock, mut settings) = self.lock_settings()?;
        settings.profile = profile.to_string();
        settings.full_access_grant_id =
            (profile == "full_access").then(|| format!("{:032x}", rand::random::<u128>()));
        settings.risk_acknowledged_at = if profile == "full_access" && confirmed {
            unix_now()
        } else {
            0
        };
        settings.risk_acknowledged_duration_seconds = if profile == "full_access" && confirmed {
            duration
        } else {
            0
        };
        persist_settings_locked(&self.settings_path, &settings)?;
        drop(_file_lock);
        self.reconcile_full_access_pending()?;
        Ok(())
    }

    pub fn update_notification_mode(&self, mode: &str) -> Result<(), String> {
        let mode = mode.trim();
        if !matches!(mode, "popup" | "tray" | "inbox") {
            return Err(format!("不支持的审批提醒方式: {mode}"));
        }
        let (_file_lock, mut settings) = self.lock_settings()?;
        settings.notification_mode = mode.to_string();
        persist_settings_locked(&self.settings_path, &settings)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn update_rule(&self, key: &str, mode: &str) -> Result<(), String> {
        // Test-only legacy fixture writer. It writes the old shape directly so
        // the next public read exercises migration and proves old rules do not
        // participate in current decisions.
        if key.is_empty() || key.len() > 240 || !matches!(mode, "inherit" | "manual" | "auto_approve" | "auto_deny") {
            return Err("invalid legacy approval rule fixture".into());
        }
        let mut settings = fs::read(&self.settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ApprovalSettings>(&bytes).ok())
            .unwrap_or_default();
        settings.schema_version = 1;
        if mode == "inherit" {
            settings.rules.remove(key);
        } else {
            settings.rules.insert(key.into(), mode.into());
        }
        crate::store::atomic_file::atomic_write(
            &self.settings_path,
            &serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }

    pub fn update_timeout(&self, seconds: u64) -> Result<(), String> {
        if !(1..=86_400).contains(&seconds) {
            return Err("审批超时必须在 1 秒到 24 小时之间".to_string());
        }
        let (_file_lock, mut settings) = self.lock_settings()?;
        settings.timeout_seconds = seconds;
        persist_settings_locked(&self.settings_path, &settings)?;
        Ok(())
    }

    pub fn get_logs(&self) -> Vec<LogEntry> {
        self.log_entries
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    pub fn add_log(&self, level: &str, message: &str) {
        let entry = LogEntry {
            time: now_string(),
            timestamp: unix_now(),
            level: level.to_string(),
            message: redact_message(message),
        };
        if let Ok(mut logs) = self.log_entries.lock() {
            persist_log_entry(&self.log_path, &entry);
            logs.push(entry);
            if logs.len() > 500 {
                logs.drain(0..200);
            }
        }
    }

    fn get_mode_for_key(
        &self,
        request_key: &str,
        default_mode: ApprovalMode,
        manual_only: bool,
        risk_level: Option<&str>,
    ) -> ApprovalMode {
        self.get_mode_for_key_with_source(request_key, default_mode, manual_only, risk_level, false)
            .0
    }

    /// Returns the resolved mode and the effective full-access grant, if any.
    /// Restricted callers still honor manual and deny rules, and require an
    /// effective full-access profile for automatic approval.
    fn get_mode_for_key_with_source(
        &self,
        request_key: &str,
        default_mode: ApprovalMode,
        manual_only: bool,
        risk_level: Option<&str>,
        full_access_only: bool,
    ) -> (ApprovalMode, Option<String>) {
        if let Ok((_file_lock, settings)) = self.lock_settings() {
            // A different workbench account must never inherit the previous
            // account's posture, so the persisted OAuth identity is re-read on
            // every invocation and background workers fail closed even before
            // the UI refreshes its identity status. A *missing* or expired
            // authorization is not an account switch: the Agent is designed to
            // stay fully usable without the workbench, so the local posture
            // keeps applying there.
            if !self.settings_identity_matches(&settings) {
                return (ApprovalMode::Manual, None);
            }
            if settings.profile == "full_access" && settings.risk_acknowledgement_valid(unix_now())
            {
                return (
                    ApprovalMode::AutoApprove,
                    Some(Self::full_access_grant_id(&settings)),
                );
            }
            // Creating an exact scope still creates its own durable pending
            // subject review below; the capability envelope is not a second
            // equivalent review. Revocation only removes authority and is
            // always available to a trusted host.
            if matches!(request_key, "approval.scope.request" | "approval.scope.revoke") {
                return (ApprovalMode::AutoApprove, None);
            }
            if full_access_only || manual_only {
                return (ApprovalMode::Manual, None);
            }
            if risk_level.is_some_and(|risk| super::policy::risk_rank(risk) <= 1) {
                return (ApprovalMode::AutoApprove, None);
            }
            (default_mode, None)
        } else {
            (ApprovalMode::Manual, None)
        }
    }

    fn settings_identity_matches(&self, settings: &ApprovalSettings) -> bool {
        if !settings.owner_user_id.is_empty() || !settings.agent_id.is_empty() {
            if let Some((agent_id, user_id)) =
                crate::api::oauth::persisted_authorization_identity(&self.identity_path)
            {
                return agent_id == settings.agent_id && user_id == settings.owner_user_id;
            }
        }
        true
    }

    pub(crate) fn is_full_access(&self) -> bool {
        self.effective_full_access_grant_id().is_some()
    }

    fn full_access_fact_is_current(&self, fact: &ApprovalFact) -> bool {
        fact.full_access_grant_id.is_some()
            && fact.full_access_grant_id == self.effective_full_access_grant_id()
    }

    fn full_access_grant_id(settings: &ApprovalSettings) -> String {
        settings
            .full_access_grant_id
            .clone()
            .unwrap_or_else(|| format!("legacy:{}", settings.risk_acknowledged_at))
    }

    fn effective_full_access_grant_id(&self) -> Option<String> {
        self.get_mode_for_key_with_source(
            "approval.full_access",
            ApprovalMode::Manual,
            true,
            None,
            true,
        )
        .1
    }

    /// Re-evaluate live pending requests when the global grant changes, also
    /// across processes. Never rewrite a rejection, cancellation or expiry.
    /// Holding settings through the fact write serializes this with revocation.
    fn reconcile_full_access_pending(&self) -> Result<(), String> {
        let (_settings_lock, settings) = self.lock_settings()?;
        let now = unix_now();
        if settings.profile != "full_access"
            || !settings.risk_acknowledgement_valid(now)
            || !self.settings_identity_matches(&settings)
        {
            return Ok(());
        }
        let _facts_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        // An unreadable primary must not resurrect a pending backup request.
        let mut facts = load_subject_facts(&self.facts_path)?;
        let agent_home = self
            .facts_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut approved = Vec::new();
        let grant_id = Self::full_access_grant_id(&settings);
        for fact in &mut facts {
            if fact.status != ApprovalFactStatus::Pending
                || (fact.expires_at_unix != 0 && fact.expires_at_unix <= now)
                || !approval_owner_is_alive(agent_home, &fact.owner_instance_id)
            {
                continue;
            }
            if let Some(subject) = &fact.subject {
                use sha2::{Digest, Sha256};
                validate_approval_subject(subject)?;
                let expected_key = match subject.kind.as_str() {
                    CHANNEL_ACTION_SUBJECT => CHANNEL_ACTION_SUBJECT,
                    "local.operation.scope" => "local.operation.scope",
                    _ => SCHEDULE_APPROVAL_KEY,
                };
                let expected_id = format!(
                    "subject:{:x}",
                    Sha256::digest(serde_json::to_vec(subject).map_err(|e| e.to_string())?)
                );
                if fact.schema_version < 2
                    || fact.request_type != expected_key
                    || fact.id != expected_id
                {
                    return Err("待审合同绑定不匹配，不能自动批准".into());
                }
            }
            fact.status = ApprovalFactStatus::Approved;
            fact.resolved_at_unix = now;
            fact.resolution_reason = FULL_ACCESS_AUTO_APPROVED.into();
            fact.full_access_grant_id = Some(grant_id.clone());
            approved.push(fact.title.clone());
        }
        if !approved.is_empty() {
            persist_facts_locked(&self.facts_path, &facts)?;
            if let Ok(mut cached) = self.facts.lock() {
                *cached = facts;
            }
        }
        drop(_facts_lock);
        drop(_settings_lock);
        for title in approved {
            self.add_log("info", &format!("完全放行自动批准待审请求: {title}"));
        }
        Ok(())
    }

    fn append_pending_fact(&self, request: &ApprovalRequest) -> Result<(), String> {
        let _file_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let mut facts = load_persisted_facts(&self.facts_path);
        facts.push(ApprovalFact {
            schema_version: 1,
            id: request.id.clone(),
            request_type: request.request_type.clone(),
            title: request.title.clone(),
            description: request.description.clone(),
            status: ApprovalFactStatus::Pending,
            created_at_unix: request.created_at_unix,
            expires_at_unix: if request.timeout_seconds == 0 {
                0
            } else {
                request
                    .created_at_unix
                    .saturating_add(request.timeout_seconds)
            },
            resolved_at_unix: 0,
            resolution_reason: String::new(),
            full_access_grant_id: None,
            owner_instance_id: self.instance_id.clone(),
            subject: None,
        });
        retain_recent_and_bound_facts(&mut facts);
        persist_facts_locked(&self.facts_path, &facts)?;
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts;
        }
        Ok(())
    }

    fn record_immediate_fact(
        &self,
        id: &str,
        request_type: &str,
        title: &str,
        description: &str,
        status: ApprovalFactStatus,
        reason: &str,
        full_access_grant_id: Option<String>,
    ) -> Result<(), String> {
        let _file_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let mut facts = load_persisted_facts(&self.facts_path);
        let now = unix_now();
        facts.push(ApprovalFact {
            schema_version: 1,
            id: id.to_string(),
            request_type: request_type.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            status,
            created_at_unix: now,
            expires_at_unix: now,
            resolved_at_unix: now,
            resolution_reason: reason.to_string(),
            full_access_grant_id,
            owner_instance_id: self.instance_id.clone(),
            subject: None,
        });
        retain_recent_and_bound_facts(&mut facts);
        persist_facts_locked(&self.facts_path, &facts)?;
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts;
        }
        Ok(())
    }

    fn resolve_fact(
        &self,
        id: &str,
        status: ApprovalFactStatus,
        reason: &str,
    ) -> Result<bool, String> {
        let _file_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let mut facts = load_persisted_facts(&self.facts_path);
        let Some(index) = facts.iter().rposition(|fact| fact.id == id) else {
            return Ok(false);
        };
        if facts[index].status != ApprovalFactStatus::Pending {
            return Ok(false);
        }
        let previous = facts[index].clone();
        facts[index].status = status;
        facts[index].resolved_at_unix = unix_now();
        facts[index].resolution_reason = reason.to_string();
        if let Err(error) = persist_facts_locked(&self.facts_path, &facts) {
            facts[index] = previous;
            return Err(error);
        }
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts;
        }
        Ok(true)
    }

    fn interrupt_resolved_fact(&self, id: &str, reason: &str) -> Result<bool, String> {
        let _file_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let mut facts = load_persisted_facts(&self.facts_path);
        let Some(index) = facts.iter().rposition(|fact| fact.id == id) else {
            return Ok(false);
        };
        if facts[index].status == ApprovalFactStatus::Interrupted {
            return Ok(false);
        }
        facts[index].status = ApprovalFactStatus::Interrupted;
        facts[index].resolved_at_unix = unix_now();
        facts[index].resolution_reason = reason.to_string();
        persist_facts_locked(&self.facts_path, &facts)?;
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts;
        }
        Ok(true)
    }

    fn load_latest_facts(&self) -> Result<Vec<ApprovalFact>, String> {
        // Windows can reject the atomic replacement while a reader holds the
        // destination open, even if the handle allows delete sharing. Use
        // the writers' sidecar lock for both the primary and backup read.
        let _file_lock = crate::store::atomic_file::lock(&self.facts_path)
            .map_err(|error| format!("锁定审批事实失败: {error}"))?;
        let facts = load_persisted_facts(&self.facts_path);
        if let Ok(mut cached) = self.facts.lock() {
            *cached = facts.clone();
        }
        Ok(facts)
    }

    fn latest_fact(&self, id: &str) -> Result<Option<ApprovalFact>, String> {
        Ok(self
            .load_latest_facts()?
            .into_iter()
            .rev()
            .find(|fact| fact.id == id))
    }

    fn wait_for_existing_decision_with_cancel(
        &self,
        id: &str,
        title: &str,
        is_canceled: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<Option<bool>, String> {
        loop {
            match is_canceled() {
                Ok(true) => return Ok(None),
                Ok(false) => {}
                Err(error) => return Err(error),
            }
            self.reconcile_full_access_pending()?;
            if let Some(fact) = self.latest_fact(id)? {
                match fact.status {
                    ApprovalFactStatus::Approved => {
                        self.ensure_full_access_decision_current(id)?;
                        self.add_log("info", &format!("审批结果: {title} → 批准"));
                        return Ok(Some(true));
                    }
                    ApprovalFactStatus::Rejected
                    | ApprovalFactStatus::Expired
                    | ApprovalFactStatus::Interrupted => {
                        self.add_log("warn", &format!("审批结果: {title} → 拒绝"));
                        return Ok(Some(false));
                    }
                    ApprovalFactStatus::Pending => {}
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn wait_for_decision_with_cancel(
        &self,
        id: &str,
        title: &str,
        timeout: u64,
        rx: mpsc::Receiver<bool>,
        is_canceled: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<Option<bool>, String> {
        let started = Instant::now();
        let mut last_fact_poll = Instant::now();
        loop {
            match is_canceled() {
                Ok(true) => {
                    self.remove_pending(id);
                    let _ =
                        self.resolve_fact(id, ApprovalFactStatus::Interrupted, "owner_canceled");
                    self.add_log("warn", &format!("审批取消: {title}"));
                    return Ok(None);
                }
                Ok(false) => {}
                Err(error) => {
                    self.remove_pending(id);
                    let _ = self.resolve_fact(
                        id,
                        ApprovalFactStatus::Interrupted,
                        "cancel_check_failed",
                    );
                    return Err(error);
                }
            }
            let elapsed = started.elapsed().as_secs();
            if timeout != 0 && elapsed >= timeout {
                self.remove_pending(id);
                let _ = self.resolve_fact(id, ApprovalFactStatus::Expired, "approval_timeout");
                self.add_log("warn", &format!("审批超时: {title} → 自动拒绝"));
                return Ok(Some(false));
            }
            let wait = if timeout == 0 {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(timeout.saturating_sub(elapsed)).min(Duration::from_millis(250))
            };
            match rx.recv_timeout(wait) {
                Ok(approved) => {
                    self.remove_pending(id);
                    self.add_log(
                        "info",
                        &format!(
                            "审批结果: {} → {}",
                            title,
                            if approved { "批准" } else { "拒绝" }
                        ),
                    );
                    return Ok(Some(approved));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.remove_pending(id);
                    let _ = self.resolve_fact(
                        id,
                        ApprovalFactStatus::Interrupted,
                        "approval_channel_disconnected",
                    );
                    return Err("审批通道断开".to_string());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if last_fact_poll.elapsed() < APPROVAL_FACT_POLL_INTERVAL {
                continue;
            }
            last_fact_poll = Instant::now();
            if let Err(error) = self.reconcile_full_access_pending() {
                self.remove_pending(id);
                let _ = self.resolve_fact(
                    id,
                    ApprovalFactStatus::Interrupted,
                    "approval_policy_read_failed",
                );
                return Err(error);
            }
            let fact = match self.latest_fact(id) {
                Ok(fact) => fact,
                Err(error) => {
                    self.remove_pending(id);
                    let _ = self.resolve_fact(
                        id,
                        ApprovalFactStatus::Interrupted,
                        "approval_fact_read_failed",
                    );
                    return Err(error);
                }
            };
            if let Some(fact) = fact {
                match fact.status {
                    ApprovalFactStatus::Approved => {
                        self.remove_pending(id);
                        self.add_log("info", &format!("审批结果: {title} → 批准"));
                        return Ok(Some(true));
                    }
                    ApprovalFactStatus::Rejected
                    | ApprovalFactStatus::Expired
                    | ApprovalFactStatus::Interrupted => {
                        self.remove_pending(id);
                        self.add_log("warn", &format!("审批结果: {title} → 拒绝"));
                        return Ok(Some(false));
                    }
                    ApprovalFactStatus::Pending => {}
                }
            }
        }
    }

    fn remove_pending(&self, id: &str) {
        if let Ok(mut list) = self.pending.lock() {
            list.retain(|p| p.request.id != id);
        }
    }
}

fn authorization_identity_path(agent_home: &std::path::Path) -> PathBuf {
    let data_path = agent_home
        .join("data")
        .join("agent-user-authorization.json");
    if data_path.is_file() {
        return data_path;
    }
    let legacy_path = agent_home.join("agent-user-authorization.json");
    if legacy_path.is_file() {
        return legacy_path;
    }
    data_path
}

fn load_persisted_logs(path: &std::path::Path) -> Vec<LogEntry> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries = content
        .lines()
        .filter_map(|line| serde_json::from_str::<LogEntry>(line).ok())
        .collect::<Vec<_>>();
    if entries.len() > 500 {
        entries.drain(0..entries.len() - 500);
    }
    entries
}

fn load_persisted_facts(path: &std::path::Path) -> Vec<ApprovalFact> {
    let read = |candidate: &std::path::Path| {
        fs::read(candidate)
            .ok()
            .and_then(|content| serde_json::from_slice::<Vec<ApprovalFact>>(&content).ok())
    };
    read(path)
        .or_else(|| read(&crate::store::atomic_file::backup_path(path)))
        .unwrap_or_default()
}

fn validate_approval_subject(subject: &ApprovalSubject) -> Result<(), String> {
    if !matches!(
        subject.kind.as_str(),
        "schedule.mission.authorization"
            | "schedule.mission.continuation"
            | "channel.receiver.scope"
            | "channel.workflow.rule"
            | CHANNEL_ACTION_SUBJECT
            | "local.operation.scope"
    ) || subject.id.is_empty()
        || subject.id.len() > 160
        || !subject
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        || subject.revision == 0
        || subject.sha256.len() != 64
        || !subject
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("定时授权合同需要有效的标识、版本及 SHA-256".into());
    }
    Ok(())
}

/// Grants must not resurrect a stale backup after corruption or deletion.
fn load_subject_facts(path: &std::path::Path) -> Result<Vec<ApprovalFact>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("审批事实已损坏，定时授权保持停用: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("无法读取审批事实，定时授权保持停用: {error}")),
    }
}

fn retain_recent_and_bound_facts(facts: &mut Vec<ApprovalFact>) {
    let mut discard = facts
        .iter()
        .filter(|fact| fact.subject.is_none())
        .count()
        .saturating_sub(1000);
    facts.retain(|fact| {
        if discard > 0 && fact.subject.is_none() {
            discard -= 1;
            false
        } else {
            true
        }
    });
}

fn recover_abandoned_facts(
    agent_home: &std::path::Path,
    path: &std::path::Path,
) -> Result<(Vec<ApprovalFact>, usize), String> {
    let _lock = crate::store::atomic_file::lock(path)
        .map_err(|error| format!("锁定审批事实失败: {error}"))?;
    let mut facts = load_persisted_facts(path);
    let interrupted_at = unix_now();
    let mut interrupted = 0usize;
    for fact in &mut facts {
        if fact.status == ApprovalFactStatus::Pending
            && !approval_owner_is_alive(agent_home, &fact.owner_instance_id)
        {
            fact.status = ApprovalFactStatus::Interrupted;
            fact.resolved_at_unix = interrupted_at;
            fact.resolution_reason = "agent_restarted".to_string();
            interrupted += 1;
        }
    }
    if interrupted > 0 {
        persist_facts_locked(path, &facts)?;
    }
    Ok((facts, interrupted))
}

fn persist_facts_locked(path: &std::path::Path, facts: &[ApprovalFact]) -> Result<(), String> {
    let content =
        serde_json::to_vec_pretty(facts).map_err(|error| format!("序列化审批事实失败: {error}"))?;
    crate::store::atomic_file::atomic_write(path, &content)
        .map_err(|error| format!("保存审批事实失败: {error}"))
}

fn approval_owner_lock_path(agent_home: &std::path::Path, instance_id: &str) -> PathBuf {
    agent_home
        .join("approval-owners")
        .join(format!("{instance_id}.lock"))
}

fn acquire_instance_lock(agent_home: &std::path::Path, instance_id: &str) -> Option<fs::File> {
    let path = approval_owner_lock_path(agent_home, instance_id);
    fs::create_dir_all(path.parent()?).ok()?;
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)
        .ok()?;
    file.lock_exclusive().ok()?;
    Some(file)
}

fn approval_owner_is_alive(agent_home: &std::path::Path, instance_id: &str) -> bool {
    if instance_id.trim().is_empty() {
        return false;
    }
    let path = approval_owner_lock_path(agent_home, instance_id);
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(true) => {
            let _ = file.unlock();
            false
        }
        Ok(false) => true,
        // Lock inspection failure must not let another process cancel a live
        // approval. The request will still expire fail-closed at its deadline.
        Err(_) => true,
    }
}

#[cfg(test)]
fn persist_settings(path: &std::path::Path, settings: &ApprovalSettings) -> Result<(), String> {
    let _lock = crate::store::atomic_file::lock(path)
        .map_err(|error| format!("锁定审批设置失败: {error}"))?;
    persist_settings_locked(path, settings)
}

// Caller holds the settings file lock across the entire read/modify/write.
fn persist_settings_locked(
    path: &std::path::Path,
    settings: &ApprovalSettings,
) -> Result<(), String> {
    let content = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("序列化审批设置失败: {error}"))?;
    crate::store::atomic_file::atomic_write(path, &content)
        .map_err(|error| format!("保存审批设置失败: {error}"))
}

fn reset_identity_sensitive_rules(settings: &mut ApprovalSettings) {
    // Explicit auto-approve rules are user authority, not device authority.
    // Do not carry them across Dashboard identities or into independent mode.
    settings.rules.retain(|key, mode| {
        mode != "auto_approve"
            || matches!(
                key.as_str(),
                "remote_connect" | "upload_code" | "upload_placeholder"
            )
    });
}

/// 给拿不到 `AgentState` 句柄的后台线程写一条事件日志（例如沙箱预热线程）。
///
/// 与 [`ApprovalManager::add_log`] 共用同一份落盘格式与轮转，只是不进内存缓冲：
/// 把审批请求推送到外部通知通道。
///
/// 单独起线程有三个理由：投递是网络操作、失败不能影响审批、
/// 用户没配通道时开销为零（子线程里读配置为空就直接返回）。
fn spawn_notification(approval_id: String, title: String, description: String, risk_level: String) {
    let risk = risk_level.clone();
    let _ = std::thread::Builder::new()
        .name("himind-notify".to_string())
        .spawn(move || {
            let note = crate::notification_channels::approval_notification(
                &approval_id,
                &title,
                &description,
                &risk,
            );
            crate::notification_channels::dispatch(&note);
        });
}

/// 内存缓冲服务前端那个「日志」列表，是为用户能看到并跟着排查的事情准备的；
/// 预热属于我们自己的准备工作，用户不需要在界面里读它。
pub(crate) fn append_event_log(level: &str, message: &str) {
    let entry = LogEntry {
        time: now_string(),
        timestamp: unix_now(),
        level: level.to_string(),
        message: redact_message(message),
    };
    let path = crate::store::paths::agent_home()
        .join("logs")
        .join("agent-events.jsonl");
    persist_log_entry(&path, &entry);
}

fn persist_log_entry(path: &std::path::Path, entry: &LogEntry) {
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    rotate_logs(path);
    let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    if let Ok(line) = serde_json::to_string(entry) {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

fn rotate_logs(path: &std::path::Path) {
    const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
    if path.metadata().map(|value| value.len()).unwrap_or_default() < MAX_LOG_BYTES {
        return;
    }
    let second = path.with_extension("jsonl.2");
    let first = path.with_extension("jsonl.1");
    let _ = fs::remove_file(&second);
    let _ = fs::rename(&first, &second);
    let _ = fs::rename(path, &first);
}

pub(crate) fn redact_message(message: &str) -> String {
    const MARKERS: [&str; 10] = [
        "Bearer ",
        "credential=",
        "access_token=",
        "refresh_token=",
        "password=",
        "token=",
        "x-api-key:",
        "api-key:",
        "authorization:",
        "authorization=",
    ];
    let mut result = message.to_string();
    for marker in MARKERS {
        let mut offset = 0;
        while let Some(relative) = result[offset..].find(marker) {
            let start = offset + relative + marker.len();
            let end = result[start..]
                .find(|value: char| value.is_whitespace() || matches!(value, '&' | ',' | ';' | '"'))
                .map(|value| start + value)
                .unwrap_or(result.len());
            if end <= start {
                break;
            }
            result.replace_range(start..end, "[REDACTED]");
            offset = start + "[REDACTED]".len();
        }
    }
    redact_sk_like_tokens(&mut result);
    result
}

/// `sk-...` 可能裸出现在上游错误体或日志里，没有 `Bearer` / `token=` 前缀。
/// 这里按字符扫描，只处理足够长的 ASCII 令牌，避免误伤普通单词。
fn redact_sk_like_tokens(value: &mut String) {
    let mut offset = 0;
    while let Some(relative) = value[offset..].find("sk-") {
        let start = offset + relative;
        let mut end = start + 3;
        while end < value.len() {
            let byte = value.as_bytes()[end];
            if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                end += 1;
            } else {
                break;
            }
        }
        if end.saturating_sub(start) >= 16 {
            value.replace_range(start..end, "sk-[REDACTED]");
            offset = start + "sk-[REDACTED]".len();
        } else {
            offset = start + 3;
        }
    }
}

fn generate_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("apr-{}-{sequence}", now.as_millis())
}

fn generate_instance_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{sequence}", std::process::id(), unix_now())
}

fn now_string() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format_unix_time(now.as_secs())
}

fn format_unix_time(secs: u64) -> String {
    let hours = (secs % 86400) / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod log_tests {
    use super::{persist_settings, redact_message};
    use crate::approval::types::ApprovalSettings;
    use std::fs;
    use std::path::PathBuf;

    fn test_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "himind-approval-{label}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn diagnostic_logs_redact_common_secret_fields() {
        let message =
            "request token=secret123&scope=a Bearer access-secret credential=device-secret";
        let redacted = redact_message(message);
        assert!(!redacted.contains("secret123"));
        assert!(!redacted.contains("access-secret"));
        assert!(!redacted.contains("device-secret"));
        assert!(redacted.matches("[REDACTED]").count() >= 3);
    }

    #[test]
    fn diagnostic_logs_redact_bare_api_keys_and_auth_headers() {
        let message = "x-api-key: sk-abcdefghijklmnop123456 Authorization: Bearer sk-zyxwvutsrqponmlk987654 suffix";
        let redacted = redact_message(message);
        assert!(!redacted.contains("abcdefghijklmnop123456"), "{redacted}");
        assert!(!redacted.contains("zyxwvutsrqponmlk987654"), "{redacted}");
        assert!(redacted.contains("sk-[REDACTED]"), "{redacted}");
        assert!(redacted.ends_with("suffix"), "{redacted}");
    }

    #[test]
    fn approval_settings_are_written_as_valid_json() {
        let path = test_path("settings");
        let settings = ApprovalSettings::default();
        persist_settings(&path, &settings).expect("persist settings");
        let restored: ApprovalSettings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(restored.timeout_seconds, settings.timeout_seconds);
        assert_eq!(restored.rules, settings.rules);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(crate::store::atomic_file::backup_path(&path));
        let _ = fs::remove_file(crate::store::atomic_file::lock_path(&path));
    }
}

#[cfg(test)]
mod destructive_tests {
    use super::ApprovalManager;
    use crate::approval::types::{
        ApprovalFactStatus, ApprovalMode, ApprovalRequest, PendingApproval, RequestType,
    };
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    fn test_home(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "himind-approval-home-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// 等一个审批请求进入队列。
    ///
    /// 等的是另一个线程布置出来的结果，不能用「固定轮询 N 次」当超时：整套测试
    /// 并行跑时机器本来就忙，500ms 预算被耗光，用例就会随机失败。改成按截止时间
    /// 等——正常路径几十毫秒返回，真出问题也在预算内给出 None。
    fn wait_for_pending(
        manager: &ApprovalManager,
        matches: impl Fn(&ApprovalRequest) -> bool,
    ) -> Option<ApprovalRequest> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(request) = manager
                .list_pending()
                .into_iter()
                .find(|request| matches(request))
            {
                return Some(request);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn cross_instance_settings_enable_and_revoke_full_access() {
        let home = test_home("cross-instance-profile");
        let requester = ApprovalManager::new_in(home.clone());
        let desktop = ApprovalManager::new_in(home.clone());
        desktop
            .update_profile_with_duration("full_access", true, Some(0))
            .unwrap();
        assert!(matches!(
            requester.effective_mode_for_risk("R4"),
            ApprovalMode::AutoApprove
        ));
        assert_eq!(requester.get_settings().profile, "full_access");
        assert!(requester
            .request_capability_approval(
                "exhibit.web.build",
                "R2",
                "build".into(),
                "isolated test".into()
            )
            .unwrap());
        assert_eq!(
            requester.list_recent_facts()[0].resolution_reason,
            "full_access_profile_auto_approved"
        );
        desktop.update_profile("standard", false).unwrap();
        assert!(matches!(
            requester.effective_mode_for_risk("R2"),
            ApprovalMode::Manual
        ));
        assert!(matches!(
            requester.effective_mode_for_risk("R4"),
            ApprovalMode::Manual
        ));
        drop((requester, desktop));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cross_instance_settings_updates_preserve_other_fields_and_identity() {
        let home = test_home("cross-instance-updates");
        let stale = ApprovalManager::new_in(home.clone());
        let desktop = ApprovalManager::new_in(home.clone());
        desktop.bind_identity("user-a", "agent-a").unwrap();
        desktop
            .update_profile_with_duration("full_access", true, Some(0))
            .unwrap();
        desktop.update_rule("risk:R3", "manual").unwrap();
        stale.update_timeout(37).unwrap();
        stale.update_notification_mode("inbox").unwrap();
        stale.update_rule("exhibit.web.build", "auto_deny").unwrap();
        let settings = desktop.get_settings();
        assert_eq!(settings.profile, "full_access");
        assert_eq!(settings.owner_user_id, "user-a");
        assert_eq!(settings.timeout_seconds, 37);
        assert!(!desktop.should_show_popup());
        assert!(settings.rules.is_empty());
        assert!(home.join("approval-settings.legacy-v1.json").is_file());
        stale.bind_identity("user-b", "agent-b").unwrap();
        assert_eq!(desktop.get_settings().profile, "standard");
        assert!(matches!(
            desktop.effective_mode_for_risk("R4"),
            ApprovalMode::Manual
        ));
        drop((stale, desktop));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn legacy_risk_rules_are_archived_and_do_not_change_standard_policy() {
        let home = test_home("cross-instance-rules");
        let requester = ApprovalManager::new_in(home.clone());
        let desktop = ApprovalManager::new_in(home.clone());
        desktop.update_rule("risk:R2", "auto_deny").unwrap();
        assert!(matches!(
            requester.effective_mode_for_risk("R2"),
            ApprovalMode::Manual
        ));
        assert!(requester.get_settings().rules.is_empty());
        assert!(home.join("approval-settings.legacy-v1.json").is_file());
        drop((requester, desktop));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cross_instance_settings_corruption_cannot_keep_cached_full_access() {
        let home = test_home("cross-instance-corrupt");
        let manager = ApprovalManager::new_in(home.clone());
        manager
            .update_profile_with_duration("full_access", true, Some(0))
            .unwrap();
        fs::write(home.join("approval-settings.json"), b"invalid json").unwrap();
        assert!(matches!(
            manager.effective_mode_for_risk("R4"),
            ApprovalMode::Manual
        ));
        assert!(manager.update_timeout(42).is_err());
        assert_eq!(
            fs::read(home.join("approval-settings.json")).unwrap(),
            b"invalid json"
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cross_process_settings_reload_after_other_process_writes() {
        const TEST_NAME: &str = "approval::manager::destructive_tests::cross_process_settings_reload_after_other_process_writes";
        const CHILD_HOME: &str = "HIMIND_APPROVAL_SYNC_TEST_HOME";
        const CHILD_PROFILE: &str = "HIMIND_APPROVAL_SYNC_TEST_PROFILE";
        if let Some(home) = std::env::var_os(CHILD_HOME) {
            let manager = ApprovalManager::new_in(PathBuf::from(home));
            let profile = std::env::var(CHILD_PROFILE).unwrap();
            manager
                .update_profile_with_duration(&profile, profile == "full_access", Some(0))
                .unwrap();
            return;
        }
        let home = test_home("real-cross-process-settings");
        let requester = ApprovalManager::new_in(home.clone());
        for (profile, automatic) in [("full_access", true), ("standard", false)] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--test-threads=1"])
                .env(CHILD_HOME, &home)
                .env(CHILD_PROFILE, profile)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "child failed: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(requester.get_settings().profile, profile);
            assert_eq!(
                matches!(
                    requester.effective_mode_for_risk("R4"),
                    ApprovalMode::AutoApprove
                ),
                automatic
            );
        }
        drop(requester);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn legacy_rules_are_removed_and_archived_on_first_read() {
        let home = test_home("legacy-settings-migration");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_rule("risk:R2", "auto_deny").unwrap();
        manager.update_rule("*", "manual").unwrap();
        let settings = manager.get_settings();
        assert_eq!(settings.profile, "standard");
        assert!(settings.rules.is_empty());
        let archive: serde_json::Value = serde_json::from_slice(
            &fs::read(home.join("approval-settings.legacy-v1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(archive["rules"]["risk:R2"], "auto_deny");
        assert_eq!(archive["rules"]["*"], "manual");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cross_instance_settings_expiry_and_missing_file_revoke_grants() {
        let home = test_home("settings-expiry");
        let manager = ApprovalManager::new_in(home.clone());
        manager
            .update_profile_with_duration("full_access", true, Some(0))
            .unwrap();
        let mut settings = manager.get_settings();
        settings.risk_acknowledged_at = super::unix_now() - 7200;
        settings.risk_acknowledged_duration_seconds = 3600;
        super::persist_settings(&home.join("approval-settings.json"), &settings).unwrap();
        assert!(matches!(
            manager.effective_mode_for_risk("R4"),
            ApprovalMode::Manual
        ));
        fs::remove_file(home.join("approval-settings.json")).unwrap();
        assert!(matches!(
            manager.effective_mode_for_risk("R4"),
            ApprovalMode::Manual
        ));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn newer_settings_schema_fails_closed_without_rewriting_source_file() {
        let home = test_home("future-settings-schema");
        let manager = ApprovalManager::new_in(home.clone());
        fs::create_dir_all(&home).unwrap();
        let path = home.join("approval-settings.json");
        let original = br#"{"schema_version":3,"profile":"full_access","risk_acknowledged_at":1797062369,"future_field":{"keep":true}}"#;
        fs::write(&path, original).unwrap();

        assert!(!manager.is_full_access());
        assert!(matches!(
            manager.effective_mode_for_risk("R3"),
            ApprovalMode::Manual
        ));
        assert_eq!(fs::read(&path).unwrap(), original);
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn destructive_requests_cannot_be_auto_approved() {
        let home = test_home("destructive");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        manager
            .update_rule("system.filesystem.delete", "auto_approve")
            .unwrap();
        assert!(matches!(
            manager.effective_mode_for_risk("R3"),
            ApprovalMode::Manual
        ));
        assert!(matches!(
            RequestType::FilesystemDelete.default_mode(),
            ApprovalMode::Manual
        ));

        let pending_manager = Arc::clone(&manager);
        let worker = thread::spawn(move || {
            pending_manager.request_approval(
                RequestType::FilesystemDelete,
                "删除测试文件".to_string(),
                "test target".to_string(),
            )
        });
        let request_id = wait_for_pending(&manager, |_| true).map(|item| item.id);
        let request_id = request_id.expect("destructive request must enter manual queue");
        manager.respond(&request_id, false).expect("reject request");
        assert_eq!(
            worker.join().expect("approval worker panicked").unwrap(),
            false
        );
        let facts = manager.list_recent_facts();
        assert_eq!(facts[0].status, ApprovalFactStatus::Rejected);
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn legacy_wildcard_auto_deny_does_not_change_current_standard_defaults() {
        let home = test_home("wildcard");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_rule("*", "auto_deny").unwrap();
        let approved = manager
            .request_approval(
                RequestType::UploadCode,
                "通配放权测试".to_string(),
                "non-destructive".to_string(),
            )
            .unwrap();
        assert!(approved);
        assert!(matches!(
            manager.effective_mode_for_risk("R3"),
            ApprovalMode::Manual
        ));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn standard_profile_requires_review_for_r3_and_r4() {
        let home = test_home("trusted-profile");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        assert!(matches!(
            manager.get_mode_for_key(
                "system.filesystem.delete",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::Manual
        ));
        assert!(matches!(
            manager.get_mode_for_key(
                "unsafe.system.delete",
                ApprovalMode::Manual,
                true,
                Some("R4")
            ),
            ApprovalMode::Manual
        ));
        let worker_manager = Arc::clone(&manager);
        let worker = thread::spawn(move || worker_manager.request_capability_approval(
                "system.filesystem.delete",
                "R3",
                "删除测试文件".to_string(),
                "target=test.txt".to_string(),
            ));
        let request_id = wait_for_pending(&manager, |_| true).map(|item| item.id).unwrap();
        manager.respond(&request_id, true).unwrap();
        assert!(worker.join().unwrap().unwrap());
        assert_eq!(manager.list_recent_facts()[0].resolution_reason, "user_approved");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn full_access_profile_allows_r4_after_explicit_acknowledgement() {
        let home = test_home("full-access-profile");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_profile("full_access", true).unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "unsafe.system.delete",
                ApprovalMode::Manual,
                true,
                Some("R4")
            ),
            ApprovalMode::AutoApprove
        ));
        assert!(manager
            .request_capability_approval(
                "unsafe.system.delete",
                "R4",
                "系统边界测试".to_string(),
                "target=test-system-path".to_string(),
            )
            .unwrap());
        assert_eq!(
            manager.list_recent_facts()[0].resolution_reason,
            "full_access_profile_auto_approved"
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn full_access_remains_the_approval_source_even_with_explicit_auto_rule() {
        let home = test_home("full-access-explicit-auto-approve");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_profile("full_access", true).unwrap();
        manager.update_rule("risk:R4", "auto_approve").unwrap();
        assert!(manager
            .request_capability_approval(
                "unsafe.system.delete",
                "R4",
                "规则优先级测试".to_string(),
                "target=test-system-path".to_string(),
            )
            .unwrap());
        assert_eq!(
            manager.list_recent_facts()[0].resolution_reason,
            "full_access_profile_auto_approved"
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn full_access_rejects_unsupported_acknowledgement_duration() {
        let home = test_home("invalid-risk-duration");
        let manager = ApprovalManager::new_in(home.clone());
        let error = manager
            .update_profile_with_duration("full_access", true, Some(86_401))
            .expect_err("unsupported duration must be rejected");
        assert!(error.contains("风险授权有效期"));
        assert_eq!(manager.get_settings().profile, "standard");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn full_access_overrides_manual_rule_until_revoked() {
        let home = test_home("full-access-manual-exception");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_profile("full_access", true).unwrap();
        manager
            .update_rule("unsafe.system.delete", "manual")
            .unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "unsafe.system.delete",
                ApprovalMode::Manual,
                true,
                Some("R4")
            ),
            ApprovalMode::AutoApprove
        ));
        manager.update_profile("standard", false).unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "unsafe.system.delete",
                ApprovalMode::Manual,
                true,
                Some("R4")
            ),
            ApprovalMode::Manual
        ));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn only_standard_and_full_access_profiles_are_supported() {
        let home = test_home("profile-postures");
        let manager = ApprovalManager::new_in(home.clone());
        assert!(manager.update_profile("strict", false).is_err());
        manager.update_profile("standard", false).unwrap();
        assert!(matches!(
            manager.effective_mode_for_risk("R1"),
            ApprovalMode::AutoApprove
        ));
        assert!(matches!(
            manager.effective_mode_for_risk("R2"),
            ApprovalMode::Manual
        ));
        manager.update_profile("full_access", true).unwrap();
        assert!(matches!(manager.effective_mode_for_risk("R4"), ApprovalMode::AutoApprove));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn notification_mode_is_independent_from_standard_profile() {
        let home = test_home("focus-profile");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_notification_mode("inbox").unwrap();
        assert!(!manager.should_show_popup());
        assert_eq!(manager.get_settings().profile, "standard");
        manager.update_notification_mode("popup").unwrap();
        assert!(manager.should_show_popup());
        assert_eq!(manager.get_settings().profile, "standard");
        drop(std::fs::remove_dir_all(home));
    }

    #[test]
    fn legacy_rule_files_are_not_exposed_after_normalization() {
        let home = test_home("legacy-rule-normalization");
        let manager = ApprovalManager::new_in(home.clone());
        manager
            .update_rule("ai.client.import", "auto_approve")
            .unwrap();
        assert!(manager.get_settings().rules.is_empty());
        assert!(home.join("approval-settings.legacy-v1.json").is_file());
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn automatic_approval_is_recorded_as_a_fact() {
        let home = test_home("automatic-fact");
        let manager = ApprovalManager::new_in(home.clone());
        assert!(manager
            .request_capability_approval(
                "ai.client.import",
                "R1",
                "导入 AI 配置".to_string(),
                "target=codex".to_string(),
            )
            .unwrap());

        let facts = manager.list_recent_facts();
        assert_eq!(facts[0].request_type, "ai.client.import");
        assert_eq!(facts[0].status, ApprovalFactStatus::Approved);
        assert_eq!(facts[0].resolution_reason, "standard_policy_auto_approved");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cancel_aware_approval_interrupts_the_pending_fact() {
        let home = test_home("cancel-aware");
        let manager = ApprovalManager::new_in(home.clone());
        let mut checks = 0;
        let result = manager
            .request_capability_approval_with_cancel(
                "acp.permission",
                "R3",
                "ACP permission".to_string(),
                "provider=acp.test run_id=run-1".to_string(),
                || {
                    checks += 1;
                    Ok(checks >= 2)
                },
            )
            .unwrap();
        assert_eq!(result, None);
        let facts = manager.list_recent_facts();
        assert_eq!(facts[0].request_type, "acp.permission");
        assert_eq!(facts[0].status, ApprovalFactStatus::Interrupted);
        assert_eq!(facts[0].resolution_reason, "owner_canceled");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn dashboard_binding_downgrades_on_identity_change_and_logout() {
        let home = test_home("identity-binding");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("agent-user-authorization.json"),
            serde_json::json!({
                "version": 1,
                "agent_id": "agent-a",
                "user_id": "user-a",
                "scope": "agent.profile",
                "refresh_token_protected": "test",
                "refresh_expires_at": 4_000_000_000u64,
                "updated_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        let manager = ApprovalManager::new_in(home.clone());
        manager.bind_identity("user-a", "agent-a").unwrap();
        manager.update_profile("full_access", true).unwrap();
        manager
            .update_rule("ai.client.import", "auto_approve")
            .unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "system.filesystem.delete",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::AutoApprove
        ));

        fs::write(
            home.join("agent-user-authorization.json"),
            serde_json::json!({
                "version": 1,
                "agent_id": "agent-a",
                "user_id": "user-b",
                "scope": "agent.profile",
                "refresh_token_protected": "test",
                "refresh_expires_at": 4_000_000_000u64,
                "updated_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "system.filesystem.delete",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::Manual
        ));
        manager.bind_identity("user-b", "agent-a").unwrap();
        assert_eq!(manager.get_settings().profile, "standard");
        assert!(!manager
            .get_settings()
            .rules
            .contains_key("ai.client.import"));
        manager.clear_identity().unwrap();
        assert!(manager.get_settings().owner_user_id.is_empty());
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn local_posture_survives_missing_or_revoked_workbench_authorization() {
        let home = test_home("full-access-without-workbench");
        fs::create_dir_all(home.join("data")).unwrap();
        let manager = ApprovalManager::new_in(home.clone());
        // 曾经对接过工作台：绑定记录还在，但授权已经失效或被取消。
        manager.bind_identity("user-a", "agent-a").unwrap();
        manager.update_profile("full_access", true).unwrap();
        assert!(matches!(
            manager.get_mode_for_key(
                "wechat.miniprogram.upload",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::AutoApprove
        ));

        // 解除工作台绑定后本机档位同样保持不变。
        manager.clear_identity().unwrap();
        let settings = manager.get_settings();
        assert!(settings.owner_user_id.is_empty());
        assert_eq!(settings.profile, "full_access");
        assert!(settings.risk_acknowledgement_valid(super::unix_now()));
        assert!(matches!(
            manager.get_mode_for_key(
                "wechat.miniprogram.upload",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::AutoApprove
        ));

        // Reconnecting the same Dashboard identity after logout must not
        // turn an explicit local full-access choice back into manual review.
        manager.bind_identity("user-a", "agent-a").unwrap();
        assert_eq!(manager.get_settings().profile, "full_access");
        assert!(manager
            .get_settings()
            .risk_acknowledgement_valid(super::unix_now()));
        assert!(matches!(
            manager.get_mode_for_key(
                "wechat.miniprogram.upload",
                ApprovalMode::Manual,
                true,
                Some("R3")
            ),
            ApprovalMode::AutoApprove
        ));

        // 换成另一个工作台账号才需要重新确认，避免继承他人档位。
        manager.clear_identity().unwrap();
        fs::write(
            home.join("data").join("agent-user-authorization.json"),
            serde_json::json!({
                "version": 1,
                "agent_id": "agent-a",
                "user_id": "user-b",
                "scope": "agent.profile",
                "refresh_token_protected": "test",
                "refresh_expires_at": 4_000_000_000u64,
                "updated_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        manager.bind_identity("user-b", "agent-a").unwrap();
        assert_eq!(manager.get_settings().profile, "standard");
        assert!(!manager
            .get_settings()
            .risk_acknowledgement_valid(super::unix_now()));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn profile_data_authorization_drives_full_access_identity_matching() {
        let home = test_home("profile-data-identity");
        fs::create_dir_all(home.join("data")).unwrap();
        fs::write(
            home.join("data").join("agent-user-authorization.json"),
            serde_json::json!({
                "version": 1,
                "agent_id": "agent-a",
                "user_id": "user-a",
                "scope": "agent.profile",
                "refresh_token_protected": "test",
                "refresh_expires_at": 4_000_000_000u64,
                "updated_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        let manager = ApprovalManager::new_in(home.clone());
        manager.bind_identity("user-a", "agent-a").unwrap();
        manager.update_profile("full_access", true).unwrap();

        assert!(matches!(
            manager.get_mode_for_key(
                "system.filesystem.delete",
                ApprovalMode::Manual,
                true,
                Some("R4")
            ),
            ApprovalMode::AutoApprove
        ));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn exact_manual_rule_overrides_controlled_operation_auto_approval() {
        let home = test_home("exact-rule-priority");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        manager.update_rule("controlled_operation", "auto_approve").unwrap();
        manager.update_rule("ai.client.import", "auto_approve").unwrap();

        let worker_manager = Arc::clone(&manager);
        let worker = thread::spawn(move || {
            worker_manager.request_capability_approval(
                "ai.client.import",
                "R2",
                "导入 AI 配置".to_string(),
                "target=codex".to_string(),
            )
        });
        let request_id = wait_for_pending(&manager, |_| true).map(|item| item.id);
        let request_id = request_id.expect("legacy per-action rule must not auto-approve R2");
        manager.respond(&request_id, false).unwrap();
        assert!(!worker.join().expect("approval worker panicked").unwrap());
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn legacy_auto_approve_rule_does_not_override_standard_review() {
        let home = test_home("exact-auto-priority");
        let manager = ApprovalManager::new_in(home.clone());
        manager.update_rule("*", "manual").unwrap();
        manager
            .update_rule("ai.client.import", "auto_approve")
            .unwrap();

        assert!(matches!(
            manager.get_mode_for_key("ai.client.import", ApprovalMode::Manual, false, Some("R2")),
            ApprovalMode::Manual
        ));
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn disconnected_approval_call_is_not_left_as_approved() {
        let home = test_home("disconnected-call");
        let manager = ApprovalManager::new_in(home.clone());
        let request = crate::approval::types::ApprovalRequest {
            id: "apr-disconnected".to_string(),
            request_type: "ai.client.import".to_string(),
            title: "导入 AI 配置".to_string(),
            description: "target=codex".to_string(),
            timeout_seconds: 30,
            remaining_seconds: 30,
            created_at: "00:00:00".to_string(),
            created_at_unix: super::unix_now(),
        };
        manager.append_pending_fact(&request).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        manager.pending.lock().unwrap().push(PendingApproval {
            request,
            respond_tx: tx,
            created: Instant::now(),
            timeout_seconds: 30,
        });

        assert!(manager.respond("apr-disconnected", true).is_err());
        let facts = manager.list_recent_facts();
        assert_eq!(facts[0].status, ApprovalFactStatus::Interrupted);
        assert_eq!(facts[0].resolution_reason, "approval_channel_disconnected");
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn another_agent_process_can_decide_a_durable_request() {
        let home = test_home("cross-process");
        let requester = Arc::new(ApprovalManager::new_in(home.clone()));
        let worker_manager = Arc::clone(&requester);
        let worker = thread::spawn(move || {
            worker_manager.request_capability_approval(
                "ai.client.import",
                "R2",
                "导入 AI 配置".to_string(),
                "target=codex".to_string(),
            )
        });
        let desktop = ApprovalManager::new_in(home.clone());
        let request_id = wait_for_pending(&desktop, |_| true).map(|item| item.id);
        let request_id = request_id.expect("desktop broker must discover durable request");
        desktop.respond(&request_id, true).expect("approve request");
        assert!(worker.join().expect("approval worker panicked").unwrap());
        assert_eq!(
            desktop.list_recent_facts()[0].status,
            ApprovalFactStatus::Approved
        );
        drop(desktop);
        drop(requester);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn workflow_approval_uses_stable_id_without_timeout() {
        let home = test_home("workflow-stable-id");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        // 默认标准模式下 R3 工作流步骤必须人工确认，用来验证工作流审批
        // 走的是稳定的 run 级 ID，并且不会被套上超时。完全放行档位下的自动批准
        // 由 workflow_approval_is_auto_approved_under_full_access 单独覆盖。
        let approval_id = "workflow:run-1:WX-UPLOAD".to_string();
        let worker_manager = Arc::clone(&manager);
        let worker_approval_id = approval_id.clone();
        let worker = thread::spawn(move || {
            worker_manager.request_workflow_approval_with_cancel(
                &worker_approval_id,
                "wechat.miniprogram.upload",
                "R3",
                "Workflow: 上传体验版".to_string(),
                "run_id=run-1 step_id=WX-UPLOAD".to_string(),
                || Ok(false),
            )
        });

        let request = wait_for_pending(&manager, |request| request.id == approval_id);
        let request = request.expect("workflow approval must enter the global queue");
        assert_eq!(request.timeout_seconds, 0);
        assert_eq!(request.remaining_seconds, 0);

        manager.respond(&approval_id, true).unwrap();
        assert_eq!(
            worker.join().expect("approval worker panicked").unwrap(),
            Some(true)
        );
        assert_eq!(manager.list_recent_facts()[0].id, approval_id);
        assert_eq!(
            manager.list_recent_facts()[0].status,
            ApprovalFactStatus::Approved
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    /// 完全放行档位下，工作流步骤（含 R3 上传）不应该再弹窗打扰用户：
    /// 它和普通能力审批走同一套规则解析，因此自动批准、不进全局队列。
    #[test]
    fn workflow_approval_is_auto_approved_under_full_access() {
        let home = test_home("workflow-full-access");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        manager.update_profile("full_access", true).unwrap();
        let approval_id = "workflow:run-1:WX-UPLOAD".to_string();
        manager
            .request_workflow_approval_with_cancel(
                &approval_id,
                "wechat.miniprogram.upload",
                "R3",
                "Workflow: 上传体验版".to_string(),
                "run_id=run-1 step_id=WX-UPLOAD".to_string(),
                || Ok(false),
            )
            .unwrap();

        // 调用是同步返回的：返回时决定已经做出，队列里就不该留下这条请求。
        assert!(
            manager.list_pending().is_empty(),
            "完全放行下工作流审批不应进入人工队列"
        );
        let facts = manager.list_recent_facts();
        assert_eq!(facts[0].id, approval_id);
        assert_eq!(facts[0].status, ApprovalFactStatus::Approved);
        assert_eq!(
            facts[0].resolution_reason,
            "full_access_profile_auto_approved"
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn interrupted_workflow_approval_can_be_recreated_with_same_id() {
        let home = test_home("workflow-recreate");
        let manager = Arc::new(ApprovalManager::new_in(home.clone()));
        let approval_id = "workflow:run-recover:WX-UPLOAD".to_string();
        let worker_manager = Arc::clone(&manager);
        let first_id = approval_id.clone();
        let first = thread::spawn(move || {
            worker_manager.request_workflow_approval_with_cancel(
                &first_id,
                "wechat.miniprogram.upload",
                "R3",
                "Workflow: 上传体验版".to_string(),
                "first".to_string(),
                || Ok(false),
            )
        });
        let first_pending = wait_for_pending(&manager, |request| request.id == approval_id);
        assert!(
            first_pending.is_some(),
            "first workflow approval must enter the global queue"
        );
        manager.interrupt(&approval_id, "test_restart").unwrap();
        assert_eq!(
            first.join().expect("approval worker panicked").unwrap(),
            Some(false)
        );

        let worker_manager = Arc::clone(&manager);
        let second_id = approval_id.clone();
        let second = thread::spawn(move || {
            worker_manager.request_workflow_approval_with_cancel(
                &second_id,
                "wechat.miniprogram.upload",
                "R3",
                "Workflow: 上传体验版".to_string(),
                "second".to_string(),
                || Ok(false),
            )
        });
        let request = wait_for_pending(&manager, |request| request.id == approval_id);
        assert!(
            request.is_some(),
            "same workflow approval must be recreated"
        );
        manager.respond(&approval_id, true).unwrap();
        assert_eq!(
            second.join().expect("approval worker panicked").unwrap(),
            Some(true)
        );
        drop(manager);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn abandoned_pending_request_is_interrupted_on_recovery() {
        let home = test_home("recovery");
        let manager = ApprovalManager::new_in(home.clone());
        let request = crate::approval::types::ApprovalRequest {
            id: "apr-abandoned".to_string(),
            request_type: "ai.client.import".to_string(),
            title: "待恢复审批".to_string(),
            description: "test".to_string(),
            timeout_seconds: 30,
            remaining_seconds: 30,
            created_at: "00:00:00".to_string(),
            created_at_unix: super::unix_now(),
        };
        manager.append_pending_fact(&request).unwrap();
        drop(manager);

        let recovered = ApprovalManager::new_in(home.clone());
        let facts = recovered.list_recent_facts();
        assert_eq!(facts[0].status, ApprovalFactStatus::Interrupted);
        assert_eq!(facts[0].resolution_reason, "agent_restarted");
        drop(recovered);
        let _ = fs::remove_dir_all(home);
    }
}
