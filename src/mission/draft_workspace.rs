//! Prepare a host-owned workspace for an existing, unplanned human-confirm
//! scheduled Mission. A preparation receipt is provenance, never authorization.

use super::{MissionStatus, MissionStore, MissionView};
use crate::scheduler::candidate::{self, CandidateReceipt, SourceState};
use crate::scheduler::scheduled_mission::{self, ScheduledDraftTarget};
use crate::store::local_runs::personal_mission_request_store::{
    weixin_native_draft_target, NATIVE_SOURCE_CLIENT,
};
use crate::workspace_lease::WorkspaceLease;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparedWorkspace {
    pub schema_version: String,
    pub mission_id: String,
    pub request_id: String,
    pub expected_plan_revision: u64,
    pub target: ScheduledDraftTarget,
    pub candidate: CandidateReceipt,
    pub candidate_receipt_sha256: String,
    pub source_state: SourceState,
    /// Historical proof of the host's read lease during capture; it is not a
    /// live execution lease and is deliberately released after adoption.
    pub source_lease: WorkspaceLease,
}

pub(crate) fn prepared_workspace_sha256(value: &PreparedWorkspace) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

pub(crate) fn storage_root() -> PathBuf {
    crate::store::paths::agent_home().join("mission-draft-workspaces")
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PreparationIntent {
    schema_version: String,
    mission_id: String,
    request_id: String,
    occurrence_id: String,
    frozen_target_sha256: String,
    source_state: SourceState,
}

fn preparation_intent_path(storage: &Path, mission_id: &str) -> PathBuf {
    storage.join(format!(
        "prepare-{:x}.json",
        Sha256::digest(mission_id.as_bytes())
    ))
}

/// Called under the Mission preparation lock before any candidate allocation.
/// A lost adoption acknowledgement cannot let another request adopt the
/// orphan, and retry cannot silently freeze a different version of the source.
fn record_preparation_intent(path: &Path, intent: &PreparationIntent) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let ordinary = metadata.is_file() && !metadata.file_type().is_symlink();
            #[cfg(windows)]
            let ordinary = {
                use std::os::windows::fs::MetadataExt;
                ordinary && metadata.file_attributes() & 0x400 == 0
            };
            if !ordinary {
                return Err("workspace preparation intent must be an ordinary file".into());
            }
            let existing: PreparationIntent = serde_json::from_slice(&fs::read(path)?)?;
            if &existing != intent {
                return Err("workspace preparation was already recorded for a different request or source state; retained for review".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::store::atomic_file::write_without_backup(path, &serde_json::to_vec(intent)?)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn validate_request(mission_id: &str, expected_plan_revision: u64, request_id: &str) -> Result<()> {
    super::require_id("mission_id", mission_id)?;
    if expected_plan_revision != 0 {
        return Err("workspace preparation requires expected_plan_revision=0".into());
    }
    if !(8..=160).contains(&request_id.len())
        || !request_id
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err("invalid workspace preparation request_id".into());
    }
    Ok(())
}

pub(crate) fn validate_fresh(mission: &MissionView, target: &ScheduledDraftTarget) -> Result<()> {
    if mission.status != MissionStatus::Planned
        || mission.plan_revision != 0
        || !mission.plan_sha256.is_empty()
        || !mission.plan_summary.is_empty()
        || !mission.required_acceptance.is_empty()
        || !mission.proposed_tasks.is_empty()
        || mission.budget.is_some()
        || mission.confirmation.is_some()
        || !mission.tasks.is_empty()
    {
        return Err(
            "workspace preparation requires an unconfirmed, unplanned revision-0 Mission".into(),
        );
    }
    validate_origin(mission, target)?;
    if mission.workspace != target.workspace {
        return Err("Mission workspace no longer equals its frozen scheduled target".into());
    }
    Ok(())
}

fn validate_origin(mission: &MissionView, target: &ScheduledDraftTarget) -> Result<()> {
    let handoff = mission
        .handoff
        .as_ref()
        .ok_or("scheduled Mission handoff missing")?;
    let expected_client = if target.personal_executor.is_some() {
        NATIVE_SOURCE_CLIENT
    } else {
        "scheduler"
    };
    if mission.mission_id != target.mission_id
        || handoff.source_client != expected_client
        || handoff.source_reference != target.occurrence_id
        || (expected_client == "scheduler" && handoff.idempotency_key != target.occurrence_id)
        || mission.title != target.title
        || mission.objective != target.objective
        || mission.acceptance_criteria != target.acceptance_criteria
    {
        return Err("Mission identity does not match the persisted scheduled occurrence".into());
    }
    Ok(())
}

pub(crate) fn is_personal_candidate(mission: &MissionView) -> bool {
    mission
        .handoff
        .as_ref()
        .is_some_and(|handoff| handoff.source_client == NATIVE_SOURCE_CLIENT)
}

pub(crate) fn requires_preparation(mission: &MissionView) -> bool {
    super::is_human_scheduled(mission) || is_personal_candidate(mission)
}

fn resolve_target(mission: &MissionView, live: bool) -> Result<ScheduledDraftTarget> {
    let handoff = mission.handoff.as_ref().ok_or("Mission handoff missing")?;
    if is_personal_candidate(mission) {
        weixin_native_draft_target(mission, live)
    } else {
        scheduled_mission::human_confirm_draft_target(
            &handoff.source_reference,
            &mission.mission_id,
        )
    }
}

pub(crate) fn require_live_personal_candidate(mission: &MissionView) -> Result<()> {
    if is_personal_candidate(mission) {
        let target = weixin_native_draft_target(mission, true)?;
        let executor = target
            .personal_executor
            .as_deref()
            .ok_or("微信开发请求缺少固定的执行器")?;
        if mission
            .tasks
            .iter()
            .any(|task| task.spec.execution.executor != executor)
        {
            return Err("开发任务的执行器必须与原微信请求的会话绑定相同".into());
        }
    }
    Ok(())
}

/// Bind native runtime admission to the same origin that prepared the candidate.
pub(crate) fn require_native_candidate_origin(
    mission: &MissionView,
    proof: &PreparedWorkspace,
) -> Result<()> {
    if is_personal_candidate(mission) {
        let target = weixin_native_draft_target(mission, true)?;
        if target != proof.target || mission.workspace.permission_mode != "workspace_write" {
            return Err(
                "native Weixin runtime authority differs from the confirmed candidate".into(),
            );
        }
    } else if !super::is_human_scheduled(mission) || proof.target.personal_executor.is_some() {
        return Err(
            "native execution requires a persisted scheduler or Weixin candidate Mission".into(),
        );
    }
    Ok(())
}

fn source_path_text(path: &str) -> Result<String> {
    #[cfg(windows)]
    return Ok(crate::workspace_registry::normalize_path(path)?);
    #[cfg(not(windows))]
    Ok(path.into())
}

struct SourceReadLease(WorkspaceLease);

impl SourceReadLease {
    fn acquire(target: &ScheduledDraftTarget, request_id: &str) -> Result<Self> {
        let value = crate::workspace_lease::acquire(&json!({
            "workspace_root":target.workspace.root,
            "project_id":target.project_id,
            "target_id":target.workspace_id,
            "owner_client":"himind-mission-workspace-prepare",
            "owner_session":format!("{}:{request_id}",target.mission_id),
            "mode":"read", "ttl_seconds":3600
        }))?;
        let lease: WorkspaceLease = serde_json::from_value(value["lease"].clone())?;
        if lease.mode != "read" {
            return Err("source snapshot requires a read lease".into());
        }
        Ok(Self(lease))
    }

    fn validate(&self, source: &Path) -> Result<()> {
        let current = crate::workspace_lease::validate_active(&self.0.lease_id, source, "read")?;
        if current != self.0 || current.mode != "read" {
            return Err("source snapshot read lease changed during preparation".into());
        }
        Ok(())
    }
}

impl Drop for SourceReadLease {
    fn drop(&mut self) {
        let _ = crate::workspace_lease::release(&json!({"lease_id":self.0.lease_id}));
    }
}

/// No model request, new Mission, plan confirmation, preauthorization binding,
/// task dispatch or source write occurs here. Ambiguous partial preparations
/// remain on disk and fail closed; the source root is never a fallback.
pub(crate) fn prepare(
    mission_id: &str,
    expected_plan_revision: u64,
    request_id: &str,
) -> Result<MissionView> {
    validate_request(mission_id, expected_plan_revision, request_id)?;
    let store = MissionStore::open_default()?;
    // Exact replay precedes current plan/status checks. It must never refresh
    // source bytes or dispatch again after a lost adoption acknowledgement.
    if let Some(current) = replay(&store, mission_id, request_id)? {
        return Ok(current);
    }
    let original = store.get(mission_id)?;
    let target = resolve_target(&original, true)?;
    let occurrence_id = target.occurrence_id.clone();
    let source = Path::new(&target.workspace.root);
    let storage = storage_root();
    candidate::validate_snapshot_storage(source, &storage)?;
    let intent_path = preparation_intent_path(&storage, mission_id);
    let _request = crate::store::atomic_file::lock(&intent_path)?;
    if let Some(current) = replay(&store, mission_id, request_id)? {
        return Ok(current);
    }
    validate_fresh(&original, &target)?;
    store.require_unplanned_workspace_draft(mission_id)?;
    scheduled_mission::verify_draft_target_registration(&target)?;
    let lease = SourceReadLease::acquire(&target, request_id)?;
    lease.validate(source)?;
    let before = candidate::capture_source_state(source)?;
    record_preparation_intent(
        &intent_path,
        &PreparationIntent {
            schema_version: "mission_workspace_preparation_intent.v1".into(),
            mission_id: mission_id.into(),
            request_id: request_id.into(),
            occurrence_id: occurrence_id.clone(),
            frozen_target_sha256: target.frozen_target_sha256.clone(),
            source_state: before.clone(),
        },
    )?;
    let snapshot = candidate::prepare(source, &storage, &occurrence_id)?;
    let after = candidate::capture_source_state(source)?;
    lease.validate(source)?;
    if before != after
        || snapshot.source_head != after.head
        || snapshot.source_manifest_sha256 != after.manifest_sha256
    {
        return Err(
            "source changed during snapshot preparation; candidate retained without adoption"
                .into(),
        );
    }
    if resolve_target(&original, true)? != target {
        return Err("frozen target changed during workspace preparation".into());
    }
    let receipt = PreparedWorkspace {
        schema_version: "mission_prepared_workspace.v1".into(),
        mission_id: mission_id.into(),
        request_id: request_id.into(),
        expected_plan_revision,
        target,
        candidate_receipt_sha256: format!("{:x}", Sha256::digest(serde_json::to_vec(&snapshot)?)),
        candidate: snapshot,
        source_state: after,
        source_lease: lease.0.clone(),
    };
    candidate::validate_prepared_snapshot(&receipt.candidate, &storage)?;
    validate_initial_prepared_workspace(&receipt)?;
    // This is the only Mission mutation, after comparing the original snapshot.
    store.adopt_prepared_workspace(&original, &receipt)
}

fn replay(store: &MissionStore, mission_id: &str, request_id: &str) -> Result<Option<MissionView>> {
    if let Some(existing) = store.prepared_workspace(mission_id)? {
        if existing.request_id != request_id {
            return Err("Mission workspace was already prepared by a different request".into());
        }
        let current = store.get(mission_id)?;
        validate_prepared_workspace(&current, &existing)?;
        return Ok(Some(current));
    }
    Ok(None)
}

/// Validate provenance only. Callers must still validate the plan, human
/// confirmation, task permission, live execution lease and executor contract.
/// Source drift after adoption is not replayed into the frozen workspace.
pub(crate) fn require_prepared_workspace(
    store: &MissionStore,
    mission: &MissionView,
) -> Result<PreparedWorkspace> {
    let proof = store
        .prepared_workspace(&mission.mission_id)?
        .ok_or("scheduled human-confirm Mission has no prepared independent workspace")?;
    validate_prepared_workspace(mission, &proof)?;
    Ok(proof)
}

pub(crate) fn validate_prepared_workspace(
    mission: &MissionView,
    proof: &PreparedWorkspace,
) -> Result<()> {
    if mission.workspace.execution_mode == "native_tools"
        || proof.target.workspace.execution_mode == "native_tools"
    {
        // Only the host-owned candidate root changes during adoption. Mode,
        // permission and workspace policy must still be the frozen target.
        let mut expected = proof.target.workspace.clone();
        expected.root = mission.workspace.root.clone();
        if mission.workspace != expected {
            return Err("native workspace policy differs from its frozen scheduled target".into());
        }
    }
    if proof.schema_version != "mission_prepared_workspace.v1"
        || proof.mission_id != mission.mission_id
        || proof.expected_plan_revision != 0
        || proof.candidate_receipt_sha256
            != format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&proof.candidate)?)
            )
        || proof.candidate.occurrence_id != proof.target.occurrence_id
        || !crate::workspace_registry::paths_equal(
            &proof.candidate.source_root,
            &proof.target.workspace.root,
        )
        || !crate::workspace_registry::paths_equal(
            &proof.candidate.candidate_root,
            &mission.workspace.root,
        )
        || proof.source_state.head != proof.candidate.source_head
        || proof.source_state.manifest_sha256 != proof.candidate.source_manifest_sha256
        || proof.source_lease.mode != "read"
        || !crate::workspace_registry::paths_equal(
            &source_path_text(&proof.source_lease.workspace_root)?,
            &proof.target.workspace.root,
        )
        || proof.source_lease.project_id != proof.target.project_id
        || proof.source_lease.target_id != proof.target.workspace_id
        || proof.source_lease.owner_client != "himind-mission-workspace-prepare"
        || proof.source_lease.owner_session != format!("{}:{}", proof.mission_id, proof.request_id)
    {
        return Err("prepared workspace receipt does not match the current Mission".into());
    }
    validate_request(
        &proof.mission_id,
        proof.expected_plan_revision,
        &proof.request_id,
    )?;
    validate_origin(mission, &proof.target)?;
    if resolve_target(mission, false)? != proof.target {
        return Err("prepared workspace does not match its frozen origin".into());
    }
    candidate::validate_prepared_snapshot(&proof.candidate, &storage_root())?;
    Ok(())
}

pub(crate) fn validate_initial_prepared_workspace(proof: &PreparedWorkspace) -> Result<()> {
    candidate::validate_initial_snapshot(&proof.candidate)
}

/// Exercise production dispatch with the existing isolated, confirmed Mission
/// fixture. This test-only callback exposes neither a Runner owner nor a permit.
#[cfg(all(test, windows))]
pub(crate) fn with_codex_dispatch_fixture(
    check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
) {
    tests::with_codex_dispatch_fixture(check);
}

/// A fresh native Mission and frozen occurrence are created together before
/// preparation or planning. No legacy confirmation is edited into native mode.
#[cfg(all(test, windows))]
pub(crate) fn with_native_codex_dispatch_fixture(
    check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
) {
    tests::with_codex_dispatch_fixture_mode(true, check);
}

/// Exercise ACP through a plan confirmed by the same production entry gates.
/// Only the transport is synthetic; no authority record is rewritten afterward.
#[cfg(all(test, windows))]
pub(crate) fn with_native_acp_dispatch_fixture(
    provider: &str,
    check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
) {
    assert!(matches!(provider, "acp.claude" | "acp.opencode"));
    tests::with_provider_dispatch_fixture(true, provider, check);
}

/// Shared process fixture only; this creates no production authority or state.
#[cfg(all(test, windows))]
pub(crate) fn codex_candidate_cli_fixture(
    home: &Path,
    workspace: &Path,
    report: &serde_json::Value,
) -> PathBuf {
    tests::codex_candidate_cli_fixture(home, workspace, report)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};
    use std::fs;

    struct Environment {
        home: PathBuf,
        source: PathBuf,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        mission_id: String,
    }

    impl Environment {
        fn fixture() -> Self {
            Self::fixture_mode(false)
        }

        fn fixture_mode(native_tools: bool) -> Self {
            let home =
                std::env::temp_dir().join(format!("mission-workspace-{}", rand::random::<u64>()));
            let source = home.join("user source");
            fs::create_dir_all(&source).unwrap();
            let git = |args: &[&str]| {
                let output = crate::runtime::process::hidden_command("git")
                    .arg("-C")
                    .arg(&source)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            fs::write(source.join(".gitignore"), "target/\n").unwrap();
            fs::write(source.join("tracked.txt"), "original\n").unwrap();
            git(&["init", "--quiet"]);
            git(&["add", "."]);
            git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ]);
            fs::write(source.join("tracked.txt"), "user dirty edit\n").unwrap();
            fs::write(source.join("new.txt"), "untracked\n").unwrap();
            fs::create_dir(source.join("target")).unwrap();
            fs::write(source.join("target/ignored.bin"), "ignored").unwrap();
            let registry = home.join("registry.json");
            let previous = [
                ("HIMIND_AGENT_HOME", home.as_os_str().to_owned()),
                (
                    "HIMIND_WORKSPACE_REGISTRY_FILE",
                    registry.as_os_str().to_owned(),
                ),
            ]
            .into_iter()
            .map(|(name, value)| {
                let old = std::env::var_os(name);
                std::env::set_var(name, value);
                (name, old)
            })
            .collect();
            fs::write(
                registry,
                serde_json::to_vec(&crate::workspace_registry::Registry {
                    projects: vec![crate::workspace_registry::RegistryProject {
                        id: "project".into(),
                        name: "测试项目".into(),
                        ..Default::default()
                    }],
                    workspaces: vec![crate::workspace_registry::RegistryWorkspace {
                        id: "workspace".into(),
                        project_id: "project".into(),
                        path: source.to_string_lossy().into_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .unwrap(),
            )
            .unwrap();
            let store = MissionStore::open_default().unwrap();
            let source_root =
                source_path_text(&source.canonicalize().unwrap().to_string_lossy()).unwrap();
            let workspace = super::super::MissionWorkspace {
                execution_mode: if native_tools {
                    "native_tools".into()
                } else {
                    String::new()
                },
                root: source_root.clone(),
                permission_mode: if native_tools {
                    "full_access".into()
                } else {
                    "workspace_write".into()
                },
                adjustment_mode: super::super::MissionAdjustmentMode::ConfirmChanges,
                read_scope: if native_tools {
                    vec![".".into()]
                } else {
                    vec![]
                },
                write_scope: if native_tools {
                    vec![".".into()]
                } else {
                    vec![]
                },
            };
            let mission = store
                .create(&super::super::MissionCreateInput {
                    title: "定时修复".into(),
                    objective: "动画反馈优化".into(),
                    workspace,
                    acceptance_criteria: vec!["动态 spinner".into()],
                })
                .unwrap();
            let handoff = json!({"idempotency_key":"occurrence-workspace","source_client":"scheduler","source_reference":"occurrence-workspace","source_message_refs":[],"context_summary":"","request_sha256":"a".repeat(64),"received_at":"2026-11-21T00:00:00Z"});
            Connection::open(home.join("mission-runs.sqlite3"))
                .unwrap()
                .execute(
                    "UPDATE mission_runs SET status='planned',handoff_json=?2 WHERE mission_id=?1",
                    params![mission.mission_id, handoff.to_string()],
                )
                .unwrap();
            let mut raw = json!({"workspace_id":"workspace","workspace_root":source_root,"input":{"project_id":"project","title":"定时修复","objective":"动画反馈优化","acceptance_criteria":["动态 spinner"],"approval_policy":"human_confirm"}});
            if native_tools {
                raw["input"]["execution_mode"] = json!("native_tools");
                raw["input"]["permission_mode"] = json!("full_access");
            }
            let occurrence = Connection::open(home.join("schedule-occurrences.sqlite3")).unwrap();
            occurrence.execute_batch("CREATE TABLE scheduled_mission(
                cursor INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,
                schedule_id TEXT NOT NULL,trigger TEXT NOT NULL DEFAULT 'automatic',
                scheduled_at INTEGER,recorded_at INTEGER NOT NULL DEFAULT 0,covered_until INTEGER,
                status TEXT NOT NULL,frozen_target TEXT NOT NULL,mission_id TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',result_json TEXT NOT NULL DEFAULT '{}')").unwrap();
            occurrence.execute("INSERT INTO scheduled_mission(id,schedule_id,status,frozen_target,mission_id) VALUES('occurrence-workspace','schedule-spinner','created',?1,?2)",params![raw.to_string(),mission.mission_id]).unwrap();
            Self {
                home,
                source,
                previous,
                mission_id: mission.mission_id,
            }
        }
        fn store(&self) -> MissionStore {
            MissionStore::open_default().unwrap()
        }
        fn raw(&self) -> Connection {
            Connection::open(self.home.join("mission-runs.sqlite3")).unwrap()
        }
    }
    impl Drop for Environment {
        fn drop(&mut self) {
            for (name, value) in &self.previous {
                if let Some(value) = value {
                    std::env::set_var(name, value)
                } else {
                    std::env::remove_var(name)
                }
            }
        }
    }

    #[test]
    fn existing_mission_dirty_source_prepare_replay_and_source_drift() {
        let _env = crate::store::paths::test_env_lock();
        let env = Environment::fixture();
        let before = candidate::capture_source_state(&env.source).unwrap();
        let original = env.store().get(&env.mission_id).unwrap();
        let prepared = prepare(&env.mission_id, 0, "prepare-request-1").unwrap();
        assert_eq!(prepared.mission_id, original.mission_id);
        assert_eq!(prepared.status, MissionStatus::Planned);
        assert_eq!(prepared.plan_revision, 0);
        assert!(prepared.plan_sha256.is_empty());
        assert_eq!(prepared.assignment, original.assignment);
        assert_eq!(prepared.handoff, original.handoff);
        assert!(
            prepared.confirmation.is_none()
                && prepared.tasks.is_empty()
                && prepared.proposed_tasks.is_empty()
        );
        assert_ne!(prepared.workspace.root, original.workspace.root);
        let root = Path::new(&prepared.workspace.root);
        assert!(root.join(".git").is_dir());
        assert!(!root.join("target").exists());
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "user dirty edit\n"
        );
        assert_eq!(
            candidate::capture_source_state(&env.source).unwrap(),
            before
        );
        let proof = require_prepared_workspace(&env.store(), &prepared).unwrap();
        assert!(proof.source_state.dirty);
        assert!(crate::workspace_lease::validate_active(
            &proof.source_lease.lease_id,
            &env.source,
            "read"
        )
        .is_err());
        fs::write(root.join("tracked.txt"), "candidate modification\n").unwrap();
        fs::write(env.source.join("tracked.txt"), "later source edit\n").unwrap();
        assert_eq!(
            prepare(&env.mission_id, 0, "prepare-request-1").unwrap(),
            prepared
        );
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "candidate modification\n"
        );
        assert!(prepare(&env.mission_id, 0, "different-request").is_err());
        let count: i64 = env
            .raw()
            .query_row(
                "SELECT COUNT(*) FROM mission_events WHERE event_type='mission_workspace_prepared'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let missions: i64 = env
            .raw()
            .query_row("SELECT COUNT(*) FROM mission_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(missions, 1);
    }

    #[test]
    fn interrupted_adoption_requires_original_request_and_original_source_state() {
        let _env = crate::store::paths::test_env_lock();
        let env = Environment::fixture();
        let target =
            scheduled_mission::human_confirm_draft_target("occurrence-workspace", &env.mission_id)
                .unwrap();
        let base = candidate::capture_source_state(&env.source).unwrap();
        let storage = storage_root();
        fs::create_dir_all(&storage).unwrap();
        let intent = preparation_intent_path(&storage, &env.mission_id);
        record_preparation_intent(
            &intent,
            &PreparationIntent {
                schema_version: "mission_workspace_preparation_intent.v1".into(),
                mission_id: env.mission_id.clone(),
                request_id: "prepare-request-1".into(),
                occurrence_id: target.occurrence_id.clone(),
                frozen_target_sha256: target.frozen_target_sha256,
                source_state: base,
            },
        )
        .unwrap();
        let orphan = candidate::prepare(&env.source, &storage, &target.occurrence_id).unwrap();
        assert!(prepare(&env.mission_id, 0, "prepare-request-2").is_err());
        let source = env.source.join("tracked.txt");
        let frozen = fs::read(&source).unwrap();
        fs::write(&source, b"later edit").unwrap();
        assert!(prepare(&env.mission_id, 0, "prepare-request-1").is_err());
        assert!(env
            .store()
            .prepared_workspace(&env.mission_id)
            .unwrap()
            .is_none());
        fs::write(&source, frozen).unwrap();
        let recovered = prepare(&env.mission_id, 0, "prepare-request-1").unwrap();
        assert_eq!(recovered.workspace.root, orphan.candidate_root);
        assert_eq!(
            env.store()
                .prepared_workspace(&env.mission_id)
                .unwrap()
                .unwrap()
                .candidate,
            orphan
        );
    }

    #[test]
    fn preplan_contract_claims_and_actual_occurrence_rejections_do_not_rebind() {
        let _env = crate::store::paths::test_env_lock();
        let env = Environment::fixture();
        let original = env.store().get(&env.mission_id).unwrap();
        assert!(prepare(&env.mission_id, 1, "prepare-request-1").is_err());
        assert!(prepare(&env.mission_id, 0, "bad id").is_err());
        env.raw()
            .execute(
                "UPDATE mission_runs SET plan_json=?2 WHERE mission_id=?1",
                params![env.mission_id, "{\"not\":\"a plan\"}"],
            )
            .unwrap();
        assert!(prepare(&env.mission_id, 0, "prepare-request-1").is_err());
        env.raw()
            .execute(
                "UPDATE mission_runs SET plan_json='{}' WHERE mission_id=?1",
                [&env.mission_id],
            )
            .unwrap();
        env.raw().execute("INSERT INTO mission_workspace_claims(workspace_key,mission_id,task_id,run_id,acquired_at) VALUES('claim',?1,'task','run','now')",[&env.mission_id]).unwrap();
        assert!(prepare(&env.mission_id, 0, "prepare-request-1").is_err());
        env.raw()
            .execute("DELETE FROM mission_workspace_claims", [])
            .unwrap();
        let occurrence = Connection::open(env.home.join("schedule-occurrences.sqlite3")).unwrap();
        occurrence
            .execute(
                "UPDATE scheduled_mission SET mission_id='another-mission'",
                [],
            )
            .unwrap();
        assert!(prepare(&env.mission_id, 0, "prepare-request-1").is_err());
        assert_eq!(
            env.store().get(&env.mission_id).unwrap().workspace,
            original.workspace
        );
        assert!(env
            .store()
            .prepared_workspace(&env.mission_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn prepared_scheduled_mission_binds_confirmation_and_replays_frozen_diff() {
        let _env = crate::store::paths::test_env_lock();
        let env = Environment::fixture();
        let store = env.store();
        let id = env.mission_id.as_str();
        // This is a Store integration fixture. Only seed the prior role
        // assignment; preparation and every subsequent state use host APIs.
        let assignment = json!({
            "roles":[{"role_id":"reviewer", "executor":crate::runtime::PROVIDER_CODEX,
                "model":"cli:codex:gpt-6.1-sol"}],
            "task_roles":[], "applied_by":"fixture", "applied_at":"2026-11-21T00:00:00Z", "recommended":false,
        });
        env.raw()
            .execute(
                "UPDATE mission_runs SET assignment_json=?2 WHERE mission_id=?1",
                params![id, assignment.to_string()],
            )
            .unwrap();
        let proposal: super::super::MissionPlanProposal = serde_json::from_value(json!({
            "summary":"Make extension build activity visible", "required_acceptance":["Spinner moves"],
            "budget":{"max_rounds":8,"max_minutes":10,"max_repair_attempts":0},
            "tasks":[{"id":"fix", "title":"Animate the spinner", "read_paths":["tracked.txt"],
                "write_paths":["tracked.txt"], "required_checks":["git diff --check"],
                "acceptance_criteria":["Spinner moves"], "execution":{"role_id":"implementer",
                    "executor":crate::runtime::PROVIDER_CODEX,"model":"cli:codex:gpt-6.1-sol"}}],
        })).unwrap();
        assert!(store
            .propose_plan(id, &proposal)
            .unwrap_err()
            .to_string()
            .contains("independent workspace"));
        let prepared = prepare(id, 0, "prepare-proof-integration").unwrap();
        let proof = require_prepared_workspace(&store, &prepared).unwrap();
        let receipt_sha = prepared_workspace_sha256(&proof).unwrap();
        assert_eq!(proof.target.occurrence_id, "occurrence-workspace");
        assert_eq!(prepared.mission_id, id);
        let planned = store.propose_plan(id, &proposal).unwrap();
        assert_eq!(planned.plan_revision, 1);
        let ordinary_hash = super::super::contract::plan_hash_for_workspace(
            id,
            &planned.workspace,
            &planned.acceptance_criteria,
            &proposal,
        )
        .unwrap();
        assert_ne!(ordinary_hash, planned.plan_sha256);
        let confirm = |hash: &str| {
            store.confirm_plan(
                id,
                hash,
                &["fix".into()],
                &["tracked.txt".into()],
                &[],
                &[],
                "fixture-user",
            )
        };
        assert!(confirm(&ordinary_hash).is_err());
        let root = Path::new(&planned.workspace.root);
        let changed = root.join("tracked.txt");
        let frozen = fs::read(&changed).unwrap();
        fs::write(&changed, b"drift before confirmation\n").unwrap();
        assert!(confirm(&planned.plan_sha256)
            .unwrap_err()
            .to_string()
            .contains("before initial confirmation"));
        fs::write(&changed, &frozen).unwrap();
        let active = confirm(&planned.plan_sha256).unwrap();
        assert_eq!(active.status, MissionStatus::Active);
        let snapshot = store.snapshot(id, 0).unwrap();
        let confirmation = snapshot
            .events
            .iter()
            .find(|event| event.event_type == "plan_confirmed")
            .unwrap();
        assert_eq!(
            confirmation.payload["prepared_workspace_sha256"],
            receipt_sha
        );
        assert!(store
            .begin_task_attempt_in_workspace(
                id,
                "fix",
                "fixture-implementation",
                Some(&proof.target.workspace.root)
            )
            .unwrap_err()
            .to_string()
            .contains("outside its prepared workspace"));
        assert!(store.mission_workspace_claims(id).unwrap().is_empty());
        let lease =
            crate::workspace_lease::RuntimeLeaseGuard::acquire(root, "fixture-final-review", 120)
                .unwrap();
        let running = store
            .begin_task_attempt_in_workspace(
                id,
                "fix",
                "fixture-implementation",
                Some(&planned.workspace.root),
            )
            .unwrap();
        let task = &running.tasks[0];
        assert!(!store
            .require_scheduled_claim_authority(&running, &proof, task)
            .unwrap());
        let mut stale = running.clone();
        stale.plan_revision += 1;
        assert!(store
            .require_scheduled_claim_authority(&stale, &proof, task)
            .is_err());
        let mut other_occurrence = proof.clone();
        other_occurrence.target.occurrence_id.push_str("-other");
        assert!(store
            .require_scheduled_claim_authority(&running, &other_occurrence, task)
            .is_err());
        // The correct run id and directory alone do not make this a claim
        // owned by the current task. Restore the row before normal review.
        let raw = env.raw();
        raw.execute(
            "UPDATE mission_workspace_claims SET task_id='other' WHERE run_id='fixture-implementation'",
            [],
        )
        .unwrap();
        assert!(store
            .require_scheduled_claim_authority(&running, &proof, task)
            .is_err());
        raw.execute(
            "UPDATE mission_workspace_claims SET task_id='fix', execution_root=?1
             WHERE run_id='fixture-implementation'",
            [&proof.target.workspace.root],
        )
        .unwrap();
        assert!(store
            .require_scheduled_claim_authority(&running, &proof, task)
            .is_err());
        raw.execute(
            "UPDATE mission_workspace_claims SET execution_root=?1 WHERE run_id='fixture-implementation'",
            [&planned.workspace.root],
        )
        .unwrap();
        drop(raw);
        fs::write(&changed, b"completed change\n").unwrap();
        store
            .await_task_verification(id, "fix", "fixture-implementation", "ready")
            .unwrap();
        store
            .begin_verification_attempt(id, "fix", "fixture-review")
            .unwrap();
        let check = crate::runtime::process::hidden_command("git")
            .current_dir(root)
            .args(["-c", "core.longpaths=true", "diff", "--check"])
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        let verified = store.append_event(id,"host_verification_checked","fix","fixture independent verification",json!({
            "passed":true,"plan_sha256":planned.plan_sha256,"implementation_run_id":"fixture-implementation",
            "verification_run_id":"fixture-review",
        })).unwrap();
        let evidence = vec![
            format!("mission-event:{}", verified.event_id),
            "local-run:fixture-review".into(),
        ];
        let checkpoint = crate::development_checkpoint::prepare_isolated_mission(
            &json!({
                "workspace_root":planned.workspace.root,"project_id":proof.target.project_id,
                "target_id":proof.target.workspace_id,"tests":["git diff --check"],
                "created_by":{"client":"scheduler","session_id":id,"lease_id":lease.lease_id()},
            }),
            &proof,
        )
        .unwrap();
        let terminal = store
            .record_verification_result_with_checkpoint(
                id,
                "fix",
                "fixture-implementation",
                "fixture-review",
                true,
                &evidence,
                "",
                Some(&checkpoint),
            )
            .unwrap();
        assert_eq!(terminal.status, MissionStatus::Completed);
        assert!(store
            .require_scheduled_claim_authority(&running, &proof, task)
            .is_err());
        assert_eq!(
            prepare(id, 0, "prepare-proof-integration").unwrap().status,
            MissionStatus::Completed
        );
        let frozen_completion = store.scheduled_completion_preparation(id).unwrap().unwrap();
        let diff = &frozen_completion["checkpoint"]["artifacts"][0];
        assert_eq!(diff["workspace_receipt_sha256"], receipt_sha);
        assert_eq!(diff["changed_paths"], json!(["tracked.txt"]));
        assert_eq!(diff["occurrence_id"], proof.target.occurrence_id);
        let diff_path = diff["uri"].as_str().unwrap();
        let bytes = fs::read(diff_path).unwrap();
        assert_eq!(diff["sha256"], format!("{:x}", Sha256::digest(&bytes)));
        assert!(String::from_utf8_lossy(&bytes).contains("-user dirty edit\n+completed change"));
        assert_eq!(fs::read(env.source.join("tracked.txt")).unwrap(), frozen);
        drop(lease);
        let recovery = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            root,
            "fixture-restarted-review",
            120,
        )
        .unwrap();
        let publish = || {
            super::super::completion::publish(&terminal, &frozen_completion, recovery.lease_id())
        };
        let published = publish().unwrap();
        assert_eq!(publish().unwrap(), published);
        assert_eq!(published["occurrence_id"], proof.target.occurrence_id);
        assert_eq!(published["artifacts"][1], *diff);
        assert_eq!(fs::read(diff_path).unwrap(), bytes);
        fs::write(diff_path, b"tampered frozen patch").unwrap();
        assert!(publish().is_err());
    }

    #[cfg(windows)]
    pub(super) fn codex_candidate_cli_fixture(
        home: &Path,
        workspace: &Path,
        report: &serde_json::Value,
    ) -> PathBuf {
        let fixture = home.join("codex-provenance-fixture");
        fs::create_dir_all(&fixture).unwrap();
        let disabled = [
            "apps",
            "plugins",
            "hooks",
            "multi_agent",
            "multi_agent_v2",
            "browser_use",
            "browser_use_external",
            "browser_use_full_cdp_access",
            "computer_use",
            "in_app_browser",
            "in_app_chat",
            "image_generation",
            "goals",
            "memories",
            "skill_search",
            "skill_mcp_dependency_install",
            "workspace_dependencies",
            "view_image",
            "default_mode_request_user_input",
        ];
        let mut features = serde_json::Map::new();
        for name in disabled {
            features.insert(name.into(), json!(false));
        }
        for name in ["skip_host_skill_discovery", "shell_tool", "unified_exec"] {
            features.insert(name.into(), json!(true));
        }
        fs::write(
            fixture.join("features.txt"),
            features
                .keys()
                .map(|name| format!("{name} stable true\n"))
                .collect::<String>(),
        )
        .unwrap();
        let canonical = workspace.canonicalize().unwrap();
        let mut projects = serde_json::Map::new();
        projects.insert(
            canonical.to_str().unwrap().into(),
            json!({"trust_level":"untrusted"}),
        );
        let config_response = json!({"id":2,"result":{
            "config":{
                "features":features,"model":"gpt-6.1-sol","model_provider":"fixture-provider",
                "approval_policy":"never","sandbox_mode":"workspace-write","web_search":"disabled","notify":[],
                "sandbox_workspace_write":{"network_access":false,"writable_roots":[],
                    "exclude_tmpdir_env_var":true,"exclude_slash_tmp":true},
                "apps":{"_default":{"enabled":false}},"plugins":{"_default":{"enabled":false}},
                "windows":{"sandbox":"unelevated"},"mcp_servers":{},"project_doc_max_bytes":0,
                "allow_login_shell":false,"shell_environment_policy":{"inherit":"core",
                    "ignore_default_excludes":false,"set":{},"exclude":[],"include_only":null,
                    "filters":null,"experimental_use_profile":false},"projects":projects,
            },
            "origins":{
                "model":{"name":{"type":"user"},"version":format!("sha256:{}","a".repeat(64))},
                "agents.enabled":{"name":{"type":"sessionFlags"},"version":"fixture"},
                "tools.update_plan.enabled":{"name":{"type":"sessionFlags"},"version":"fixture"},
                "tools.experimental_request_user_input.enabled":{"name":{"type":"sessionFlags"},"version":"fixture"},
            },
        }});
        fs::write(
            fixture.join("config-response.json"),
            serde_json::to_vec(&config_response).unwrap(),
        )
        .unwrap();
        fs::write(
            fixture.join("final.json"),
            serde_json::to_vec(report).unwrap(),
        )
        .unwrap();
        let mut read_only_response = config_response.clone();
        read_only_response["result"]["config"]["sandbox_mode"] = json!("read-only");
        fs::write(
            fixture.join("config-read-only-response.json"),
            serde_json::to_vec(&read_only_response).unwrap(),
        )
        .unwrap();
        let source = fixture.join("candidate-provenance-cli.rs");
        fs::write(
        &source,
        r###"
use std::{
    env, fs,
    io::{BufRead, Read, Write},
    path::Path,
};
fn record(root: &Path, operation: &str) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("calls.txt"))
        .unwrap();
    writeln!(file, "{operation}").unwrap();
}
fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let read_only = args.iter().any(|arg| arg == "sandbox_mode=\"read-only\"");
    let executable = env::current_exe().unwrap();
    let root = executable.parent().unwrap();
    if args == ["--version"] {
        record(root, "version");
        println!("codex-cli 0.169.0-provenance-fixture");
        return;
    }
    let native_tools = root.join("native-tools-fixture").exists();
    let scheduled_model_response = root.join("model-list-response.json");
    if native_tools && args.iter().any(|arg| arg == "exec") && args != ["exec", "--help"] {
        assert!(!args.iter().any(|arg| arg == "--strict-config"));
        assert!(!args.iter().any(|arg| arg.contains("mcp_servers")));
        fs::write(root.join("native-args.txt"), args.join("\n")).unwrap();
        let sandbox = &args.windows(2).find(|pair| pair[0] == "-s").unwrap()[1];
        assert!(sandbox == "danger-full-access" || sandbox == "read-only");
        let native_review = sandbox == "read-only";
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input).unwrap();
        assert!(!input.is_empty());
        record(root, if native_review { "native-review" } else { "native-exec" });
        fs::write(root.join("native-ready"), b"fixture process reached native execution").unwrap();
        while root.join("native-wait-before-write").exists() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Synthetic CLI fixture, not a native model: these actual filesystem
        // changes verify dispatch routes to a tools-capable owned process.
        let cwd = env::current_dir().unwrap();
        if !native_review {
            fs::write(cwd.join("tracked.txt"), b"native fixture implementation\n").unwrap();
            fs::write(cwd.join("native-created.mjs"), b"export const nativeFixture = true;\n").unwrap();
        }
        let report = if native_review && root.join("verify-final.json").is_file() {
            "verify-final.json"
        } else { "final.json" };
        let text = fs::read_to_string(root.join(report)).unwrap();
        let result = &args.windows(2).find(|pair| pair[0] == "-o").unwrap()[1];
        fs::write(result, &text).unwrap();
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r");
        // Implementation and review are independent native launches with distinct
        // provider sessions. The usage ledger rejects a reused launch identity.
        let pid = std::process::id();
        println!(r#"{{"type":"thread.started","thread_id":"native-dispatch-fixture-{pid}"}}"#);
        println!(r#"{{"type":"turn.started","turn_id":"native-dispatch-turn"}}"#);
        if !native_review {
            println!(r#"{{"type":"item.completed","item":{{"id":"fixture-write","type":"file_change","status":"completed","changes":[{{"path":"native-created.mjs","kind":"add"}}]}}}}"#);
        }
        println!(r#"{{"type":"item.completed","item":{{"id":"final","type":"agent_message","text":"{escaped}"}}}}"#);
        println!(r#"{{"type":"turn.completed","usage":{{"input_tokens":2,"output_tokens":1}}}}"#);
        std::io::stdout().flush().unwrap();
        return;
    }
    if args == ["debug", "models", "--bundled"] {
        record(root, "debug/models");
        // This synthetic executor supports direct tools. Real native catalogs
        // are verified separately and may reject the same model identifier.
        let catalog = if scheduled_model_response.is_file() {
            r#"{"models":[{"slug":"fixture","tool_mode":"direct"}]}"#
        } else {
            r#"{"models":[{"slug":"gpt-6.1-sol","tool_mode":"direct"}]}"#
        };
        println!("{catalog}");
        return;
    }
    if args == ["exec", "--help"] {
        record(root, "help");
        println!("--ignore-rules --ephemeral --strict-config --json --output-schema --skip-git-repo-check --sandbox --model");
        return;
    }
    if args == ["features", "list"] {
        record(root, "features");
        print!("{}", fs::read_to_string(root.join("features.txt")).unwrap());
        return;
    }
    if args.iter().any(|arg| arg == "app-server") {
        assert!(args.iter().any(|arg| arg == "--stdio"));
        for line in std::io::stdin().lock().lines() {
            let line = line.unwrap();
            if line.contains(r#""method":"initialize""#) {
                println!(r#"{{"id":1,"result":{{"userAgent":"candidate-provenance-fixture"}}}}"#);
            } else if line.contains(r#""method":"initialized""#) {
                continue;
            } else if scheduled_model_response.is_file() && line.contains(r#""method":"model/list""#) {
                record(root, "model/list");
                println!("{}", fs::read_to_string(&scheduled_model_response).unwrap());
            } else if line.contains(r#""method":"config/read""#) {
                record(root, "config/read");
                println!(
                    "{}",
                    fs::read_to_string(root.join(if read_only {
                        "config-read-only-response.json"
                    } else {
                        "config-response.json"
                    }))
                    .unwrap()
                );
            } else {
                panic!("unexpected policy request");
            }
            std::io::stdout().flush().unwrap();
        }
        return;
    }
    assert!(
        args.iter().any(|arg| arg == "exec"),
        "unexpected CLI invocation"
    );
    assert!(args.iter().any(|arg| arg == "--strict-config"));
    assert!(args.iter().any(|arg| arg == "--json"));
    assert_eq!(args.last().map(String::as_str), Some("-"));
    let schema = &args
        .windows(2)
        .find(|pair| pair[0] == "--output-schema")
        .expect("native schema missing")[1];
    fs::copy(schema, root.join("schema-seen.json")).unwrap();
    let result = &args
        .windows(2)
        .find(|pair| pair[0] == "-o")
        .expect("final output path missing")[1];
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    assert!(!input.is_empty());
    record(root, "exec");
    fs::write(
        root.join("execution-workspace.txt"),
        env::current_dir().unwrap().to_str().unwrap(),
    )
    .unwrap();
    if !read_only && root.join("modify-candidate-on-write").exists() {
        fs::write(
            env::current_dir().unwrap().join("tracked.txt"),
            b"continuation implementation change\n",
        )
        .unwrap();
    }
    let text = fs::read_to_string(root.join("final.json")).unwrap();
    fs::write(result, &text).unwrap();
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    let session = if read_only {
        "candidate-provenance-review-fixture"
    } else {
        "candidate-provenance-fixture"
    };
    println!(r#"{{"type":"thread.started","thread_id":"{session}"}}"#);
    println!(
        r#"{{"type":"item.completed","item":{{"id":"final","type":"agent_message","text":"{escaped}"}}}}"#
    );
    println!(r#"{{"type":"turn.completed","usage":{{"input_tokens":2,"output_tokens":1}}}}"#);
    std::io::stdout().flush().unwrap();
}
"###,
    )
    .unwrap();
        let executable = fixture.join("candidate-provenance-cli.exe");
        let built = crate::runtime::process::hidden_command("rustc")
            .arg(&source)
            .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
            .arg(&executable)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        fixture
    }

    /// Share only the prepared Mission and legacy-route sentinel with app tests.
    /// All preparation/confirmation writes use the same host APIs as this module.
    #[cfg(windows)]
    pub(super) fn with_codex_dispatch_fixture(
        check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
    ) {
        with_codex_dispatch_fixture_mode(false, check);
    }

    #[cfg(windows)]
    pub(super) fn with_codex_dispatch_fixture_mode(
        native_tools: bool,
        check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
    ) {
        with_provider_dispatch_fixture(native_tools, crate::runtime::PROVIDER_CODEX, check);
    }

    #[cfg(windows)]
    pub(super) fn with_provider_dispatch_fixture(
        native_tools: bool,
        provider: &str,
        check: impl FnOnce(&MissionStore, &MissionView, &Path, &Path),
    ) {
        struct RestoreCodex([(&'static str, Option<std::ffi::OsString>); 2]);
        impl Drop for RestoreCodex {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    if let Some(value) = value {
                        std::env::set_var(name, value);
                    } else {
                        std::env::remove_var(name);
                    }
                }
            }
        }

        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::fixture_mode(native_tools);
        let _restore = RestoreCodex([
            (
                "HIMIND_CODEX_EXECUTABLE",
                std::env::var_os("HIMIND_CODEX_EXECUTABLE"),
            ),
            (
                "HIMIND_CODEX_TIMEOUT_SECONDS",
                std::env::var_os("HIMIND_CODEX_TIMEOUT_SECONDS"),
            ),
        ]);
        if native_tools {
            std::env::remove_var("HIMIND_CODEX_TIMEOUT_SECONDS");
        }
        let store = env.store();
        let id = env.mission_id.as_str();
        let model = match provider {
            "personal.codex" => "cli:codex:gpt-6.1-sol",
            "acp.claude" => "acp:claude:fixture-model",
            "acp.opencode" => "acp:opencode:fixture-model",
            _ => panic!("unsupported synthetic provider"),
        };
        let assignment = json!({
            "roles":[{"role_id":"implementer","executor":provider,"model":model},
                {"role_id":"reviewer","executor":provider,
                "model":model}],
            "task_roles":[],"applied_by":"fixture","applied_at":"2026-11-22T00:00:00Z",
            "recommended":false,
        });
        env.raw()
            .execute(
                "UPDATE mission_runs SET assignment_json=?2 WHERE mission_id=?1",
                params![id, assignment.to_string()],
            )
            .unwrap();
        prepare(id, 0, "prepare-app-private-dispatch").unwrap();
        let mut proposal: super::super::MissionPlanProposal = serde_json::from_value(json!({
            "summary":"Exercise the real scheduled implementation route",
            "required_acceptance":["Keep the confirmed boundary"],
            "budget":{"max_rounds":8,"max_minutes":10,"max_repair_attempts":0},
            "tasks":[{"id":"fix","title":"Exercise dispatch","objective":"Use only this isolated fixture",
                "read_paths":["tracked.txt"],"write_paths":["tracked.txt"],
                "required_checks":["git diff --check"],
                "acceptance_criteria":["Keep the confirmed boundary"],
                "execution":{"role_id":"implementer","executor":provider,
                    "model":model}}],
        })).unwrap();
        if native_tools {
            proposal.tasks[0].read_paths = vec![".".into()];
            proposal.tasks[0].write_paths = vec![".".into()];
            proposal.tasks[0].required_checks = vec![
                if provider == crate::runtime::PROVIDER_CODEX {
                    "node --check native-created.mjs".into()
                } else {
                    "node --test native-created.test.mjs".into()
                },
                "git diff --check".into(),
            ];
            proposal.budget.max_repair_attempts = 1;
        }
        let proposed = store.propose_plan(id, &proposal).unwrap();
        let confirmed = store
            .confirm_plan(
                id,
                &proposed.plan_sha256,
                &["fix".into()],
                &[if native_tools {
                    ".".into()
                } else {
                    "tracked.txt".into()
                }],
                &[],
                &[],
                "fixture-user",
            )
            .unwrap();
        let sentinel = codex_candidate_cli_fixture(
            &env.home,
            Path::new(&confirmed.workspace.root),
            &json!({"passed":true,"summary":if native_tools {"synthetic native tools implementation"} else {"legacy sentinel must not run"},"evidence":[]}),
        );
        // Legacy tests require HostLaunch to reject this synthetic basename.
        // The explicit native marker instead exercises the ordinary CLI route.
        fs::write(sentinel.join("modify-candidate-on-write"), b"fixture-only").unwrap();
        if native_tools {
            fs::write(
                sentinel.join("native-tools-fixture"),
                b"synthetic tools-capable CLI",
            )
            .unwrap();
        }
        std::env::set_var(
            "HIMIND_CODEX_EXECUTABLE",
            sentinel.join("candidate-provenance-cli.exe"),
        );
        check(&store, &confirmed, &env.source, &sentinel);
    }

    #[cfg(windows)]
    #[test]
    fn scheduled_native_codex_persists_host_provenance_without_model_override() {
        use crate::agent_core_contracts::{LocalRunStatus, RuntimeEventType};
        use crate::workflow::{
            WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStepAttempt,
            WorkflowStepExecution, WorkflowStepExecutor,
        };
        use serde_json::Value;
        use std::cell::RefCell;

        struct RestoreCodexEnvironment([(&'static str, Option<std::ffi::OsString>); 2]);
        impl Drop for RestoreCodexEnvironment {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    if let Some(value) = value {
                        std::env::set_var(name, value);
                    } else {
                        std::env::remove_var(name);
                    }
                }
            }
        }

        struct LeaseExecutor<'a> {
            lease_id: &'a str,
            observed: RefCell<Option<Value>>,
        }
        impl WorkflowStepExecutor for LeaseExecutor<'_> {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution> {
                panic!("scheduled fixture must execute with the runner's attempt");
            }

            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution> {
                let execution = crate::workflow::execute_runtime_step_with_mission_lease(
                    package,
                    step,
                    input,
                    None,
                    &|| Ok(false),
                    None,
                    Some(self.lease_id),
                    Some(attempt),
                )?;
                *self.observed.borrow_mut() = Some(execution.output.clone());
                Ok(execution)
            }
        }

        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::fixture_mode(true);
        let _restore = RestoreCodexEnvironment([
            (
                "HIMIND_CODEX_EXECUTABLE",
                std::env::var_os("HIMIND_CODEX_EXECUTABLE"),
            ),
            (
                "HIMIND_CODEX_TIMEOUT_SECONDS",
                std::env::var_os("HIMIND_CODEX_TIMEOUT_SECONDS"),
            ),
        ]);
        let store = env.store();
        let id = env.mission_id.as_str();
        // Seed only the same prior assignment as the scheduled workspace
        // fixture; preparation, confirmation and dispatch use real host APIs.
        let assignment = json!({
            "roles":[{"role_id":"reviewer", "executor":crate::runtime::PROVIDER_CODEX,
                "model":"cli:codex:gpt-6.1-sol"}],
            "task_roles":[], "applied_by":"fixture", "applied_at":"2026-11-21T00:00:00Z", "recommended":false,
        });
        env.raw()
            .execute(
                "UPDATE mission_runs SET assignment_json=?2 WHERE mission_id=?1",
                params![id, assignment.to_string()],
            )
            .unwrap();
        prepare(id, 0, "prepare-codex-provenance").unwrap();
        let proposal: super::super::MissionPlanProposal = serde_json::from_value(json!({
            "summary":"Make extension build activity visible", "required_acceptance":["Spinner moves"],
            "budget":{"max_rounds":8,"max_minutes":10,"max_repair_attempts":0},
            "tasks":[{"id":"fix", "title":"Animate the spinner", "read_paths":["."],
                "write_paths":["."], "required_checks":["node --check native-created.mjs", "git diff --check"],
                "acceptance_criteria":["Spinner moves"], "execution":{"role_id":"implementer",
                    "executor":crate::runtime::PROVIDER_CODEX,"model":"cli:codex:gpt-6.1-sol"}}],
        })).unwrap();
        let planned = store.propose_plan(id, &proposal).unwrap();
        store
            .confirm_plan(
                id,
                &planned.plan_sha256,
                &["fix".into()],
                &[".".into()],
                &[],
                &[],
                "fixture-user",
            )
            .unwrap();

        // The fixture returns forged model metadata so the Runner must preserve
        // the raw report separately from the host's execution facts.
        let forged_report = json!({
            "passed":true,"summary":"fixture retains host provenance","evidence":[],
            "codex":{"candidate_policy":{"configuration_validation":"model-forged",
                "compatibility_profile":"model-forged"},"session_id":"model-forged",
                "version":"model-forged","model_source":"model-forged",
                "execution_profile":"model-forged","model_only":"must not survive"},
        });
        let fixture = codex_candidate_cli_fixture(
            &env.home,
            Path::new(&planned.workspace.root),
            &forged_report,
        );
        let executable = fixture.join("candidate-provenance-cli.exe");
        fs::write(fixture.join("native-tools-fixture"), b"fixture-only").unwrap();
        std::env::set_var("HIMIND_CODEX_EXECUTABLE", &executable);
        std::env::remove_var("HIMIND_CODEX_TIMEOUT_SECONDS");

        let package: WorkflowPackage = serde_json::from_value(json!({
            "schema_version":"workflow_package.v1","id":format!("com.himind.mission.{id}"),
            "version":"1.0.0","name":"Scheduled provenance fixture","min_agent_version":"0.3.90",
            "supported_runtimes":["personal.codex"],
            "steps":[{"id":"fix","title":"Animate the spinner","kind":"runtime",
                "execution_mode":"sync","risk_level":"local_write","role_id":"implementer",
                "runtime":{"provider":"personal.codex","model":"cli:codex:gpt-6.1-sol",
                    "tool_policy":"default","permission_mode":"full_access",
                    "workspace_path":planned.workspace.root,"timeout_seconds":30,"prompt":"Return the fixture report"}}],
            "artifacts":[],"ui":{"mode":"standard"},
        }))
        .unwrap();
        let input =
            json!({"mission_id":id,"task_id":"fix","workspace_root":planned.workspace.root});
        let lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            Path::new(&planned.workspace.root),
            &format!("occurrence-workspace:{id}:fix"),
            120,
        )
        .unwrap();
        let runner = WorkflowRunner::open_default().unwrap();
        let run = runner
            .start("fixture", &package, "candidate-provenance-success", &input)
            .unwrap();
        store
            .begin_task_attempt_in_workspace(id, "fix", &run.run_id, Some(&planned.workspace.root))
            .unwrap();
        let executor = LeaseExecutor {
            lease_id: lease.lease_id(),
            observed: RefCell::new(None),
        };
        let outcome = runner.run_ready(&package, run, &input, &executor).unwrap();
        assert_eq!(
            outcome.run.status,
            LocalRunStatus::Succeeded,
            "{}",
            outcome.run.error
        );
        assert_eq!(outcome.completed_steps, ["fix"]);
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let events = ledger.list_events(&outcome.run.run_id).unwrap();
        let completed = events
            .iter()
            .filter(|event| {
                event.event_type == RuntimeEventType::ToolCompleted && event.step_id == "fix"
            })
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1);
        let persisted = &completed[0].payload["output"];
        assert_eq!(executor.observed.borrow().as_ref().unwrap(), persisted);
        assert_eq!(persisted["passed"], true);
        assert_eq!(persisted["summary"], "fixture retains host provenance");
        assert_eq!(persisted["model"], "gpt-6.1-sol");
        assert_eq!(persisted["codex"]["provider"], "personal.codex");
        assert!(persisted["codex"]["session_id"]
            .as_str()
            .unwrap()
            .starts_with("native-dispatch-fixture-"));
        assert_eq!(
            persisted["codex"]["version"],
            "codex-cli 0.169.0-provenance-fixture"
        );
        assert_eq!(
            persisted["codex"]["model_source"],
            "scheduler_human_confirmed_plan"
        );
        assert_eq!(
            persisted["codex"]["execution_profile"],
            "codex_native_tools.v1"
        );
        assert_eq!(persisted["codex"]["provider_source"], "native_cli_config");
        assert_eq!(persisted["codex"]["sandbox_mode"], "danger-full-access");
        let provenance = &persisted["codex"]["candidate_policy"];
        assert!(provenance["native_events"].is_object());
        assert!(provenance["host_process"].is_object());
        assert!(provenance.get("configuration_validation").is_none());
        assert!(persisted["codex"].get("model_only").is_none());
        assert_ne!(persisted["codex"], forged_report["codex"]);
        assert_eq!(
            serde_json::from_str::<Value>(persisted["final_message"].as_str().unwrap()).unwrap(),
            forged_report,
            "the untrusted report remains inspectable without replacing host facts"
        );
        assert_eq!(
            fs::read_to_string(Path::new(&planned.workspace.root).join("tracked.txt")).unwrap(),
            "native fixture implementation\n"
        );
        let calls = fs::read_to_string(fixture.join("calls.txt")).unwrap();
        assert_eq!(
            calls.lines().filter(|line| *line == "native-exec").count(),
            1
        );
        assert!(!calls.lines().any(|line| line == "config/read"));
        assert_eq!(
            fs::read_to_string(env.source.join("tracked.txt")).unwrap(),
            "user dirty edit\n"
        );
        assert_eq!(store.get(id).unwrap().status, MissionStatus::Active);
    }

    fn scheduled_continuation_fixture(
        native_tools: bool,
    ) -> (
        Environment,
        crate::mission::follow_up::MissionFollowUpAdd,
        crate::agent_core_contracts::LocalRun,
    ) {
        use crate::workflow::{
            WorkflowPackage, WorkflowStep, WorkflowStepExecution, WorkflowStepExecutor,
        };
        struct FailedExecutor;
        impl WorkflowStepExecutor for FailedExecutor {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &serde_json::Value,
            ) -> Result<WorkflowStepExecution> {
                Err("fixture implementation failed; prior remote delivery remains unknown".into())
            }
        }
        let env = Environment::fixture_mode(native_tools);
        let store = env.store();
        let id = env.mission_id.as_str();
        let assignment = json!({"roles":[{"role_id":"reviewer","executor":crate::runtime::PROVIDER_CODEX,
            "model":"cli:codex:gpt-6.1-sol"}],"task_roles":[],"applied_by":"fixture",
            "applied_at":"2026-11-21T00:00:00Z","recommended":false});
        env.raw()
            .execute(
                "UPDATE mission_runs SET assignment_json=?2 WHERE mission_id=?1",
                params![id, assignment.to_string()],
            )
            .unwrap();
        prepare(id, 0, "prepare-explicit-continuation").unwrap();
        let paths: Vec<String> = if native_tools {
            vec![".".into()]
        } else {
            vec!["tracked.txt".into()]
        };
        let required_checks = if native_tools {
            vec!["node --check native-created.mjs", "git diff --check"]
        } else {
            vec!["git diff --check"]
        };
        let proposal: crate::mission::MissionPlanProposal = serde_json::from_value(json!({
            "summary":"Animate extension activity","required_acceptance":["Spinner moves"],
            "budget":{"max_rounds":8,"max_minutes":10,"max_repair_attempts":0},
            "tasks":[{"id":"fix","title":"Animate the spinner","objective":"Keep build feedback animated",
                "read_paths":paths,"write_paths":paths,"required_checks":required_checks,
                "acceptance_criteria":["Spinner moves"],"execution":{"role_id":"implementer",
                    "executor":crate::runtime::PROVIDER_CODEX,"model":"cli:codex:gpt-6.1-sol"}}],
        })).unwrap();
        let planned = store.propose_plan(id, &proposal).unwrap();
        store
            .confirm_plan(
                id,
                &planned.plan_sha256,
                &["fix".into()],
                &paths,
                &[],
                &[],
                "fixture-user",
            )
            .unwrap();
        let package: WorkflowPackage = serde_json::from_value(json!({
            "schema_version":"workflow_package.v1","id":format!("com.himind.mission.{id}"),
            "version":"1.0.0","name":"Failed implementation fixture","min_agent_version":"0.3.90",
            "supported_runtimes":["personal.codex"],"steps":[{"id":"fix","title":"Animate the spinner",
                "kind":"runtime","execution_mode":"sync","role_id":"implementer","risk_level":"local_write",
                "runtime":{"provider":"personal.codex","model":"cli:codex:gpt-6.1-sol","tool_policy":"default",
                    "permission_mode":planned.workspace.permission_mode,"workspace_path":planned.workspace.root,"prompt":"Fixture only"}}],
            "artifacts":[],"ui":{"mode":"standard"},
        })).unwrap();
        let input =
            json!({"mission_id":id,"task_id":"fix","workspace_root":planned.workspace.root});
        let runner = crate::workflow::WorkflowRunner::open_default().unwrap();
        let run = runner
            .start("fixture", &package, "scheduled-failed-parent", &input)
            .unwrap();
        store
            .begin_task_attempt_in_workspace(id, "fix", &run.run_id, Some(&planned.workspace.root))
            .unwrap();
        let failed = runner
            .run_ready(&package, run, &input, &FailedExecutor)
            .unwrap()
            .run;
        assert_eq!(
            failed.status,
            crate::agent_core_contracts::LocalRunStatus::Failed
        );
        store
            .complete_task_attempt(
                id,
                "fix",
                &failed.run_id,
                false,
                &[],
                "fixture failed implementation",
            )
            .unwrap();
        store.record_budget_exhausted(id, "repair cap").unwrap();
        let waiting = store.get(id).unwrap();
        assert_eq!(waiting.status, MissionStatus::Waiting);
        let before_pause = store.snapshot(id, 0).unwrap();
        assert_eq!(
            before_pause.events.last().unwrap().event_type,
            "budget_exhausted"
        );
        store.control(id, "pause").unwrap();
        let paused = store.snapshot(id, 0).unwrap();
        let pause = paused.events.last().unwrap();
        assert_eq!(pause.event_type, "mission_pause");
        assert_eq!(pause.payload["action"], "pause");
        store.control(id, "pause").unwrap();
        assert_eq!(
            store.snapshot(id, 0).unwrap(),
            paused,
            "Waiting manual pause is an idempotent durable intent"
        );
        let budget = crate::mission::MissionBudgetIncrease {
            request_id: "explicit-continuation-budget".into(),
            expected_plan_sha256: planned.plan_sha256.clone(),
            additional_rounds: 0,
            additional_minutes: 1,
            additional_repair_attempts: 1,
            additional_tokens: None,
            unlimited_tokens: false,
            additional_cost: None,
            legacy_verification_override: None,
        };
        let extended = store.increase_budget(id, &budget, "fixture-user").unwrap();
        assert_eq!(extended.status, MissionStatus::Waiting);
        assert_eq!(
            extended.effective_wait.as_ref().unwrap().reason,
            "manual_pause"
        );
        let parent = &extended.tasks[0].spec;
        let prepared = store
            .require_confirmed_draft_workspace(&extended)
            .unwrap()
            .unwrap();
        let request=crate::mission::follow_up::MissionFollowUpAdd {
            schema_version:crate::mission::follow_up::FollowUpSchemaVersion::V1,
            mission_id:id.into(),expected_plan_sha256:planned.plan_sha256,
            reason:"Explicit new same-scope execution; retain the failed run and unknown prior delivery".into(),
            read_scope_extension:None,
            scheduled_continuation:Some(crate::mission::follow_up::ScheduledContinuation {
                expected_occurrence_id:prepared.target.occurrence_id.clone(),
                expected_prepared_workspace_sha256:prepared_workspace_sha256(&prepared).unwrap(),
                expected_pause_event_id:pause.event_id.clone(),failed_task_id:parent.id.clone(),
                failed_run_id:failed.run_id.clone(),authorized_by:"user:explicit-existing-permission".into(),
            }),
            tasks:vec![crate::mission::follow_up::MissionFollowUpTask {
                id:"fix-explicit-1".into(),title:parent.title.clone(),objective:parent.objective.clone(),repair_of:parent.id.clone(),
                depends_on:parent.depends_on.clone(),read_paths:parent.read_paths.clone(),write_paths:parent.write_paths.clone(),
                acceptance_criteria:parent.acceptance_criteria.clone(),required_checks:parent.required_checks.clone(),
            }],
        };
        (env, request, failed)
    }

    #[test]
    fn scheduled_continuation_preserves_pause_exact_replay_and_old_failed_run() {
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, old_run) = scheduled_continuation_fixture(false);
        let store = env.store();
        let original = store.get(&env.mission_id).unwrap();
        let added = store.add_follow_up_tasks_for_mcp(&request).unwrap();
        assert_eq!(added.status, MissionStatus::Waiting);
        assert_eq!(added.confirmation, original.confirmation);
        assert_eq!(added.tasks[0], original.tasks[0]);
        assert_eq!(
            added.tasks[1].spec.execution,
            original.tasks[0].spec.execution
        );
        let prepared = store
            .require_confirmed_draft_workspace(&added)
            .unwrap()
            .unwrap();
        assert!(!store
            .require_scheduled_task_authority(&added, &prepared, "fix")
            .unwrap());
        assert!(store
            .require_scheduled_task_authority(&added, &prepared, "fix-explicit-1")
            .unwrap());
        let snapshot = store.snapshot(&env.mission_id, 0).unwrap();
        let events = snapshot
            .events
            .iter()
            .filter(|event| event.event_type == "follow_up_tasks_added")
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 1);
        let receipt = &events[0].payload["scheduled_continuation_receipt"];
        assert_eq!(receipt["new_task_id"], "fix-explicit-1");
        assert_eq!(receipt["previous_failed_run_id"], old_run.run_id);
        assert_eq!(
            receipt["previous_delivery"],
            "retained_without_replay_or_reclassification"
        );
        let candidate = Path::new(&added.workspace.root).join("tracked.txt");
        let original_bytes = fs::read(&candidate).unwrap();
        fs::write(&candidate, b"later candidate drift\n").unwrap();
        assert_eq!(
            store.add_follow_up_tasks_for_mcp(&request).unwrap(),
            snapshot.mission
        );
        assert_eq!(
            store.snapshot(&env.mission_id, 0).unwrap(),
            snapshot,
            "replay must not inspect paths or acquire a fresh runtime lease"
        );
        assert!(validate_initial_prepared_workspace(&prepared).is_err());
        let mut conflicting = request.clone();
        conflicting.reason.push_str(" changed");
        assert!(store.add_follow_up_tasks_for_mcp(&conflicting).is_err());
        fs::write(&candidate, original_bytes).unwrap();
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        assert_eq!(ledger.get_run(&old_run.run_id).unwrap().unwrap(), old_run);
        assert_eq!(
            store.control(&env.mission_id, "resume").unwrap().status,
            MissionStatus::Active
        );
        assert_eq!(
            fs::read_to_string(env.source.join("tracked.txt")).unwrap(),
            "user dirty edit\n"
        );
    }

    #[test]
    fn scheduled_continuation_rejects_identity_or_contract_changes_without_insertion() {
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, _) = scheduled_continuation_fixture(false);
        let store = env.store();
        let before = store.snapshot(&env.mission_id, 0).unwrap();
        for case in [
            "occurrence",
            "prepared",
            "pause",
            "failed-task",
            "failed-run",
            "authorizer",
            "missing",
            "read-extension",
            "title",
            "objective",
            "depends",
            "reads",
            "writes",
            "checks",
            "criteria",
            "batch",
        ] {
            let mut changed = request.clone();
            let continuation = changed.scheduled_continuation.as_mut().unwrap();
            match case {
                "occurrence" => continuation.expected_occurrence_id = "another-occurrence".into(),
                "prepared" => continuation.expected_prepared_workspace_sha256 = "b".repeat(64),
                "pause" => continuation.expected_pause_event_id = "missing-pause".into(),
                "failed-task" => continuation.failed_task_id = "missing-parent".into(),
                "failed-run" => continuation.failed_run_id = "wrong-run".into(),
                "authorizer" => continuation.authorized_by = " ".into(),
                "missing" => changed.scheduled_continuation = None,
                "read-extension" => {
                    changed.read_scope_extension =
                        Some(crate::mission::follow_up::ReadScopeExtension {
                            paths: vec!["new.txt".into()],
                            authorized_by: "fixture-user".into(),
                            reason: "not allowed here".into(),
                        })
                }
                "title" => changed.tasks[0].title.push_str(" different"),
                "objective" => changed.tasks[0].objective.push_str(" different"),
                "depends" => changed.tasks[0].depends_on.push("fix".into()),
                "reads" => changed.tasks[0].read_paths = vec![".".into()],
                "writes" => changed.tasks[0].write_paths = vec!["new.txt".into()],
                "checks" => changed.tasks[0].required_checks.push("git status".into()),
                "criteria" => changed.tasks[0]
                    .acceptance_criteria
                    .push("another criterion".into()),
                _ => {
                    let mut other = changed.tasks[0].clone();
                    other.id = "second-child".into();
                    changed.tasks.push(other)
                }
            }
            assert!(
                store.add_follow_up_tasks_for_mcp(&changed).is_err(),
                "{case}"
            );
            assert_eq!(
                store.snapshot(&env.mission_id, 0).unwrap(),
                before,
                "{case}"
            );
        }
        fs::write(
            Path::new(&before.mission.workspace.root).join("tracked.txt"),
            b"partial edit\n",
        )
        .unwrap();
        assert!(store.add_follow_up_tasks_for_mcp(&request).is_err());
        assert_eq!(store.snapshot(&env.mission_id, 0).unwrap(), before);
    }

    #[test]
    fn scheduled_continuation_requires_drained_dispatch_lease_and_terminal_implementation() {
        use fs4::fs_std::FileExt;
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, old_run) = scheduled_continuation_fixture(false);
        let store = env.store();
        let before = store.snapshot(&env.mission_id, 0).unwrap();
        let lock_root = env.home.join("mission-dispatch-locks");
        fs::create_dir_all(&lock_root).unwrap();
        let dispatch = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_root.join(format!("{}.lock", env.mission_id)))
            .unwrap();
        assert!(dispatch.try_lock_exclusive().unwrap());
        assert!(store
            .add_follow_up_tasks_for_mcp(&request)
            .unwrap_err()
            .to_string()
            .contains("drained Mission dispatch"));
        drop(dispatch);
        let lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            Path::new(&before.mission.workspace.root),
            "other-active-owner",
            120,
        )
        .unwrap();
        assert!(store
            .add_follow_up_tasks_for_mcp(&request)
            .unwrap_err()
            .to_string()
            .contains("unleased candidate"));
        drop(lease);
        let ledger =
            Connection::open(env.home.join(crate::store::local_runs::LOCAL_RUN_DB_FILE)).unwrap();
        ledger.execute("INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'fixture-active-owner',?2,?3)",
            params![old_run.run_id,chrono::Utc::now().timestamp()+120,chrono::Utc::now().timestamp()]).unwrap();
        assert!(store.add_follow_up_tasks_for_mcp(&request).is_err());
        ledger
            .execute(
                "DELETE FROM local_run_leases WHERE run_id=?1",
                params![old_run.run_id],
            )
            .unwrap();
        let mut running = old_run.clone();
        running.status = crate::agent_core_contracts::LocalRunStatus::Running;
        ledger
            .execute(
                "UPDATE local_runs SET status='running',payload_json=?2 WHERE run_id=?1",
                params![old_run.run_id, serde_json::to_string(&running).unwrap()],
            )
            .unwrap();
        assert!(store.add_follow_up_tasks_for_mcp(&request).is_err());
        ledger
            .execute(
                "UPDATE local_runs SET status='failed',payload_json=?2 WHERE run_id=?1",
                params![old_run.run_id, serde_json::to_string(&old_run).unwrap()],
            )
            .unwrap();
        env.raw().execute("UPDATE mission_tasks SET verification_run_id='failed-review' WHERE mission_id=?1 AND task_id='fix'",params![env.mission_id]).unwrap();
        assert!(store
            .add_follow_up_tasks_for_mcp(&request)
            .unwrap_err()
            .to_string()
            .contains("failed implementation leaf"));
        env.raw().execute("UPDATE mission_tasks SET verification_run_id='' WHERE mission_id=?1 AND task_id='fix'",params![env.mission_id]).unwrap();
        assert_eq!(store.snapshot(&env.mission_id, 0).unwrap(), before);
    }

    #[test]
    fn scheduled_continuation_runtime_authority_rejects_missing_or_tampered_receipts() {
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, _) = scheduled_continuation_fixture(false);
        let store = env.store();
        let added = store.add_follow_up_tasks_for_mcp(&request).unwrap();
        let prepared = store
            .require_confirmed_draft_workspace(&added)
            .unwrap()
            .unwrap();
        let mut forged = added.clone();
        forged.tasks[1].spec.execution.model = "cli:codex:different-model".into();
        assert!(store
            .require_scheduled_task_authority(&forged, &prepared, "fix-explicit-1")
            .is_err());
        forged = added.clone();
        forged.tasks[1].spec.objective.push_str(" changed");
        assert!(store
            .require_scheduled_task_authority(&forged, &prepared, "fix-explicit-1")
            .is_err());
        env.raw().execute("UPDATE mission_events SET payload_json=json_remove(payload_json,'$.scheduled_continuation_receipt') WHERE mission_id=?1 AND event_type='follow_up_tasks_added'",params![env.mission_id]).unwrap();
        assert!(store
            .require_scheduled_task_authority(&added, &prepared, "fix-explicit-1")
            .unwrap_err()
            .to_string()
            .contains("complete task"));
    }

    #[test]
    fn scheduled_runtime_authority_reads_committed_snapshot_under_writer() {
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, _) = scheduled_continuation_fixture(false);
        let store = env.store();
        let added = store.add_follow_up_tasks_for_mcp(&request).unwrap();
        let id = added.mission_id.as_str();
        store.control(id, "resume").unwrap();
        let root = added.workspace.root.as_str();
        let _workspace_lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            Path::new(root),
            "runtime-reader-regression",
            120,
        )
        .unwrap();
        let running = store
            .begin_task_attempt_in_workspace(
                id,
                "fix-explicit-1",
                "fixture-runtime-reader",
                Some(root),
            )
            .unwrap();
        let task = running
            .tasks
            .iter()
            .find(|task| task.spec.id == "fix-explicit-1")
            .unwrap();
        let prepared = store
            .require_confirmed_draft_workspace(&running)
            .unwrap()
            .unwrap();
        let writer = env.raw();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer
            .execute(
                "UPDATE mission_runs SET status='waiting' WHERE mission_id=?1",
                [id],
            )
            .unwrap();

        // The same thread retains a real SQLite writer reservation. Runtime
        // reads must see the last committed grant without initializing schema.
        assert_eq!(
            store.get_existing_snapshot(id).unwrap().status,
            MissionStatus::Active
        );
        assert_eq!(
            store
                .require_confirmed_draft_workspace(&running)
                .unwrap()
                .unwrap(),
            prepared
        );
        assert!(store
            .require_scheduled_claim_authority(&running, &prepared, task)
            .unwrap());
        writer.execute_batch("COMMIT").unwrap();

        // A later snapshot must see the committed pause/revocation. It cannot
        // use the old successful read as a lasting permission or cached grant.
        assert_eq!(
            store.get_existing_snapshot(id).unwrap().status,
            MissionStatus::Waiting
        );
        assert!(store
            .require_scheduled_claim_authority(&running, &prepared, task)
            .is_err());

        let missing_path = env
            .home
            .join("runtime-reader-missing")
            .join("mission.sqlite3");
        let missing = MissionStore::new(missing_path.clone());
        assert!(missing.get_existing_snapshot(id).is_err());
        assert!(!missing_path.parent().unwrap().exists());
        assert!(missing.require_confirmed_draft_workspace(&running).is_err());
        assert!(missing
            .require_scheduled_claim_authority(&running, &prepared, task)
            .is_err());
        assert!(!missing_path.exists());

        let empty_path = env.home.join("runtime-reader-empty.sqlite3");
        let empty_raw = Connection::open(&empty_path).unwrap();
        let empty = MissionStore::new(empty_path);
        assert!(empty.get_existing_snapshot(id).is_err());
        assert!(empty.require_confirmed_draft_workspace(&running).is_err());
        assert!(empty
            .require_scheduled_claim_authority(&running, &prepared, task)
            .is_err());
        assert_eq!(
            empty_raw
                .query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0,
            "authority reads must not initialize or migrate an empty database"
        );
        eprintln!("bundled_sqlite_runtime={}", rusqlite::version());
    }

    #[cfg(windows)]
    #[test]
    fn scheduled_continuation_native_implementation_then_readonly_review_succeeds() {
        use crate::agent_core_contracts::{LocalRunStatus, RuntimeEventType};
        use crate::workflow::{
            WorkflowPackage, WorkflowStep, WorkflowStepAttempt, WorkflowStepExecution,
            WorkflowStepExecutor,
        };
        use serde_json::Value;
        struct Restore([(&'static str, Option<std::ffi::OsString>); 2]);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    if let Some(value) = value {
                        std::env::set_var(name, value)
                    } else {
                        std::env::remove_var(name)
                    }
                }
            }
        }
        struct NativeExecutor<'a>(&'a str);
        impl WorkflowStepExecutor for NativeExecutor<'_> {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution> {
                panic!("scheduled continuation must execute with the runner's attempt");
            }

            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution> {
                crate::workflow::execute_runtime_step_with_mission_lease(
                    package,
                    step,
                    input,
                    None,
                    &|| Ok(false),
                    None,
                    Some(self.0),
                    Some(attempt),
                )
            }
        }
        let _lock = crate::store::paths::test_env_lock();
        let (env, request, old_run) = scheduled_continuation_fixture(true);
        let _restore = Restore([
            (
                "HIMIND_CODEX_EXECUTABLE",
                std::env::var_os("HIMIND_CODEX_EXECUTABLE"),
            ),
            (
                "HIMIND_CODEX_TIMEOUT_SECONDS",
                std::env::var_os("HIMIND_CODEX_TIMEOUT_SECONDS"),
            ),
        ]);
        let store = env.store();
        let added = store.add_follow_up_tasks_for_mcp(&request).unwrap();
        let id = env.mission_id.as_str();
        let task_id = "fix-explicit-1";
        let prepared = store
            .require_confirmed_draft_workspace(&added)
            .unwrap()
            .unwrap();
        assert!(store
            .require_scheduled_task_authority(&added, &prepared, task_id)
            .unwrap());
        validate_initial_prepared_workspace(&prepared).unwrap();
        let implementation_report =
            json!({"passed":true,"summary":"fixture continuation implementation","evidence":[]});
        let fixture = codex_candidate_cli_fixture(
            &env.home,
            Path::new(&added.workspace.root),
            &implementation_report,
        );
        fs::write(fixture.join("native-tools-fixture"), b"fixture-only").unwrap();
        std::env::set_var(
            "HIMIND_CODEX_EXECUTABLE",
            fixture.join("candidate-provenance-cli.exe"),
        );
        std::env::remove_var("HIMIND_CODEX_TIMEOUT_SECONDS");
        let package = |review: bool| -> WorkflowPackage {
            serde_json::from_value(json!({
                "schema_version":"workflow_package.v1",
                "id":if review {format!("com.himind.mission.verify.{id}")} else {format!("com.himind.mission.{id}")},
                "version":"1.0.0","name":"Native continuation fixture","min_agent_version":"0.3.90",
                "supported_runtimes":["personal.codex"],
                "steps":[{"id":if review {"VERIFY"} else {task_id},"title":"Fixture execution",
                    "kind":"runtime","execution_mode":"sync","role_id":if review {"verifier"} else {"implementer"},
                    "risk_level":if review {"read_only"} else {"local_write"},
                    "runtime":{"provider":"personal.codex","model":"cli:codex:gpt-6.1-sol","tool_policy":"default",
                        "permission_mode":if review {"workspace_write"} else {"full_access"},"workspace_path":added.workspace.root,
                        "timeout_seconds":30,"prompt":"Execute the isolated native fixture"}}],
                "artifacts":[],"ui":{"mode":"standard"},
            })).unwrap()
        };
        let input =
            json!({"mission_id":id,"task_id":task_id,"workspace_root":added.workspace.root});
        store.control(id, "resume").unwrap();
        let lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            Path::new(&added.workspace.root),
            &format!("occurrence-workspace:{id}:{task_id}"),
            120,
        )
        .unwrap();
        let executor = NativeExecutor(lease.lease_id());
        let runner = crate::workflow::WorkflowRunner::open_default().unwrap();
        let implementation_package = package(false);
        let implementation = runner
            .start(
                "fixture",
                &implementation_package,
                "explicit-native-implementation",
                &input,
            )
            .unwrap();
        assert_ne!(implementation.run_id, old_run.run_id);
        store
            .begin_task_attempt_in_workspace(
                id,
                task_id,
                &implementation.run_id,
                Some(&added.workspace.root),
            )
            .unwrap();
        let implementation = runner
            .run_ready(&implementation_package, implementation, &input, &executor)
            .unwrap();
        assert_eq!(
            implementation.run.status,
            LocalRunStatus::Succeeded,
            "{}",
            implementation.run.error
        );
        assert_eq!(implementation.completed_steps, [task_id]);
        let candidate_file = Path::new(&added.workspace.root).join("tracked.txt");
        assert_eq!(
            fs::read_to_string(&candidate_file).unwrap(),
            "native fixture implementation\n"
        );
        assert!(
            validate_initial_prepared_workspace(&prepared).is_err(),
            "implementation changed the candidate; review must not reapply the initial-snapshot gate"
        );
        let changed_bytes = fs::read(&candidate_file).unwrap();
        let check = crate::runtime::process::hidden_command("git")
            .current_dir(&added.workspace.root)
            .args(["-c", "core.longpaths=true", "diff", "--check"])
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        let functional = crate::runtime::process::hidden_command("node")
            .current_dir(&added.workspace.root)
            .args(["--check", "native-created.mjs"])
            .output()
            .unwrap();
        assert!(functional.status.success());
        let candidate =
            crate::mission::scoped_candidate_identity(Path::new(&added.workspace.root), ["."])
                .unwrap();
        let identity = &candidate["candidate"];
        let checks = json!([
            {"command":"node --check native-created.mjs","exit_code":functional.status.code().unwrap(),"detail":"host fixture command succeeded"},
            {"command":"git diff --check","exit_code":check.status.code().unwrap(),"detail":"host fixture command succeeded"}
        ]);
        let review_report = json!({"passed":true,"verified_task_ids":[task_id],"plan_sha256":added.plan_sha256,
            "candidate":{"candidate_id":identity["candidate_id"],"commit_sha":identity["commit_sha"],
                "tree_digest":identity["tree_digest"],"status_digest":identity["status_digest"]},
            "checks":checks,"reasons":[]});
        fs::write(
            fixture.join("final.json"),
            serde_json::to_vec(&review_report).unwrap(),
        )
        .unwrap();
        store
            .await_task_verification(
                id,
                task_id,
                &implementation.run.run_id,
                "fixture implementation native turn complete",
            )
            .unwrap();
        let review_input = json!({"mission_id":id,"task_id":task_id,"workspace_root":added.workspace.root,
            "implementation_run_id":implementation.run.run_id,"expected_plan_sha256":added.plan_sha256,
            "candidate_before":candidate,"host_checks":checks});
        let review_package = package(true);
        let review = runner
            .start(
                "fixture",
                &review_package,
                "explicit-native-review",
                &review_input,
            )
            .unwrap();
        store
            .begin_verification_attempt(id, task_id, &review.run_id)
            .unwrap();
        let review = runner
            .run_ready(&review_package, review, &review_input, &executor)
            .unwrap();
        assert_eq!(
            review.run.status,
            LocalRunStatus::Succeeded,
            "{}",
            review.run.error
        );
        assert_eq!(review.completed_steps, ["VERIFY"]);
        assert_ne!(review.run.run_id, implementation.run.run_id);
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let output = |run: &str, step: &str| -> Value {
            let events = ledger.list_events(run).unwrap();
            let events = events
                .iter()
                .filter(|event| {
                    event.event_type == RuntimeEventType::ToolCompleted && event.step_id == step
                })
                .collect::<Vec<_>>();
            assert_eq!(events.len(), 1);
            events[0].payload["output"].clone()
        };
        let implementation_output = output(&implementation.run.run_id, task_id);
        let review_output = output(&review.run.run_id, "VERIFY");
        assert_eq!(
            implementation_output["codex"]["sandbox_mode"],
            "danger-full-access"
        );
        assert_eq!(review_output["codex"]["sandbox_mode"], "read-only");
        assert_ne!(
            implementation_output["codex"]["session_id"],
            review_output["codex"]["session_id"]
        );
        for output in [&implementation_output, &review_output] {
            assert_eq!(output["passed"], true);
            assert_eq!(
                output["codex"]["model_source"],
                "scheduler_human_confirmed_plan"
            );
            assert_eq!(
                output["codex"]["execution_profile"],
                "codex_native_tools.v1"
            );
        }
        assert_eq!(
            implementation_output["codex"]["usage_receipt"]["run_id"],
            format!("{}:{task_id}:1", implementation.run.run_id)
        );
        assert_eq!(
            review_output["codex"]["usage_receipt"]["run_id"],
            format!("{}:VERIFY:1", review.run.run_id)
        );
        assert_eq!(
            serde_json::from_str::<Value>(review_output["final_message"].as_str().unwrap())
                .unwrap(),
            review_report
        );
        assert_eq!(
            fs::read(&candidate_file).unwrap(),
            changed_bytes,
            "read-only reviewer did not modify the candidate"
        );
        assert_eq!(ledger.get_run(&old_run.run_id).unwrap().unwrap(), old_run);
        assert_eq!(
            fs::read_to_string(env.source.join("tracked.txt")).unwrap(),
            "user dirty edit\n"
        );
        let calls = fs::read_to_string(fixture.join("calls.txt")).unwrap();
        assert!(!calls.lines().any(|line| line == "config/read"));
        assert_eq!(
            calls.lines().filter(|line| *line == "native-exec").count(),
            1
        );
        assert_eq!(
            calls
                .lines()
                .filter(|line| *line == "native-review")
                .count(),
            1
        );
        assert_eq!(
            store.get(id).unwrap().status,
            MissionStatus::Active,
            "this test does not claim Mission completion"
        );
    }

    #[test]
    fn prepared_receipt_rejects_frozen_target_root_and_git_config_tampering() {
        let _env = crate::store::paths::test_env_lock();
        let env = Environment::fixture();
        let prepared = prepare(&env.mission_id, 0, "prepare-request-1").unwrap();
        let occurrence = Connection::open(env.home.join("schedule-occurrences.sqlite3")).unwrap();
        let raw: String = occurrence
            .query_row("SELECT frozen_target FROM scheduled_mission", [], |row| {
                row.get(0)
            })
            .unwrap();
        let mut changed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        changed["input"]["project_id"] = json!("other-project");
        occurrence
            .execute(
                "UPDATE scheduled_mission SET frozen_target=?1",
                [changed.to_string()],
            )
            .unwrap();
        assert!(require_prepared_workspace(&env.store(), &prepared).is_err());
        occurrence
            .execute("UPDATE scheduled_mission SET frozen_target=?1", [raw])
            .unwrap();
        let mut shared = prepared.clone();
        shared.workspace.root = env.source.to_string_lossy().into_owned();
        assert!(require_prepared_workspace(&env.store(), &shared).is_err());
        let config = Path::new(&prepared.workspace.root).join(".git/config");
        let mut bytes = fs::read(&config).unwrap();
        bytes.extend_from_slice(b"\n[core]\n bare = true\n");
        fs::write(config, bytes).unwrap();
        assert!(require_prepared_workspace(&env.store(), &prepared).is_err());
        assert!(prepare(&env.mission_id, 0, "prepare-request-1").is_err());
    }
}
