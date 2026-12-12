//! Exact local impact grants, backed by ApprovalManager's existing subject facts.
//! A proposed scope is not an authorization. No wildcard/risk-tier grants.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeContract {
    pub workspace_root: PathBuf,
    /// Exact candidate activation or publication inputs for each covered impact.
    pub operations: std::collections::BTreeMap<String, Value>,
    pub expires_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScopeRecord {
    contract: ScopeContract,
    subject: ApprovalSubject,
    approval_id: String,
    owner_user_id: String,
    agent_id: String,
    revoked: bool,
}

#[derive(Clone)]
struct ActiveScope {
    id: String,
    capability: String,
    input: Value,
    record: ScopeRecord,
}

thread_local! { static ACTIVE_SCOPE: RefCell<Option<ActiveScope>> = const { RefCell::new(None) }; }
pub(crate) struct ScopeExecutionGuard {
    previous: Option<ActiveScope>,
    _scope_lock: Option<crate::store::atomic_file::AtomicFileLock>,
}
impl Drop for ScopeExecutionGuard {
    fn drop(&mut self) {
        ACTIVE_SCOPE.with(|active| *active.borrow_mut() = self.previous.take());
    }
}

impl ScopeContract {
    fn normalized(mut self) -> Result<Self, String> {
        if !self.workspace_root.is_absolute()
            || !self.workspace_root.is_dir()
            || self.operations.is_empty()
            || self.operations.len() > 32
            || self.expires_at_unix <= unix_now()
            || self.expires_at_unix > unix_now().saturating_add(86400 * 30)
        {
            return Err("范围授权需要现有绝对工作区、明确操作和30天内有效期".into());
        }
        self.workspace_root = self
            .workspace_root
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !crate::workspace_registry::is_explicitly_trusted_workspace(&self.workspace_root) {
            return Err("范围授权只允许绑定已明确登记的可信工作区根目录".into());
        }
        for (capability, input) in &self.operations {
            let properties = input
                .as_object()
                .ok_or("范围操作参数必须是对象")?;
            let expected: &[&str] = match capability.as_str() {
                "extension.plugin.candidate.activate"
                | "extension.skill.candidate.activate"
                | "extension.workflow.candidate.activate" => {
                    &["id", "version", "candidate_sha256", "workspace_root"]
                }
                "extension.distribution.publish" => {
                    &["kind", "id", "version", "candidate_sha256", "preview_revision"]
                }
                _ => {
                    return Err(
                        "范围授权目前只支持候选激活和已预览的扩展发布，其他操作须逐次判定".into(),
                    )
                }
            };
            if properties.len() != expected.len()
                || expected.iter().any(|key| !properties.contains_key(*key))
            {
                return Err("范围操作必须使用完整且无附加字段的安全目标参数".into());
            }
            let id = properties["id"]
                .as_str()
                .filter(|value| !value.trim().is_empty() && value.len() <= 200)
                .ok_or("范围操作缺少有效扩展 ID")?;
            if !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err("范围操作扩展 ID 格式无效".into());
            }
            let version = properties["version"]
                .as_str()
                .ok_or("范围操作缺少扩展版本")?;
            semver::Version::parse(version).map_err(|_| "范围操作扩展版本格式无效")?;
            let candidate_sha256 = properties["candidate_sha256"]
                .as_str()
                .ok_or("范围操作缺少 Candidate SHA-256")?;
            crate::extension_contracts::validate_sha256("candidate_sha256", candidate_sha256)
                .map_err(|_| "范围操作 Candidate SHA-256 格式无效")?;
            if capability == "extension.distribution.publish" {
                let kind = properties["kind"].as_str().ok_or("发布范围缺少扩展类型")?;
                if !matches!(kind, "plugin" | "skill" | "workflow") {
                    return Err("发布范围扩展类型无效".into());
                }
                crate::extension_contracts::validate_sha256(
                    "preview_revision",
                    properties["preview_revision"]
                        .as_str()
                        .ok_or("发布范围缺少预览修订摘要")?,
                )
                .map_err(|_| "发布范围预览修订摘要格式无效")?;
            } else {
                let workspace = Path::new(
                    properties["workspace_root"]
                        .as_str()
                        .ok_or("候选激活范围缺少工作区")?,
                )
                .canonicalize()
                .map_err(|_| "候选激活范围工作区无效")?;
                if workspace != self.workspace_root {
                    return Err("候选激活范围工作区必须与授权根一致".into());
                }
            }
        }
        if serde_json::to_vec(&self).map_err(|e| e.to_string())?.len()
            > MAX_APPROVAL_TEXT_BYTES - 1024
        {
            return Err("范围合同过大".into());
        }
        Ok(self)
    }
    fn subject(&self) -> Result<ApprovalSubject, String> {
        let sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).map_err(|e| e.to_string())?)
        );
        Ok(ApprovalSubject {
            kind: "local.operation.scope".into(),
            id: format!("scope-{sha256}"),
            revision: 1,
            sha256,
        })
    }
}

impl ApprovalManager {
    fn scopes_path(&self) -> PathBuf {
        self.settings_path.with_file_name("approval-scopes.json")
    }
    fn read_scopes(&self) -> Result<Vec<ScopeRecord>, String> {
        match fs::read(self.scopes_path()) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("范围授权记录损坏: {e}"))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn write_scopes(&self, records: &[ScopeRecord]) -> Result<(), String> {
        crate::store::atomic_file::atomic_write(
            &self.scopes_path(),
            &serde_json::to_vec_pretty(records).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }
    /// Used by host/CLI. MCP may propose a scope but cannot set confirmed=true.
    pub(crate) fn request_scope(&self, contract: ScopeContract) -> Result<Value, String> {
        if self.is_full_access() {
            return Err("完全放行生效期间无需新建持久范围授权；恢复标准后再申请".into());
        }
        let contract = contract.normalized()?;
        let subject = contract.subject()?;
        let fact = self.begin_subject_approval(
            subject.clone(),
            "授权本次新增影响范围".into(),
            serde_json::to_string_pretty(&contract).map_err(|e| e.to_string())?,
        )?;
        let settings = self.get_settings();
        {
            let _lock =
                crate::store::atomic_file::lock(&self.scopes_path()).map_err(|e| e.to_string())?;
            let mut records = self.read_scopes()?;
            if let Some(existing) = records.iter().find(|v| v.subject.id == subject.id) {
                if existing.revoked {
                    return Err("范围已撤销；新的授权须有新的有效期和合同摘要".into());
                }
            } else {
                records.push(ScopeRecord {
                    contract,
                    subject: subject.clone(),
                    approval_id: fact.id.clone(),
                    owner_user_id: settings.owner_user_id,
                    agent_id: settings.agent_id,
                    revoked: false,
                });
                self.write_scopes(&records)?;
            }
        }
        self.scope_status(&subject.id)
    }
    pub(crate) fn scope_status(&self, id: &str) -> Result<Value, String> {
        let records = {
            let _lock =
                crate::store::atomic_file::lock(&self.scopes_path()).map_err(|e| e.to_string())?;
            self.read_scopes()?
        };
        let record = records
            .iter()
            .find(|r| r.subject.id == id)
            .ok_or("范围授权不存在")?;
        let fact = self.subject_approval_fact(&record.approval_id)?;
        let effective = self.verify_scope_record(record).is_ok();
        Ok(
            json!({"id":id,"contract":record.contract,"revoked":record.revoked,"effective":effective,"approval":fact}),
        )
    }
    pub(crate) fn revoke_scope(&self, id: &str) -> Result<(), String> {
        let _lock =
            crate::store::atomic_file::lock(&self.scopes_path()).map_err(|e| e.to_string())?;
        let mut records = self.read_scopes()?;
        let record = records
            .iter_mut()
            .find(|r| r.subject.id == id)
            .ok_or("范围授权不存在")?;
        record.revoked = true;
        let approval_id = record.approval_id.clone();
        self.write_scopes(&records)?;
        // A pending review cannot later revive a grant whose record was
        // already revoked. Resolved approval facts remain immutable evidence.
        if self
            .subject_approval_fact(&approval_id)?
            .is_some_and(|fact| fact.status == ApprovalFactStatus::Pending)
        {
            self.resolve_fact(
                &approval_id,
                ApprovalFactStatus::Interrupted,
                "scope_revoked_before_approval",
            )?;
        }
        self.add_log("info", &format!("已撤销本机范围授权: {id}"));
        Ok(())
    }
    fn verify_scope_record(&self, record: &ScopeRecord) -> Result<(), String> {
        if record.revoked
            || record.contract.expires_at_unix <= unix_now()
            || record.contract.subject()? != record.subject
        {
            return Err("范围已撤销、过期或摘要不匹配".into());
        }
        let settings = self.get_settings();
        if !self.settings_identity_matches(&settings)
            || settings.owner_user_id != record.owner_user_id
            || settings.agent_id != record.agent_id
        {
            return Err("范围授权身份已变化".into());
        }
        self.verify_subject_approval(&record.approval_id, &record.subject)?;
        Ok(())
    }
    /// Atomically verifies an exact operation, writes its use fact and holds
    /// the scope lock through execution so a concurrent revoke applies to the
    /// next operation rather than racing a not-yet-started one.
    pub(crate) fn begin_operation_scope(
        &self,
        workspace: &str,
        capability: &str,
        input: &Value,
    ) -> Result<Option<ScopeExecutionGuard>, String> {
        if !matches!(
            capability,
            "extension.plugin.candidate.activate"
                | "extension.skill.candidate.activate"
                | "extension.workflow.candidate.activate"
                | "extension.distribution.publish"
        ) {
            return Ok(None);
        }
        let Ok(root) = Path::new(workspace).canonicalize() else {
            return Ok(None);
        };
        if !crate::workspace_registry::is_explicitly_trusted_workspace(&root) {
            return Ok(None);
        }

        let active = ACTIVE_SCOPE.with(|active| active.borrow().clone());
        if let Some(parent) = active {
            if parent.record.contract.workspace_root == root
                && parent.record.contract.operations.get(capability) == Some(input)
            {
                if self.verify_scope_record(&parent.record).is_err() {
                    return Ok(None);
                }
                self.record_scope_use(&parent.record, capability, input)?;
                let child = ActiveScope {
                    id: parent.id.clone(),
                    capability: capability.to_string(),
                    input: input.clone(),
                    record: parent.record,
                };
                let previous = ACTIVE_SCOPE.with(|active| active.replace(Some(child)));
                return Ok(Some(ScopeExecutionGuard {
                    previous,
                    _scope_lock: None,
                }));
            }
            // The parent holds this same file lock until it finishes. An
            // unrelated nested operation must use normal policy, not deadlock.
            return Ok(None);
        }

        let scope_lock = crate::store::atomic_file::lock(&self.scopes_path())
            .map_err(|e| e.to_string())?;
        let record = self
            .read_scopes()?
            .into_iter()
            .filter(|record| {
                record.contract.workspace_root == root
                    && record.contract.operations.get(capability) == Some(input)
            })
            .find(|record| self.verify_scope_record(record).is_ok());
        let Some(record) = record else {
            return Ok(None);
        };
        self.record_scope_use(&record, capability, input)?;
        let active = ActiveScope {
            id: record.subject.id.clone(),
            capability: capability.to_string(),
            input: input.clone(),
            record,
        };
        let previous = ACTIVE_SCOPE.with(|current| current.replace(Some(active)));
        Ok(Some(ScopeExecutionGuard {
            previous,
            _scope_lock: Some(scope_lock),
        }))
    }
    fn record_scope_use(
        &self,
        record: &ScopeRecord,
        capability: &str,
        input: &Value,
    ) -> Result<(), String> {
        if record.contract.operations.get(capability) != Some(input) {
            return Err("范围已变化；未执行的操作需重新判断".into());
        }
        let id = &record.subject.id;
        self.record_immediate_fact(
            &generate_id(),
            capability,
            "按明确范围授权自动执行",
            &format!(
                "scope_id={id}\nworkspace={}\ninput_sha256={:x}",
                record.contract.workspace_root.display(),
                Sha256::digest(serde_json::to_vec(input).map_err(|e| e.to_string())?)
            ),
            ApprovalFactStatus::Approved,
            &format!("scope_authorization:{id}"),
            None,
        )
    }
    pub(super) fn approve_nested_scope_review(
        &self,
        capability: &str,
        title: &str,
        description: &str,
    ) -> Result<bool, String> {
        if !matches!(
            capability,
            "extension.source.install" | "extension.source.enable"
        ) {
            return Ok(false);
        }
        let Some(active) = ACTIVE_SCOPE.with(|active| active.borrow().clone()) else {
            return Ok(false);
        };
        if capability != "extension.source.enable"
            || !matches!(
                active.capability.as_str(),
                "extension.plugin.candidate.activate" | "extension.skill.candidate.activate" | "extension.workflow.candidate.activate"
            )
            || active.record.contract.operations.get(&active.capability) != Some(&active.input)
            || self.verify_scope_record(&active.record).is_err()
        {
            return Err("范围授权在安装/启用前失效".into());
        }
        let id = &active.id;
        self.record_immediate_fact(
            &generate_id(),
            capability,
            title,
            description,
            ApprovalFactStatus::Approved,
            &format!("scope_authorization:{id}"),
            None,
        )?;
        Ok(true)
    }

    pub(crate) fn nested_source_review_is_scoped(&self) -> bool {
        ACTIVE_SCOPE.with(|active| {
            active.borrow().as_ref().is_some_and(|active| {
                matches!(
                    active.capability.as_str(),
                    "extension.plugin.candidate.activate" | "extension.skill.candidate.activate" | "extension.workflow.candidate.activate"
                ) && active.record.contract.operations.get(&active.capability)
                    == Some(&active.input)
            })
        })
    }

    pub(crate) fn standard_workspace_operation(
        &self,
        workspace: &str,
        capability: &str,
        risk: &str,
        input: &Value,
    ) -> bool {
        if self.is_full_access() || crate::approval::policy::risk_rank(risk) > crate::approval::policy::risk_rank("R2") {
            return false;
        }
        let Ok(root) = Path::new(workspace).canonicalize() else { return false; };
        if !crate::workspace_registry::is_explicitly_trusted_workspace(&root)
            || !matches!(
                capability,
                "extension.plugin.scaffold"
                    | "extension.plugin.validate"
                    | "extension.plugin.build"
                    | "extension.plugin.package"
                    | "extension.skill.scaffold"
                    | "extension.skill.validate"
                    | "extension.skill.package"
                    | "extension.workflow.scaffold"
                    | "extension.workflow.validate"
                    | "extension.workflow.build"
                    | "extension.workflow.package"
                    | "extension.workspace.build"
                    | "extension.test"
                    | "extension.skill.candidate.save"
                    | "extension.skill.candidate.test"
                    | "extension.skill.candidate.confirm"
                    | "extension.plugin.candidate.save"
                    | "extension.plugin.candidate.test"
                    | "extension.plugin.candidate.confirm"
                    | "extension.workflow.candidate.save"
                    | "extension.workflow.candidate.test"
                    | "extension.workflow.candidate.confirm"
            )
        {
            return false;
        }
        let Some(requested_root) = input.get("workspace_root").and_then(Value::as_str) else {
            return false;
        };
        if Path::new(requested_root).canonicalize().as_ref().ok() != Some(&root) {
            return false;
        }
        for key in ["path", "source_root", "package_path", "output", "output_dir"] {
            let Some(value) = input.get(key).and_then(Value::as_str) else {
                continue;
            };
            if !path_is_within(&root, value) {
                return false;
            }
        }
        true
    }
}

fn path_is_within(root: &Path, path: &str) -> bool {
    let candidate = Path::new(path);
    let candidate = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let resolved = candidate.canonicalize().ok().or_else(|| {
        let file_name = candidate.file_name()?;
        let parent = candidate.parent()?.canonicalize().ok()?;
        Some(parent.join(file_name))
    });
    resolved.is_some_and(|resolved| resolved.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::manager::ApprovalManager;
    use crate::workspace_registry::{bind_path, upsert_project, BindInput, ProjectInput, Registry};
    use std::{collections::BTreeMap, fs, path::PathBuf};

    struct TestEnvironment {
        root: PathBuf,
        workspace: PathBuf,
        old_home: Option<std::ffi::OsString>,
        old_registry: Option<std::ffi::OsString>,
    }

    impl TestEnvironment {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-approval-scope-{label}-{}-{}",
                std::process::id(),
                unix_now()
            ));
            let workspace = root.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            let registry = root.join("data/workspace-registry.json");
            let project = root.join("approval-manager");
            let env = Self {
                old_home: std::env::var_os("HIMIND_AGENT_HOME"),
                old_registry: std::env::var_os("HIMIND_WORKSPACE_REGISTRY_FILE"),
                root,
                workspace,
            };
            std::env::set_var("HIMIND_AGENT_HOME", &env.root);
            std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", registry);
            fs::create_dir_all(project).unwrap();
            Registry::update_at(&env.root.join("data/workspace-registry.json"), |registry| {
                let project = upsert_project(
                    registry,
                    ProjectInput {
                        name: format!("scope-{label}"),
                        create_only: true,
                        ..Default::default()
                    },
                )?;
                bind_path(
                    registry,
                    BindInput {
                        project_ref: project.id,
                        path: env.workspace.to_string_lossy().to_string(),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .unwrap();
            env
        }
    }

    impl Drop for TestEnvironment {
        fn drop(&mut self) {
            match self.old_home.take() {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
            match self.old_registry.take() {
                Some(value) => std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", value),
                None => std::env::remove_var("HIMIND_WORKSPACE_REGISTRY_FILE"),
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn contract(workspace_root: &Path, expires_at_unix: u64) -> ScopeContract {
        ScopeContract {
            workspace_root: workspace_root.to_path_buf(),
            operations: BTreeMap::from([(
                "extension.plugin.candidate.activate".into(),
                json!({
                    "id": "com.example.local",
                    "version": "1.0.0",
                    "candidate_sha256": "a".repeat(64),
                    "workspace_root": workspace_root.to_string_lossy()
                }),
            )]),
            expires_at_unix,
        }
    }

    #[test]
    fn exact_scope_requires_review_audits_use_and_revoke_blocks_next_operation() {
        let environment = TestEnvironment::new("exact");
        let manager = ApprovalManager::new_in(environment.root.join("approval-manager"));
        let input = contract(&environment.workspace, unix_now() + 3600)
            .operations
            .into_values()
            .next()
            .unwrap();
        let proposed = manager
            .request_scope(contract(&environment.workspace, unix_now() + 3600))
            .unwrap();
        let id = proposed["id"].as_str().unwrap().to_string();
        let fact_id = proposed["approval"]["id"].as_str().unwrap();
        assert!(!proposed["effective"].as_bool().unwrap());
        manager.respond(fact_id, true).unwrap();
        assert!(manager.scope_status(&id).unwrap()["effective"].as_bool().unwrap());

        let root = environment.workspace.to_string_lossy();
        let guard = manager
            .begin_operation_scope(&root, "extension.plugin.candidate.activate", &input)
            .unwrap()
            .expect("exact approved operation is authorized");
        assert!(manager.begin_operation_scope(&root, "extension.source.install", &json!({"unrelated":true})).unwrap().is_none());
        drop(guard);
        assert!(manager
            .list_recent_facts()
            .iter()
            .any(|fact| fact.resolution_reason == format!("scope_authorization:{id}")));

        let mut changed = input.clone();
        changed["candidate_sha256"] = json!("b".repeat(64));
        assert!(manager
            .begin_operation_scope(&root, "extension.plugin.candidate.activate", &changed)
            .unwrap()
            .is_none());
        manager.revoke_scope(&id).unwrap();
        assert!(manager
            .begin_operation_scope(&root, "extension.plugin.candidate.activate", &input)
            .unwrap()
            .is_none());
        assert!(!manager.scope_status(&id).unwrap()["effective"].as_bool().unwrap());

        let replacement = manager
            .request_scope(contract(&environment.workspace, unix_now() + 7200))
            .unwrap();
        let replacement_id = replacement["id"].as_str().unwrap().to_string();
        let replacement_fact = replacement["approval"]["id"].as_str().unwrap();
        manager.respond(replacement_fact, true).unwrap();
        assert!(manager
            .scope_status(&replacement_id)
            .unwrap()["effective"]
            .as_bool()
            .unwrap());
    }

    #[test]
    fn pending_scope_revoke_interrupts_review_and_nested_install_is_never_inherited() {
        let environment = TestEnvironment::new("pending-revoke");
        let manager = ApprovalManager::new_in(environment.root.join("approval-manager"));
        let proposed = manager
            .request_scope(contract(&environment.workspace, unix_now() + 3600))
            .unwrap();
        let id = proposed["id"].as_str().unwrap().to_string();
        let fact_id = proposed["approval"]["id"].as_str().unwrap().to_string();
        manager.revoke_scope(&id).unwrap();
        assert_eq!(
            manager.subject_approval_fact(&fact_id).unwrap().unwrap().status,
            ApprovalFactStatus::Interrupted
        );
        assert!(!manager.nested_source_review_is_scoped());
    }

    #[test]
    fn scopes_reject_credentials_and_unreviewed_capability_shapes() {
        let environment = TestEnvironment::new("scope-shapes");
        let manager = ApprovalManager::new_in(environment.root.join("approval-manager"));
        let mut unsafe_contract = contract(&environment.workspace, unix_now() + 3600);
        unsafe_contract.operations.insert(
            "ai.service.credential.save".into(),
            json!({"provider_id":"vendor","api_key":"secret-needle"}),
        );
        assert!(manager.request_scope(unsafe_contract).is_err());

        let mut extra_field_contract = contract(&environment.workspace, unix_now() + 3600);
        extra_field_contract.operations.values_mut().next().unwrap()["api_key"] =
            json!("secret-needle");
        assert!(manager.request_scope(extra_field_contract).is_err());
        assert!(!environment.root.join("approval-scopes.json").exists());
        assert!(!environment.root.join("approval-facts.json").exists());
    }

    #[test]
    fn standard_automatic_policy_is_exact_workspace_and_capability_scoped() {
        let environment = TestEnvironment::new("standard");
        let manager = ApprovalManager::new_in(environment.root.join("approval-manager"));
        let root = environment.workspace.to_string_lossy().to_string();
        let input = json!({"workspace_root": root});
        assert!(manager.standard_workspace_operation(
            &root,
            "extension.workspace.build",
            "R2",
            &input
        ));
        assert!(manager.standard_workspace_operation(&root, "extension.test", "R2", &input));
        assert!(!manager.standard_workspace_operation(
            &root,
            "extension.source.install",
            "R2",
            &input
        ));
        assert!(!manager.standard_workspace_operation(
            &root,
            "extension.workspace.build",
            "R3",
            &input
        ));
        let outside = environment.root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let outside_input = json!({"workspace_root": root, "output": outside.join("package.hmpkg")});
        assert!(!manager.standard_workspace_operation(
            &environment.workspace.to_string_lossy(),
            "extension.plugin.package",
            "R2",
            &outside_input
        ));
        let scaffold_outside = json!({"workspace_root":root,"output_dir":outside});
        assert!(!manager.standard_workspace_operation(&root, "extension.plugin.scaffold", "R2", &scaffold_outside));
        fs::write(environment.root.join("data/workspace-registry.json"), b"broken").unwrap();
        assert!(!manager.standard_workspace_operation(&root, "extension.workspace.build", "R2", &input));
    }
}
