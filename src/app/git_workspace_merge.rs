//! Project workspace integration uses Git's merge machinery on an isolated checkout.
use super::{git_path, read_project, GitWorkspace};
use crate::session_service::workspace_browser;
use crate::store::atomic_file;
use crate::workspace_registry::{normalize_path, paths_equal, Registry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    workspace_root: String,
    source_head: Option<String>,
    target_head: Option<String>,
    method: Option<Method>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Method {
    Squash,
    Merge,
}

#[derive(Deserialize, Serialize)]
struct Integration {
    source: String,
    source_head: String,
    target: String,
    target_head: String,
    target_branch: String,
    prepared: Option<String>,
    method: Method,
    checkout: PathBuf,
    state: String,
}

fn run(path: &str, args: &[&str], limit: usize) -> Result<workspace_browser::GitOutput, String> {
    let mut command = workspace_browser::git(Path::new(path), &[])?;
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        "merge.autoStash=false",
        "-c",
        "rerere.enabled=false",
    ]);
    command.args(args);
    Ok(workspace_browser::git_output(command, limit)?)
}

fn text(path: &str, args: &[&str]) -> Result<String, String> {
    let output = run(path, args, 128 * 1024)?;
    if !output.status.success() || output.truncated {
        return Err(format!(
            "PROJECT_GIT_{}_FAILED",
            args[0].replace('-', "_").to_ascii_uppercase()
        ));
    }
    String::from_utf8(output.bytes).map_err(|_| "PROJECT_GIT_OUTPUT_INVALID".into())
}

fn oid(path: &str, args: &[&str]) -> Result<String, String> {
    let value = text(path, args)?;
    let hash = value.trim();
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("PROJECT_GIT_COMMIT_INVALID".into());
    }
    Ok(hash.into())
}

fn ensure_repository(source: &str, target: &str) -> Result<String, String> {
    for path in [source, target] {
        let normalized = normalize_path(path)?;
        if !git_path(path, "--show-toplevel")?.is_some_and(|top| paths_equal(&top, &normalized)) {
            return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
        }
    }
    let common = git_path(target, "--git-common-dir")?.ok_or("PROJECT_GIT_WORKSPACE_CHANGED")?;
    if !git_path(source, "--git-common-dir")?.is_some_and(|path| paths_equal(&path, &common)) {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    Ok(common)
}

fn ensure_target(target: &str, branch: &str) -> Result<String, String> {
    let current = text(target, &["symbolic-ref", "--short", "HEAD"])?;
    if current.trim_end() != branch {
        return Err("PROJECT_GIT_TARGET_CHANGED".into());
    }
    oid(target, &["rev-parse", "HEAD"])
}

fn require_plain_workspace(path: &str) -> Result<(), String> {
    let output = run(path, &["ls-files", "--stage", "-z"], 8 * 1024 * 1024)?;
    if output.truncated || !output.status.success() {
        return Err("PROJECT_GIT_INDEX_UNAVAILABLE".into());
    }
    if output
        .bytes
        .split(|byte| *byte == 0)
        .any(|row| row.starts_with(b"160000 "))
    {
        return Err("PROJECT_GIT_SUBMODULE_FLOW_REQUIRED".into());
    }
    // The host does not execute repository-defined merge drivers.
    let drivers = run(
        path,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            r"^(merge\..*\.driver|filter\..*\.(clean|smudge|process)|extensions\.partialclone|remote\..*\.promisor)$",
        ],
        8192,
    )?;
    if drivers.truncated || drivers.status.code() != Some(1) {
        return Err("PROJECT_GIT_CUSTOM_MERGE_DRIVER".into());
    }
    Ok(())
}

fn save(path: &Path, integration: &Integration) -> Result<(), String> {
    atomic_file::atomic_write(
        path,
        &serde_json::to_vec(integration).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn load(path: &Path) -> Result<Option<Integration>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn identity(row: &GitWorkspace) -> Result<(&str, &str), String> {
    Ok((
        row.target_path
            .as_deref()
            .ok_or("PROJECT_GIT_TARGET_UNAVAILABLE")?,
        row.target_branch
            .as_deref()
            .ok_or("PROJECT_GIT_TARGET_UNAVAILABLE")?,
    ))
}

fn review(row: &GitWorkspace, previous: Option<Integration>) -> Result<Value, String> {
    let (target, branch) = identity(row)?;
    let source = oid(&row.path, &["rev-parse", "HEAD"])?;
    let target_head = ensure_target(target, branch)?;
    let range = format!("{target_head}...{source}");
    let output = run(
        &row.path,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            "--patch",
            &range,
        ],
        192 * 1024,
    )?;
    if !output.status.success() && !output.truncated {
        return Err("PROJECT_GIT_DIFF_UNAVAILABLE".into());
    }
    Ok(json!({
        "source_head": source, "target_head": target_head, "target_path": target, "target_branch": branch,
        "source_dirty": workspace_browser::changes(&row.path)?.has_changes(),
        "target_dirty": workspace_browser::changes(target)?.has_changes(),
        "diff": String::from_utf8_lossy(&output.bytes), "truncated": output.truncated,
        "integration": previous.filter(|record| paths_equal(&row.path, &record.source)),
    }))
}

fn checkout_path(root: &Path) -> PathBuf {
    root.join(format!("w-{:016x}", rand::random::<u64>()))
}

fn start(
    row: &GitWorkspace,
    request: &Request,
    record: &Path,
    directory: &Path,
) -> Result<Integration, String> {
    let (target, branch) = identity(row)?;
    let target_head = ensure_target(target, branch)?;
    let source_head = oid(&row.path, &["rev-parse", "HEAD"])?;
    if request.target_head.as_deref() != Some(&target_head)
        || request.source_head.as_deref() != Some(&source_head)
    {
        return Err("PROJECT_GIT_REVIEW_CHANGED".into());
    }
    require_plain_workspace(&row.path)?;
    require_plain_workspace(target)?;
    if workspace_browser::changes(&row.path)?.has_changes() {
        return Err("PROJECT_GIT_SOURCE_DIRTY".into());
    }
    let mut integration = Integration {
        source: row.path.clone(),
        source_head,
        target: target.into(),
        target_head,
        target_branch: branch.into(),
        prepared: None,
        method: request.method.unwrap_or(Method::Squash),
        checkout: checkout_path(directory),
        state: "preparing".into(),
    };
    let _source = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(&row.path),
        "git-integration-source",
        120,
    )
    .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    save(record, &integration)?;
    prepare_merge(&mut integration, record)?;
    if integration.state == "conflict" {
        return Ok(integration);
    }
    prepare_commit(&mut integration, record)?;
    synchronize(&mut integration, record)?;
    Ok(integration)
}

fn prepare_merge(integration: &mut Integration, record: &Path) -> Result<(), String> {
    let checkout = integration
        .checkout
        .to_str()
        .ok_or("PROJECT_GIT_WORKSPACE_CHANGED")?;
    if !integration.checkout.exists() {
        text(
            &integration.target,
            &[
                "worktree",
                "add",
                "--detach",
                checkout,
                &integration.target_head,
            ],
        )?;
    }
    ensure_repository(checkout, &integration.target)?;
    if oid(checkout, &["rev-parse", "HEAD"])? != integration.target_head {
        return Err("PROJECT_GIT_PREPARATION_CHANGED".into());
    }
    if !text(checkout, &["ls-files", "--unmerged"])?.is_empty() {
        integration.state = "conflict".into();
        return save(record, integration);
    }
    if !text(
        checkout,
        &["status", "--porcelain=v1", "--untracked-files=normal"],
    )?
    .is_empty()
    {
        return Err("PROJECT_GIT_PREPARATION_CHANGED".into());
    }
    let strategy = if integration.method == Method::Squash {
        "--squash"
    } else {
        "--no-ff"
    };
    let merged = run(
        checkout,
        &["merge", strategy, "--no-commit", &integration.source_head],
        96 * 1024,
    )?;
    if !merged.status.success() {
        if text(checkout, &["ls-files", "--unmerged"])?.is_empty() {
            return Err("PROJECT_GIT_MERGE_FAILED".into());
        }
        integration.state = "conflict".into();
        return save(record, integration);
    }
    integration.state = "needs_commit".into();
    save(record, integration)
}

fn prepare_commit(integration: &mut Integration, record: &Path) -> Result<(), String> {
    let checkout = integration
        .checkout
        .to_str()
        .ok_or("PROJECT_GIT_WORKSPACE_CHANGED")?;
    ensure_repository(checkout, &integration.target)?;
    let head = oid(checkout, &["rev-parse", "HEAD"])?;
    if head != integration.target_head {
        let expected = format!("HiMind-Source: {}", integration.source_head);
        if !text(checkout, &["log", "-1", "--format=%B"])?
            .lines()
            .any(|line| line == expected)
            || oid(checkout, &["rev-parse", "HEAD^1"])? != integration.target_head
        {
            return Err("PROJECT_GIT_PREPARATION_CHANGED".into());
        }
        integration.prepared = Some(head);
        integration.state = "pending_sync".into();
        return save(record, integration);
    }
    if !text(checkout, &["ls-files", "--unmerged"])?.is_empty() {
        return Err("PROJECT_GIT_CONFLICT_REMAINS".into());
    }
    if !text(
        checkout,
        &["status", "--porcelain=v1", "--untracked-files=normal"],
    )?
    .lines()
    .all(|line| line.as_bytes().get(1) == Some(&b' '))
    {
        return Err("PROJECT_GIT_RESOLUTION_NOT_STAGED".into());
    }
    let tip = if text(checkout, &["diff", "--cached", "--name-only"])?.is_empty() {
        integration.target_head.clone()
    } else {
        let message = format!(
            "Integrate workspace into {}\n\nHiMind-Source: {}",
            integration.target_branch, integration.source_head
        );
        let mut command = workspace_browser::git(Path::new(checkout), &[])?;
        command.env_remove("GIT_CONFIG_GLOBAL").args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            &message,
        ]);
        if !workspace_browser::git_output(command, 32 * 1024)?
            .status
            .success()
        {
            return Err("PROJECT_GIT_COMMIT_FAILED".into());
        }
        oid(checkout, &["rev-parse", "HEAD"])?
    };
    integration.prepared = Some(tip);
    integration.state = "pending_sync".into();
    save(record, integration)
}

fn synchronize(integration: &mut Integration, record: &Path) -> Result<(), String> {
    let _target = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(&integration.target),
        "git-integration-target",
        120,
    )
    .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    let prepared = integration
        .prepared
        .as_deref()
        .ok_or("PROJECT_GIT_PREPARATION_REQUIRED")?;
    let target_head = ensure_target(&integration.target, &integration.target_branch)?;
    if target_head != prepared {
        if target_head != integration.target_head {
            return Err("PROJECT_GIT_TARGET_CHANGED".into());
        }
        let result = run(
            &integration.target,
            &["merge", "--ff-only", "--no-autostash", prepared],
            96 * 1024,
        )?;
        if !result.status.success() {
            return Ok(()); // Git leaves conflicting local changes in place.
        }
    }
    if ensure_target(&integration.target, &integration.target_branch)? != prepared {
        return Err("PROJECT_GIT_TARGET_CHANGED".into());
    }
    integration.state = "integrated".into();
    save(record, integration)?;
    if integration.checkout.is_dir() {
        if let Some(checkout) = integration.checkout.to_str() {
            let _ = run(&integration.target, &["worktree", "remove", checkout], 8192);
        }
    }
    Ok(())
}

pub(crate) fn invoke(operation: &str, input: Value) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(input).map_err(|_| "PROJECT_GIT_REQUEST_INVALID")?;
    let workspace = normalize_path(&request.workspace_root)?;
    let registry = Registry::load().map_err(|error| error.to_string())?;
    let inventory = read_project(&registry, &request.project_id)?;
    let row = inventory
        .workspaces
        .iter()
        .find(|row| !row.main && paths_equal(&row.path, &workspace))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let (target, branch) = identity(row)?;
    let common = ensure_repository(&row.path, target)?;
    let directory = crate::store::paths::agent_home()
        .join("data")
        .join("git-integration");
    let key = format!("{:x}", Sha256::digest(format!("{common}\0{branch}")));
    let record = directory.join(format!("{key}.json"));
    if operation == "workspace.git.review" {
        return review(row, load(&record)?);
    }
    let _lock = atomic_file::lock(&record).map_err(|error| error.to_string())?;
    let mut previous = load(&record)?;
    if let Some(existing) = &previous {
        let same =
            paths_equal(&existing.source, &row.path) && paths_equal(&existing.target, target);
        if existing.state != "integrated" && !same {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
        if same
            && existing.state == "integrated"
            && request.source_head.as_deref() == Some(&existing.source_head)
        {
            return serde_json::to_value(existing).map_err(|error| error.to_string());
        }
    }
    let result = if operation == "workspace.git.resume" {
        let integration = previous
            .as_mut()
            .ok_or("PROJECT_GIT_PREPARATION_REQUIRED")?;
        if !paths_equal(&integration.source, &row.path) || !paths_equal(&integration.target, target)
        {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
        if integration.state == "preparing" {
            prepare_merge(integration, &record)?;
            if integration.state == "conflict" {
                return serde_json::to_value(integration).map_err(|error| error.to_string());
            }
        }
        if matches!(integration.state.as_str(), "conflict" | "needs_commit") {
            prepare_commit(integration, &record)?;
        }
        if integration.state == "pending_sync" {
            synchronize(integration, &record)?;
        }
        serde_json::to_value(integration)
    } else {
        if previous
            .as_ref()
            .is_some_and(|item| item.state != "integrated")
        {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
        serde_json::to_value(start(row, &request, &record, &directory)?)
    };
    result.map_err(|error| error.to_string())
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::tests::{git, Fixture};
    use super::*;
    use std::fs;

    fn fixture(conflict: bool) -> (Fixture, GitWorkspace, Request, PathBuf) {
        let fixture = Fixture::new();
        let main = fixture.0.join("main");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-b", "trunk"]);
        git(&main, &["config", "user.name", "HiMind Fixture"]);
        git(&main, &["config", "user.email", "fixture@example.invalid"]);
        fs::write(main.join("feature.txt"), "base\n").unwrap();
        fs::write(main.join("other.txt"), "keep\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "base"]);
        let source = fixture.0.join("source");
        git(
            &main,
            &["worktree", "add", "-b", "task", source.to_str().unwrap()],
        );
        fs::write(source.join("feature.txt"), "source\n").unwrap();
        git(&source, &["commit", "-am", "feat"]);
        if conflict {
            fs::write(main.join("feature.txt"), "target\n").unwrap();
            git(&main, &["commit", "-am", "target"]);
        }
        let source = normalize_path(source.to_str().unwrap()).unwrap();
        let target = normalize_path(main.to_str().unwrap()).unwrap();
        let request = Request {
            project_id: "fixture".into(),
            workspace_root: source.clone(),
            source_head: Some(oid(&source, &["rev-parse", "HEAD"]).unwrap()),
            target_head: Some(oid(&target, &["rev-parse", "HEAD"]).unwrap()),
            method: None,
        };
        let row = GitWorkspace {
            path: source,
            branch: Some("task".into()),
            main: false,
            external: false,
            locked: false,
            target_path: Some(target),
            target_branch: Some("trunk".into()),
            head: request.source_head.clone(),
            prunable: false,
        };
        let operations = fixture.0.join("operations");
        fs::create_dir(&operations).unwrap();
        (fixture, row, request, operations)
    }

    #[test]
    fn squash_applies_one_commit_while_preserving_an_unrelated_target_edit() {
        let (_fixture, row, request, operations) = fixture(false);
        let (target, _) = identity(&row).unwrap();
        fs::write(Path::new(target).join("other.txt"), "user edit\n").unwrap();
        assert!(review(&row, None).unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("feature.txt"));
        let receipt = operations.join("record.json");
        let record = start(&row, &request, &receipt, &operations).unwrap();
        assert_eq!(record.state, "integrated");
        assert!(!record.checkout.exists());
        assert_eq!(
            fs::read_to_string(Path::new(target).join("other.txt")).unwrap(),
            "user edit\n"
        );
        assert_eq!(
            fs::read_to_string(Path::new(target).join("feature.txt")).unwrap(),
            "source\n"
        );
        assert_eq!(
            oid(target, &["rev-parse", "HEAD^1"]).unwrap(),
            request.target_head.unwrap()
        );
        assert!(oid(target, &["rev-parse", "HEAD^2"]).is_err());
        assert_eq!(load(&receipt).unwrap().unwrap().prepared, record.prepared);
    }

    #[test]
    fn conflict_resolution_isolated_and_overlap_in_target_defers_sync() {
        let (_fixture, row, mut request, operations) = fixture(true);
        request.method = Some(Method::Merge);
        let (target, _) = identity(&row).unwrap();
        let receipt = operations.join("record.json");
        let mut record = start(&row, &request, &receipt, &operations).unwrap();
        assert_eq!(record.state, "conflict");
        let target_file = Path::new(target).join("feature.txt");
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "target\n");
        assert!(prepare_commit(&mut record, &receipt).is_err());
        fs::write(record.checkout.join("feature.txt"), "resolved\n").unwrap();
        git(&record.checkout, &["add", "feature.txt"]);
        prepare_commit(&mut record, &receipt).unwrap();
        fs::write(&target_file, "new user edit\n").unwrap();
        synchronize(&mut record, &receipt).unwrap();
        assert_eq!(record.state, "pending_sync");
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "new user edit\n");
        fs::write(&target_file, "target\n").unwrap();
        synchronize(&mut record, &receipt).unwrap();
        assert_eq!(record.state, "integrated");
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "resolved\n");
        assert_eq!(
            oid(target, &["rev-parse", "HEAD^2"]).unwrap(),
            request.source_head.unwrap()
        );
    }
}
