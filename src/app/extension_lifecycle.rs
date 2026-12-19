//! Local candidate activation API. Never confirms, publishes or submits candidates.
use super::extension_activation::{ActivationKind, ActivationStatus, ActivationStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

// Registries are shared across candidate transactions. Roll back only the owned
// entry while holding the same file lock as a normal registration.
pub(crate) fn restore_registry_entry(
    path: &Path,
    id: &str,
    before: Option<&[u8]>,
) -> Result<(), Box<dyn Error>> {
    use crate::store::atomic_file;
    use std::fs;
    let _guard = atomic_file::lock(path)?;
    let previous: Vec<Value> = serde_json::from_slice(before.unwrap_or(b"[]"))?;
    let mut current: Vec<Value> = if path.exists() {
        serde_json::from_slice(&fs::read(path)?)?
    } else {
        vec![]
    };
    let old = previous.iter().find(|row| row["id"] == id);
    if current.iter().find(|row| row["id"] == id) == old {
        return Ok(());
    }
    current.retain(|row| row["id"] != id);
    if let Some(entry) = old {
        current.push(entry.clone());
    }
    if current.is_empty() && before.is_none() {
        if path.exists() {
            fs::remove_file(path)?;
        }
    } else if current == previous {
        atomic_file::atomic_write(path, before.unwrap_or(b"[]"))?;
    } else {
        atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&current)?)?;
    }
    crate::capability::service::invalidate_capability_discovery();
    Ok(())
}

#[cfg(test)]
#[test]
fn registry_rollback_keeps_other_activations_and_retirements() {
    let dir = std::env::temp_dir().join(format!("himind-registry-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("registry.json");
    let before = br#"[{"id":"x","path":"old"},{"id":"retired"}]"#;
    std::fs::write(
        &path,
        br#"[{"id":"x","path":"candidate"},{"id":"other","path":"concurrent"}]"#,
    )
    .unwrap();
    restore_registry_entry(&path, "x", Some(before)).unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        rows,
        vec![
            json!({"id":"other","path":"concurrent"}),
            json!({"id":"x","path":"old"})
        ]
    );
    restore_registry_entry(&path, "x", None).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(),
        json!([{"id":"other","path":"concurrent"}])
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn validate_id(id: &str) -> Result<(), Box<dyn Error>> {
    if id.is_empty()
        || id.len() > 200
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("invalid extension candidate id".into());
    }
    Ok(())
}

pub(crate) const CONTRACT_VERSION: &str = "1.0.0";

thread_local! {
    static CANDIDATE_LOCKS: std::cell::RefCell<std::collections::BTreeSet<PathBuf>> = const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
}

/// Serializes save, test, confirmation and use of one candidate across processes.
/// Nested calls on this thread share the outer lease.
pub(crate) struct CandidateGuard {
    path: PathBuf,
    lock: Option<crate::store::atomic_file::AtomicFileLock>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Drop for CandidateGuard {
    fn drop(&mut self) {
        if self.lock.is_some() {
            CANDIDATE_LOCKS.with(|locks| {
                locks.borrow_mut().remove(&self.path);
            });
        }
    }
}
pub(crate) fn candidate_lock(kind: &str, id: &str) -> Result<CandidateGuard, Box<dyn Error>> {
    validate_id(id)?;
    if !matches!(
        kind,
        "plugin" | "skill" | "workflow" | "expert" | "instruction"
    ) {
        return Err("invalid candidate kind".into());
    }
    let path = crate::store::paths::agent_home()
        .join("data/extension-candidate-locks")
        .join(format!("{kind}-{id}"));
    let nested = CANDIDATE_LOCKS.with(|locks| locks.borrow().contains(&path));
    let lock = if nested {
        None
    } else {
        let lock = crate::store::atomic_file::lock(&path)?;
        CANDIDATE_LOCKS.with(|locks| {
            locks.borrow_mut().insert(path.clone());
        });
        Some(lock)
    };
    Ok(CandidateGuard {
        path,
        lock,
        _thread: std::marker::PhantomData,
    })
}

/// Stop a pinned development activation, retaining its archive and audit receipt.
/// A missing source directory must not make an orphaned activation undeletable.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeactivationInput {
    pub kind: ActivationKind,
    pub id: String,
    pub candidate_sha256: String,
    pub workspace_root: PathBuf,
}

// A pre-ledger development skill can still occur in the discovery index.
// Only explicitly retired identities without a live receipt are eligible.
pub(crate) fn reconcile_retired_skills(apply: bool) -> Result<Value, Box<dyn Error>> {
    let store = ActivationStore::new(
        crate::store::paths::agent_home().join("data/extension-activations.json"),
    );
    let mut ids = Vec::new();
    for (id, _) in crate::skill::development::entries() {
        if !crate::skill::store::retired_skill_ids().contains(&id.as_str()) {
            continue;
        }
        let _lock = operation_lock(ActivationKind::Skill, &id)?;
        if store.load()?.into_values().any(|r| {
            r.kind == ActivationKind::Skill
                && r.extension_id == id
                && r.status != ActivationStatus::Retired
        }) {
            continue;
        }
        if apply {
            crate::skill::development::unregister_skill(&id)?;
        }
        ids.push(id);
    }
    Ok(json!({"applied":apply,"ids":ids}))
}

pub(crate) fn deactivate(input: DeactivationInput) -> Result<Value, Box<dyn Error>> {
    validate_id(&input.id)?;
    crate::extension_contracts::validate_sha256("candidate_sha256", &input.candidate_sha256)?;
    if !input.workspace_root.is_absolute()
        || !matches!(
            input.kind,
            ActivationKind::Plugin | ActivationKind::Skill | ActivationKind::Workflow
        )
    {
        return Err(
            "deactivation requires an absolute workspace and plugin, skill or workflow kind".into(),
        );
    }
    let _lock = operation_lock(input.kind, &input.id)?;
    let profile = crate::store::paths::profile_name();
    let store = ActivationStore::new(
        crate::store::paths::agent_home().join("data/extension-activations.json"),
    );
    let mut active = store
        .load()?
        .into_values()
        .find(|receipt| {
            receipt.kind == input.kind
                && receipt.extension_id == input.id
                && receipt.target.profile == profile
                && super::extension_activation::ensure_receipt_workspace(
                    receipt,
                    &input.workspace_root,
                )
                .is_ok()
        })
        .ok_or("development activation does not belong to this workspace")?;
    if !active
        .candidate_sha256
        .eq_ignore_ascii_case(&input.candidate_sha256)
    {
        return Err("active candidate changed; inspect its receipt before deactivation".into());
    }
    if active.status == ActivationStatus::Retired {
        let changed = match input.kind {
            ActivationKind::Plugin
                if crate::capability::plugin::development_plugin_entries()
                    .into_iter()
                    .any(|(id, path)| {
                        id == input.id
                            && path.file_name().and_then(|name| name.to_str())
                                == Some(input.candidate_sha256.as_str())
                    }) =>
            {
                crate::capability::plugin::unregister_development_plugin(&input.id)?;
                true
            }
            _ => false,
        };
        return Ok(json!({"retired":true,"changed":changed,"receipt":active}));
    }
    if active.status != ActivationStatus::Active {
        return Err("only an active development candidate can be deactivated".into());
    }
    match input.kind {
        ActivationKind::Plugin => {
            crate::capability::plugin::unregister_development_plugin(&input.id)?
        }
        ActivationKind::Skill => crate::skill::development::unregister_skill(&input.id)?,
        ActivationKind::Workflow => {
            crate::workflow::retire_workflow(&input.id)?;
        }
        _ => unreachable!(),
    }
    if crate::extension_projects::list()?
        .iter()
        .any(|project| project.id == active.project_id)
    {
        crate::extension_projects::remove(&active.project_id)?;
    }
    active.status = ActivationStatus::Retired;
    active.updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .to_string();
    for surface in &mut active.surfaces {
        surface.state = super::extension_activation::ActivationSurfaceState::Skipped;
        surface.detail = "Development activation retired; archive and history retained".into();
    }
    store.record(&active)?;
    crate::capability::service::invalidate_capability_discovery();
    Ok(json!({"retired":true,"changed":true,"receipt":active}))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivationInput {
    pub id: String,
    pub version: String,
    pub candidate_sha256: String,
    pub workspace_root: PathBuf,
}

impl ActivationInput {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        validate_id(&self.id)?;
        crate::extension_contracts::validate_sha256("candidate_sha256", &self.candidate_sha256)?;
        semver::Version::parse(&self.version)?;
        if !self.workspace_root.is_absolute() || !self.workspace_root.is_dir() {
            return Err("activation workspace_root must be an existing absolute directory".into());
        }
        Ok(())
    }

    fn check(
        &self,
        id: &str,
        version: &str,
        hash: &str,
        workspace: &Path,
        candidate: &Path,
        tested: bool,
        confirmed: bool,
    ) -> Result<(), Box<dyn Error>> {
        self.validate()?;
        if id != self.id
            || version != self.version
            || !hash.eq_ignore_ascii_case(&self.candidate_sha256)
        {
            return Err("activation candidate identity changed; inspect and test the intended candidate again".into());
        }
        if !workspace.is_dir() || workspace.canonicalize()? != self.workspace_root.canonicalize()? {
            return Err("activation candidate belongs to a different workspace".into());
        }
        if !tested || !confirmed {
            return Err("activation requires a tested and confirmed candidate".into());
        }
        let metadata = std::fs::metadata(candidate)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 512 * 1024 * 1024 {
            return Err("activation candidate archive is empty or exceeds 512 MiB".into());
        }
        let mut file = File::open(candidate)?;
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&self.candidate_sha256) {
            return Err("activation candidate archive changed; save and test it again".into());
        }
        Ok(())
    }
}

/// Serializes API activation and rollback for this profile/extension. Does not lock source code.
pub(crate) fn operation_lock(
    kind: ActivationKind,
    id: &str,
) -> Result<crate::store::atomic_file::AtomicFileLock, Box<dyn Error>> {
    validate_id(id)?;
    let path = crate::store::paths::agent_home()
        .join("data/extension-lifecycle-locks")
        .join(format!("{}-{id}", kind.as_str()));
    Ok(crate::store::atomic_file::lock(&path)?)
}

pub(crate) fn activate_plugin(input: ActivationInput) -> Result<Value, Box<dyn Error>> {
    input.validate()?;
    let _candidate = candidate_lock("plugin", &input.id)?;
    let draft = crate::plugin_authoring::read(&input.id, &input.version)?;
    let workspace = draft
        .workspace_path
        .as_deref()
        .ok_or("plugin candidate has no workspace identity")?;
    input.check(
        &draft.manifest.id,
        &draft.manifest.version,
        &draft.candidate_sha256,
        workspace,
        &draft.candidate_path,
        draft.tested_at.is_some(),
        draft.confirmed_at.is_some(),
    )?;
    Ok(serde_json::to_value(
        crate::plugin_authoring::activate_pinned_draft(draft)?,
    )?)
}

pub(crate) fn activate_skill(
    input: ActivationInput,
    facts: &[crate::skill::resolver::CapabilityFact],
) -> Result<Value, Box<dyn Error>> {
    input.validate()?;
    let _candidate = candidate_lock("skill", &input.id)?;
    let location = input.workspace_root.to_string_lossy().to_string();
    crate::app::commands::with_skill_location(Some(&location), || {
        let draft =
            crate::skill::authoring::read(&input.id, &input.version).map_err(|e| e.to_string())?;
        let workspace = draft
            .workspace_path
            .as_deref()
            .ok_or("skill candidate has no workspace identity")?;
        input
            .check(
                &draft.manifest.id,
                &draft.manifest.version,
                &draft.candidate_sha256,
                workspace,
                &draft.candidate_path,
                draft.tested_at.is_some(),
                draft.confirmed_at.is_some(),
            )
            .map_err(|e| e.to_string())?;
        let result = crate::skill::authoring::activate(&input.id, &input.version, facts)
            .map_err(|e| e.to_string())?;
        serde_json::to_value(result).map_err(|e| e.to_string())
    })
    .map_err(Into::into)
}

pub(crate) fn activate_workflow(input: ActivationInput) -> Result<Value, Box<dyn Error>> {
    input.validate()?;
    let _candidate = candidate_lock("workflow", &input.id)?;
    let draft = crate::workflow::read_authoring_draft(&input.id, &input.version)?;
    input.check(
        &draft.package_id,
        &draft.version,
        &draft.candidate_sha256,
        draft.authoring_workspace_root(),
        &draft.candidate_path,
        draft.tested_at.is_some(),
        draft.confirmed_at.is_some(),
    )?;
    if !matches!(
        draft.state,
        crate::extension_contracts::ExtensionCandidateState::Confirmed
            | crate::extension_contracts::ExtensionCandidateState::Submitted
    ) || draft.test_report["state"] != "passed"
        || draft.test_report["candidate_sha256"] != draft.candidate_sha256
    {
        return Err("workflow candidate test does not match the confirmed archive".into());
    }
    Ok(serde_json::to_value(
        crate::workflow::activate_authoring_draft(draft)?,
    )?)
}

pub(crate) fn list() -> Result<Value, Box<dyn Error>> {
    let profile = crate::store::paths::profile_name();
    let store = ActivationStore::new(
        crate::store::paths::agent_home().join("data/extension-activations.json"),
    );
    let mut items = store
        .load()?
        .into_values()
        .filter(|r| {
            r.target.profile == profile
                && matches!(
                    r.status,
                    ActivationStatus::Active | ActivationStatus::Partial
                )
        })
        .collect::<Vec<_>>();
    for item in &mut items {
        if item.status == ActivationStatus::Active && !item.development_live() {
            item.status = ActivationStatus::Partial;
        }
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(
        json!({"profile":profile,"activations":items,"runtime_scope":"profile","schema_version":"extension_activation.v1"}),
    )
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RollbackKind {
    Plugin,
    Workflow,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RollbackInput {
    pub kind: RollbackKind,
    pub id: String,
    pub candidate_sha256: String,
    pub workspace_root: PathBuf,
}
pub(crate) fn rollback(input: RollbackInput) -> Result<Value, Box<dyn Error>> {
    crate::extension_contracts::validate_sha256("candidate_sha256", &input.candidate_sha256)?;
    let kind = match input.kind {
        RollbackKind::Plugin => ActivationKind::Plugin,
        RollbackKind::Workflow => ActivationKind::Workflow,
    };
    if !input.workspace_root.is_absolute() || !input.workspace_root.is_dir() {
        return Err("rollback workspace_root must be an existing absolute directory".into());
    }
    let target = super::extension_activation::resolve_activation_target(
        &crate::store::paths::profile_name(),
        &input.workspace_root,
        &[],
        None,
    )?;
    let store = ActivationStore::new(
        crate::store::paths::agent_home().join("data/extension-activations.json"),
    );
    let active = store
        .active_for(&target, kind, &input.id)?
        .filter(|r| r.status == ActivationStatus::Active)
        .ok_or("extension has no active development candidate")?;
    super::extension_activation::ensure_receipt_workspace(&active, &input.workspace_root)?;
    if !active
        .candidate_sha256
        .eq_ignore_ascii_case(&input.candidate_sha256)
    {
        return Err(
            "active candidate changed; inspect the activation receipt before rollback".into(),
        );
    }
    let result = match input.kind {
        RollbackKind::Plugin => {
            crate::plugin_authoring::rollback(&input.id, &input.workspace_root)?
        }
        RollbackKind::Workflow => {
            crate::workflow::rollback_authoring_activation(&input.id, &input.workspace_root)?
        }
    };
    Ok(serde_json::to_value(result)?)
}

pub(crate) fn activation_schema() -> Value {
    json!({"type":"object","properties":{
        "id":{"type":"string","minLength":1,"maxLength":200},
        "version":{"type":"string","minLength":1,"maxLength":80},
        "candidate_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
        "workspace_root":{"type":"string","minLength":1,"maxLength":4096}},
        "required":["id","version","candidate_sha256","workspace_root"],"additionalProperties":false})
}
pub(crate) fn rollback_schema() -> Value {
    json!({"type":"object","properties":{
        "kind":{"enum":["plugin","workflow"]},"id":{"type":"string","minLength":1,"maxLength":200},
        "candidate_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},"workspace_root":{"type":"string","minLength":1,"maxLength":4096}},
        "required":["kind","id","candidate_sha256","workspace_root"],"additionalProperties":false})
}

#[cfg(test)]
#[path = "extension_lifecycle_tests.rs"]
mod tests;
