use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const DEVELOPMENT_CHECKPOINT_SCHEMA_VERSION: &str = "development_checkpoint.v1";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevelopmentCheckpointCreatedBy {
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub lease_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevelopmentCheckpoint {
    pub schema_version: String,
    pub checkpoint_id: String,
    pub project_id: String,
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub environment: String,
    pub workspace_root: String,
    pub repository_root: String,
    #[serde(default)]
    pub branch: String,
    pub commit_sha: String,
    pub tree_digest: String,
    pub dirty: bool,
    #[serde(default)]
    pub status_digest: String,
    #[serde(default)]
    pub tests: Vec<String>,
    #[serde(default)]
    pub created_by: DevelopmentCheckpointCreatedBy,
    #[serde(default)]
    pub artifacts: Vec<Value>,
    pub created_at: String,
}

pub(crate) fn prepare(input: &Value) -> Result<DevelopmentCheckpoint, Box<dyn Error>> {
    freeze_checkpoint(input, true, None)
}

pub(crate) struct IsolatedCheckpointOrigin<'a> {
    pub client: &'a str,
    pub candidate: &'a crate::scheduler::candidate::CandidateReceipt,
    pub storage: &'a Path,
    pub mission_id: &'a str,
    pub project_id: &'a str,
    pub target_id: &'a str,
}

impl<'a> IsolatedCheckpointOrigin<'a> {
    fn prepared(
        proof: &'a crate::mission::draft_workspace::PreparedWorkspace,
        storage: &'a Path,
    ) -> Self {
        Self {
            client: if proof.target.personal_executor.is_some() {
                crate::store::local_runs::personal_mission_request_store::NATIVE_SOURCE_CLIENT
            } else {
                "scheduler"
            },
            candidate: &proof.candidate,
            storage,
            mission_id: &proof.mission_id,
            project_id: &proof.target.project_id,
            target_id: &proof.target.workspace_id,
        }
    }
}

pub(crate) fn prepare_isolated_mission(
    input: &Value,
    proof: &crate::mission::draft_workspace::PreparedWorkspace,
) -> Result<DevelopmentCheckpoint, Box<dyn Error>> {
    let storage = crate::mission::draft_workspace::storage_root();
    prepare_isolated(input, IsolatedCheckpointOrigin::prepared(proof, &storage))
}

pub(crate) fn prepare_isolated(
    input: &Value,
    origin: IsolatedCheckpointOrigin<'_>,
) -> Result<DevelopmentCheckpoint, Box<dyn Error>> {
    freeze_checkpoint(input, true, Some(&origin))
}

pub(crate) fn publish_prepared(
    prepared: &DevelopmentCheckpoint,
    recovery_lease_id: &str,
) -> Result<Value, Box<dyn Error>> {
    publish_prepared_with(prepared, recovery_lease_id, None)
}

pub(crate) fn publish_isolated_mission(
    prepared: &DevelopmentCheckpoint,
    recovery_lease_id: &str,
    proof: &crate::mission::draft_workspace::PreparedWorkspace,
) -> Result<Value, Box<dyn Error>> {
    let storage = crate::mission::draft_workspace::storage_root();
    publish_isolated(
        prepared,
        recovery_lease_id,
        IsolatedCheckpointOrigin::prepared(proof, &storage),
    )
}

pub(crate) fn publish_isolated(
    prepared: &DevelopmentCheckpoint,
    recovery_lease_id: &str,
    origin: IsolatedCheckpointOrigin<'_>,
) -> Result<Value, Box<dyn Error>> {
    publish_prepared_with(prepared, recovery_lease_id, Some(&origin))
}

fn publish_prepared_with(
    prepared: &DevelopmentCheckpoint,
    recovery_lease_id: &str,
    proof: Option<&IsolatedCheckpointOrigin<'_>>,
) -> Result<Value, Box<dyn Error>> {
    if prepared.schema_version != DEVELOPMENT_CHECKPOINT_SCHEMA_VERSION {
        return Err("prepared development checkpoint has an unsupported schema".into());
    }
    let workspace = PathBuf::from(&prepared.workspace_root).canonicalize()?;
    let lease = crate::workspace_lease::validate_active(recovery_lease_id, &workspace, "write")?;
    if (!lease.project_id.is_empty() && lease.project_id != prepared.project_id)
        || (!lease.target_id.is_empty() && lease.target_id != prepared.target_id)
    {
        return Err(
            "recovery lease project or target does not match the prepared checkpoint".into(),
        );
    }
    let current = freeze_checkpoint(
        &json!({
            "workspace_root": prepared.workspace_root,
            "project_id": prepared.project_id,
            "target_id": prepared.target_id,
            "environment": prepared.environment,
            "tests": prepared.tests,
            "created_by": prepared.created_by,
        }),
        false,
        proof,
    )?;
    if current.schema_version != prepared.schema_version
        || current.checkpoint_id != prepared.checkpoint_id
        || current.project_id != prepared.project_id
        || current.target_id != prepared.target_id
        || current.environment != prepared.environment
        || current.workspace_root != prepared.workspace_root
        || current.repository_root != prepared.repository_root
        || current.branch != prepared.branch
        || current.commit_sha != prepared.commit_sha
        || current.tree_digest != prepared.tree_digest
        || current.dirty != prepared.dirty
        || current.status_digest != prepared.status_digest
        || current.tests != prepared.tests
    {
        return Err(
            "workspace identity no longer matches the prepared development checkpoint".into(),
        );
    }
    publish_checkpoint(prepared, true)
}

pub(crate) fn create(input: &Value) -> Result<Value, Box<dyn Error>> {
    let checkpoint = freeze_checkpoint(input, true, None)?;
    publish_checkpoint(&checkpoint, false)
}

fn freeze_checkpoint(
    input: &Value,
    validate_source_lease: bool,
    proof: Option<&IsolatedCheckpointOrigin<'_>>,
) -> Result<DevelopmentCheckpoint, Box<dyn Error>> {
    let workspace = input
        .get("workspace_root")
        .or_else(|| input.get("project_root"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("development checkpoint requires workspace_root")?;
    let project_id = input
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("development checkpoint requires project_id")?;
    let workspace = PathBuf::from(workspace).canonicalize()?;
    let created_by: DevelopmentCheckpointCreatedBy = input
        .get("created_by")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    if validate_source_lease && (proof.is_some() || !created_by.lease_id.trim().is_empty()) {
        crate::workspace_lease::validate_active(&created_by.lease_id, &workspace, "write")?;
    }
    if let Some(proof) = proof {
        if created_by.client != proof.client
            || created_by.session_id != proof.mission_id
            || project_id != proof.project_id
            || input.get("target_id").and_then(Value::as_str) != Some(proof.target_id)
            || workspace != Path::new(&proof.candidate.candidate_root).canonicalize()?
        {
            return Err("isolated checkpoint does not match its prepared Mission workspace".into());
        }
        crate::scheduler::candidate::validate_prepared_snapshot(proof.candidate, proof.storage)?;
    }
    let git = |args: &[&str]| {
        if proof.is_some() {
            crate::scheduler::candidate::checkpoint_git_text(&workspace, args)
        } else {
            git_output(&workspace, args)
        }
    };
    let repository_root =
        PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim()).canonicalize()?;
    if !workspace.starts_with(&repository_root) || (proof.is_some() && workspace != repository_root)
    {
        return Err("development checkpoint workspace is outside the Git repository".into());
    }
    let commit_sha = git(&["rev-parse", "HEAD"])?.trim().to_string();
    if proof.is_some_and(|proof| commit_sha != proof.candidate.baseline_head) {
        return Err("isolated checkpoint Git baseline changed".into());
    }
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string();
    let status = git(&crate::worktree_identity::status_arguments())?;
    let dirty = !status.trim().is_empty();
    let tree_digest = if !dirty {
        git(&["rev-parse", "HEAD^{tree}"])?.trim().to_string()
    } else if let Some(proof) = proof {
        crate::worktree_identity::prepared_worktree_tree_digest(&workspace, proof.storage)?
    } else {
        crate::worktree_identity::worktree_tree_digest(&workspace)?
    };
    let status_digest = format!("{:x}", Sha256::digest(status.as_bytes()));
    // Scheduled runs carry independent test/provenance receipts even when two
    // occurrences produce the same source tree. Scope those files to Mission,
    // while retaining content addressing for the existing general API.
    let mut identity = format!(
        "{}:{}:{}:{}",
        project_id, commit_sha, tree_digest, status_digest
    );
    if (created_by.client == "scheduler" || proof.is_some()) && !created_by.session_id.is_empty() {
        identity.push_str(&format!(":{}:{}", created_by.client, created_by.session_id));
    }
    let checkpoint_id = format!("devcp_{:x}", Sha256::digest(identity.as_bytes()));
    let tests = input
        .get("tests")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(DevelopmentCheckpoint {
        schema_version: DEVELOPMENT_CHECKPOINT_SCHEMA_VERSION.to_string(),
        checkpoint_id,
        project_id: project_id.to_string(),
        target_id: input
            .get("target_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        environment: input
            .get("environment")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        workspace_root: display_path(&workspace),
        repository_root: display_path(&repository_root),
        branch,
        commit_sha,
        tree_digest,
        dirty,
        status_digest,
        tests,
        created_by,
        artifacts: Vec::new(),
        created_at: unix_timestamp_string(),
    })
}

fn publish_checkpoint(
    checkpoint: &DevelopmentCheckpoint,
    require_exact_existing: bool,
) -> Result<Value, Box<dyn Error>> {
    let repository_root = PathBuf::from(&checkpoint.repository_root).canonicalize()?;
    let directory = repository_root.join(".himind").join("checkpoints");
    std::fs::create_dir_all(&directory)?;
    let directory = directory.canonicalize()?;
    if !directory.starts_with(&repository_root) {
        return Err("development checkpoint directory is outside the Git repository".into());
    }
    let path = directory.join(format!("{}.json", checkpoint.checkpoint_id));
    let _lock = crate::store::atomic_file::lock(&path)?;
    let bytes = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err("development checkpoint path is not an ordinary file".into());
        }
        Ok(_) => {
            let bytes = std::fs::read(&path)?;
            let existing: DevelopmentCheckpoint = serde_json::from_slice(&bytes).map_err(|_| {
                "existing development checkpoint is invalid; refusing to replace it"
            })?;
            if require_exact_existing {
                if existing != *checkpoint {
                    return Err(
                        "existing development checkpoint does not exactly match the prepared checkpoint".into(),
                    );
                }
            } else {
                validate_existing_checkpoint(&existing, checkpoint)?;
            }
            return checkpoint_result(existing, &path, bytes);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let bytes = serde_json::to_vec_pretty(checkpoint)?;
            crate::store::atomic_file::write_without_backup(&path, &bytes)?;
            bytes
        }
        Err(error) => return Err(error.into()),
    };
    checkpoint_result(checkpoint.clone(), &path, bytes)
}

fn validate_existing_checkpoint(
    existing: &DevelopmentCheckpoint,
    expected: &DevelopmentCheckpoint,
) -> Result<(), Box<dyn Error>> {
    if existing.schema_version != DEVELOPMENT_CHECKPOINT_SCHEMA_VERSION
        || existing.checkpoint_id != expected.checkpoint_id
        || existing.project_id != expected.project_id
        || existing.workspace_root != expected.workspace_root
        || existing.repository_root != expected.repository_root
        || existing.commit_sha != expected.commit_sha
        || existing.tree_digest != expected.tree_digest
        || existing.status_digest != expected.status_digest
        || existing.dirty != expected.dirty
        || (!expected.target_id.is_empty() && existing.target_id != expected.target_id)
        || (!expected.environment.is_empty() && existing.environment != expected.environment)
        || (!expected.tests.is_empty() && existing.tests != expected.tests)
        || (!expected.created_by.lease_id.is_empty()
            && existing.created_by.lease_id != expected.created_by.lease_id)
    {
        return Err(
            "existing development checkpoint identity conflicts; refusing to replace it".into(),
        );
    }
    Ok(())
}

fn checkpoint_result(
    checkpoint: DevelopmentCheckpoint,
    path: &Path,
    bytes: Vec<u8>,
) -> Result<Value, Box<dyn Error>> {
    let artifact = json!({
        "artifact_id": "development-checkpoint",
        "artifact_type": "development_checkpoint",
        "name": "Development Checkpoint",
        "uri": path.to_string_lossy(),
        "sha256": format!("{:x}", Sha256::digest(&bytes)),
        "size_bytes": bytes.len(),
    });
    Ok(json!({
        "ok": true,
        "checkpoint": checkpoint,
        "artifacts": [artifact],
    }))
}

fn git_output(workspace: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = crate::runtime::process::hidden_command("git")
        .args(["-C"])
        .arg(workspace)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "Git checkpoint command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn unix_timestamp_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_default()
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) {
        let status = crate::runtime::process::hidden_command("git")
            .current_dir(path)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {:?} failed", args);
    }

    #[test]
    fn creates_checkpoint_for_clean_repository() {
        let root = std::env::temp_dir().join(format!(
            "himind-development-checkpoint-{}-{}",
            std::process::id(),
            unix_timestamp_string()
        ));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "console.log('ok');\n").unwrap();
        git(&root, &["add", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let lease = crate::workspace_lease::acquire(&json!({
            "workspace_root": root.clone(),
            "project_id": "demo",
            "target_id": "main",
            "owner_client": "himind-ai",
            "owner_session": "session-1",
            "mode": "write"
        }))
        .unwrap();
        let lease_id = lease["lease"]["lease_id"].as_str().unwrap();

        let result = create(&json!({
            "workspace_root": root.clone(),
            "project_id": "demo",
            "target_id": "main",
            "environment": "development",
            "tests": ["unit"],
            "created_by": {
                "client": "himind-ai",
                "session_id": "session-1",
                "lease_id": lease_id
            }
        }))
        .unwrap();
        assert_eq!(
            result["checkpoint"]["schema_version"],
            DEVELOPMENT_CHECKPOINT_SCHEMA_VERSION
        );
        assert_eq!(result["checkpoint"]["dirty"], false);
        assert_eq!(result["checkpoint"]["tests"][0], "unit");
        let second = create(&json!({
            "workspace_root": root.clone(),
            "project_id": "demo",
            "target_id": "main",
            "environment": "development",
            "created_by": {
                "client": "himind-ai",
                "session_id": "session-1",
                "lease_id": lease_id
            }
        }))
        .unwrap();
        assert_eq!(
            result["checkpoint"]["tree_digest"],
            second["checkpoint"]["tree_digest"]
        );
        assert_eq!(
            result["checkpoint"]["created_at"],
            second["checkpoint"]["created_at"]
        );
        assert_eq!(second["checkpoint"]["tests"][0], "unit");
        assert_eq!(
            result["artifacts"][0]["sha256"],
            second["artifacts"][0]["sha256"]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_or_conflicting_checkpoint_is_preserved_and_rejected() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);

        let input = json!({"workspace_root":root,"project_id":"demo"});
        let result = create(&input).unwrap();
        let checkpoint_id = result["checkpoint"]["checkpoint_id"].as_str().unwrap();
        let path = root
            .join(".himind/checkpoints")
            .join(format!("{checkpoint_id}.json"));
        let original = std::fs::read(&path).unwrap();

        let mut seeded = serde_json::from_slice::<Value>(&original).unwrap();
        seeded["created_at"] = json!("preserved-original-time");
        seeded["artifacts"] =
            json!([{"artifact_id":"existing-result","uri":"artifact://existing"}]);
        let seeded_bytes = serde_json::to_vec_pretty(&seeded).unwrap();
        std::fs::write(&path, &seeded_bytes).unwrap();
        let reused = create(&input).unwrap();
        assert_eq!(
            reused["checkpoint"]["created_at"],
            "preserved-original-time"
        );
        assert_eq!(
            reused["checkpoint"]["artifacts"][0]["artifact_id"],
            "existing-result"
        );
        assert_eq!(std::fs::read(&path).unwrap(), seeded_bytes);

        let mut conflict = seeded;
        conflict["project_id"] = json!("other-project");
        std::fs::write(&path, serde_json::to_vec(&conflict).unwrap()).unwrap();
        let conflicting_bytes = std::fs::read(&path).unwrap();
        assert!(create(&input).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), conflicting_bytes);

        std::fs::write(&path, b"not-json").unwrap();
        assert!(create(&input).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not-json");

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(create(&input).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_dir());
        std::fs::remove_dir(&path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let protected = root.join("protected.txt");
            std::fs::write(&protected, b"leave this target untouched").unwrap();
            symlink(&protected, &path).unwrap();
            assert!(create(&input).is_err());
            assert!(std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(
                std::fs::read(&protected).unwrap(),
                b"leave this target untouched"
            );
            std::fs::remove_file(&path).unwrap();
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prepared_checkpoint_publishes_across_leases_without_rewriting_origin() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);

        let original = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "target_id": "main",
            "owner_client": "scheduler",
            "owner_session": "origin-session",
            "mode": "write"
        }))
        .unwrap();
        let original_id = original["lease"]["lease_id"].as_str().unwrap();
        let prepared = prepare(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "target_id": "main",
            "environment": "candidate",
            "tests": ["cargo test --locked"],
            "created_by": {
                "client": "scheduler",
                "session_id": "origin-session",
                "lease_id": original_id
            }
        }))
        .unwrap();
        let prepared_created_at = prepared.created_at.clone();
        crate::workspace_lease::release(&json!({"lease_id": original_id})).unwrap();

        let recovery = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "target_id": "main",
            "owner_client": "scheduler",
            "owner_session": "recovery-session",
            "mode": "write"
        }))
        .unwrap();
        let recovery_id = recovery["lease"]["lease_id"].as_str().unwrap();
        let published = publish_prepared(&prepared, recovery_id).unwrap();
        assert_eq!(published["checkpoint"]["created_at"], prepared_created_at);
        assert_eq!(
            published["checkpoint"]["created_by"],
            json!({
                "client": "scheduler",
                "session_id": "origin-session",
                "lease_id": original_id
            })
        );
        assert_eq!(
            published["checkpoint"]["tests"],
            json!(["cargo test --locked"])
        );
        crate::workspace_lease::release(&json!({"lease_id": recovery_id})).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prepared_checkpoint_rejects_worktree_changes_before_publish() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let original = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "owner_client": "scheduler",
            "owner_session": "origin-session",
            "mode": "write"
        }))
        .unwrap();
        let original_id = original["lease"]["lease_id"].as_str().unwrap();
        let prepared = prepare(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "created_by": {"lease_id": original_id}
        }))
        .unwrap();
        crate::workspace_lease::release(&json!({"lease_id": original_id})).unwrap();
        std::fs::write(root.join("app.js"), "changed\n").unwrap();
        let recovery = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "owner_client": "scheduler",
            "owner_session": "recovery-session",
            "mode": "write"
        }))
        .unwrap();
        let recovery_id = recovery["lease"]["lease_id"].as_str().unwrap();
        assert!(publish_prepared(&prepared, recovery_id).is_err());
        let path = root
            .join(".himind/checkpoints")
            .join(format!("{}.json", prepared.checkpoint_id));
        assert!(!path.exists());
        crate::workspace_lease::release(&json!({"lease_id": recovery_id})).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn scheduled_missions_with_the_same_tree_keep_distinct_checkpoint_receipts() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "."]);
        git(
            &root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );
        let lease =
            crate::workspace_lease::RuntimeLeaseGuard::acquire(&root, "identical-tree", 120)
                .unwrap();
        let freeze = |session: &str| {
            prepare(&json!({
            "workspace_root":root, "project_id":"demo", "tests":["unit"],
            "created_by":{"client":"scheduler", "session_id":session, "lease_id":lease.lease_id()},
        })).unwrap()
        };
        let first = freeze("mission-one");
        let second = freeze("mission-two");
        assert_eq!(first.tree_digest, second.tree_digest);
        assert_ne!(first.checkpoint_id, second.checkpoint_id);
        let one = publish_prepared(&first, lease.lease_id()).unwrap();
        let two = publish_prepared(&second, lease.lease_id()).unwrap();
        assert_eq!(one["checkpoint"]["created_by"]["session_id"], "mission-one");
        assert_eq!(two["checkpoint"]["created_by"]["session_id"], "mission-two");
        assert_eq!(publish_prepared(&first, lease.lease_id()).unwrap(), one);
        drop(lease);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prepared_checkpoint_replay_reuses_exact_file() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let original = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "owner_client": "scheduler",
            "owner_session": "origin-session",
            "mode": "write"
        }))
        .unwrap();
        let original_id = original["lease"]["lease_id"].as_str().unwrap();
        let prepared = prepare(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "created_by": {"client": "scheduler", "session_id": "origin-session", "lease_id": original_id}
        }))
        .unwrap();
        crate::workspace_lease::release(&json!({"lease_id": original_id})).unwrap();
        let recovery = crate::workspace_lease::acquire(&json!({
            "workspace_root": root,
            "project_id": "demo",
            "owner_client": "scheduler",
            "owner_session": "recovery-session",
            "mode": "write"
        }))
        .unwrap();
        let recovery_id = recovery["lease"]["lease_id"].as_str().unwrap();
        let first = publish_prepared(&prepared, recovery_id).unwrap();
        let path = PathBuf::from(first["artifacts"][0]["uri"].as_str().unwrap());
        let bytes = std::fs::read(&path).unwrap();
        let second = publish_prepared(&prepared, recovery_id).unwrap();
        assert_eq!(first, second);
        assert_eq!(bytes, std::fs::read(path).unwrap());
        crate::workspace_lease::release(&json!({"lease_id": recovery_id})).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dirty_checkpoint_matches_candidate_without_touching_staging() {
        let root = std::env::temp_dir().join(format!("hc{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(root.join(".himind/checkpoints")).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join(".gitignore"), "/.himind/\n").unwrap();
        std::fs::write(root.join("app.js"), "initial\n").unwrap();
        git(&root, &["add", "--", ".gitignore", "app.js"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        std::fs::write(root.join(".himind/checkpoints/stale.json"), "{}").unwrap();
        std::fs::write(root.join("app.js"), "staged\n").unwrap();
        git(&root, &["add", "--", "app.js"]);
        std::fs::remove_file(root.join("app.js")).unwrap();
        std::fs::write(root.join("新文件 notes.txt"), "replacement\n").unwrap();

        let index_before = std::fs::read(root.join(".git/index")).unwrap();
        let checkpoint = create(&json!({"workspace_root":root,"project_id":"demo"})).unwrap();
        let candidate = crate::workflow::current_candidate_identity(&json!({
            "workspace_root":root, "allow_dirty":true,
            "development_checkpoint":checkpoint["checkpoint"]
        }))
        .unwrap();
        let tree = candidate["candidate"]["tree_digest"].as_str().unwrap();
        let paths = git_output(
            &root,
            &["-c", "core.quotePath=false", "ls-tree", "--name-only", tree],
        )
        .unwrap();
        assert_eq!(
            paths.lines().collect::<Vec<_>>(),
            [".gitignore", "新文件 notes.txt"]
        );
        assert_eq!(
            index_before,
            std::fs::read(root.join(".git/index")).unwrap()
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
