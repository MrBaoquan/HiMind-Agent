//! Project workspace integration uses Git's merge machinery on an isolated checkout.
use super::{git_path, read_project, GitWorkspace};
use crate::session_service::workspace_browser;
use crate::store::atomic_file;
use crate::workspace_registry::{normalize_path, paths_equal, Registry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[path = "git_workspace_pull.rs"]
pub(super) mod pull;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    workspace_root: String,
    source_head: Option<String>,
    target_head: Option<String>,
    through_commit: Option<String>,
    title: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    through_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pull_request: Option<pull::PullRequest>,
    #[serde(default)]
    submodules: bool,
    target: String,
    target_head: String,
    target_branch: String,
    prepared: Option<String>,
    method: Method,
    checkout: PathBuf,
    state: String,
}

impl Integration {
    fn included_head(&self) -> &str {
        self.through_commit.as_deref().unwrap_or(&self.source_head)
    }

    fn finished(&self) -> bool {
        matches!(self.state.as_str(), "integrated" | "remote_closed")
    }
}

pub(super) fn run(
    path: &str,
    args: &[&str],
    limit: usize,
) -> Result<workspace_browser::GitOutput, String> {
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

pub(super) fn text(path: &str, args: &[&str]) -> Result<String, String> {
    let output = run(path, args, 128 * 1024)?;
    if !output.status.success() || output.truncated {
        return Err(format!(
            "PROJECT_GIT_{}_FAILED",
            args[0].replace('-', "_").to_ascii_uppercase()
        ));
    }
    String::from_utf8(output.bytes).map_err(|_| "PROJECT_GIT_OUTPUT_INVALID".into())
}

pub(super) fn oid(path: &str, args: &[&str]) -> Result<String, String> {
    let value = text(path, args)?;
    let hash = value.trim();
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("PROJECT_GIT_COMMIT_INVALID".into());
    }
    Ok(hash.into())
}

pub(super) fn ensure_repository(source: &str, target: &str) -> Result<String, String> {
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

pub(super) fn ensure_target(target: &str, branch: &str) -> Result<String, String> {
    let current = text(target, &["symbolic-ref", "--short", "HEAD"])?;
    if current.trim_end() != branch {
        return Err("PROJECT_GIT_TARGET_CHANGED".into());
    }
    oid(target, &["rev-parse", "HEAD"])
}

pub(super) fn require_local_processing(path: &str) -> Result<(), String> {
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

fn target_repository(row: &GitWorkspace, target: &str) -> Result<String, String> {
    if !row.independent_clone {
        return ensure_repository(&row.path, target);
    }
    if row.managed_id.is_none() {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    for path in [row.path.as_str(), target] {
        if !git_path(path, "--show-toplevel")?.is_some_and(|top| paths_equal(&top, path)) {
            return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
        }
    }
    git_path(target, "--git-common-dir")?.ok_or_else(|| "PROJECT_GIT_WORKSPACE_CHANGED".into())
}

const REVIEW_COMMIT_LIMIT: usize = 100;

fn source_commits(path: &str, target: &str, source: &str) -> Result<Vec<String>, String> {
    let range = format!("{target}..{source}");
    let output = text(
        path,
        &["rev-list", "--first-parent", "--max-count=101", &range],
    )?;
    Ok(output.lines().map(str::to_owned).collect())
}

fn reviewed_commit<'a>(
    commits: &[String],
    source: &'a str,
    selected: Option<&'a str>,
) -> Result<&'a str, String> {
    match selected {
        None => Ok(source),
        Some(commit)
            if commits
                .iter()
                .take(REVIEW_COMMIT_LIMIT)
                .any(|candidate| candidate == commit) =>
        {
            Ok(commit)
        }
        _ => Err("PROJECT_GIT_COMMIT_OUTSIDE_REVIEW".into()),
    }
}

fn receipt_in_target(target: &str, tip: &str, receipt: &Integration) -> bool {
    receipt.prepared.as_deref().is_some_and(|prepared| {
        run(
            target,
            &["merge-base", "--is-ancestor", prepared, tip],
            8192,
        )
        .is_ok_and(|result| result.status.success())
    })
}

pub(super) fn fully_integrated(project: &str, source: &str, head: &str) -> Result<bool, String> {
    let registry = Registry::load().map_err(|error| error.to_string())?;
    let inventory = read_project(&registry, project)?;
    let row = inventory
        .workspaces
        .iter()
        .find(|row| paths_equal(&row.path, source))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let (target, branch) = identity(row)?;
    let common = target_repository(row, target)?;
    let target_tip = ensure_target(target, branch)?;
    let directory = crate::store::paths::agent_home()
        .join("data")
        .join("git-integration");
    let key = format!("{:x}", Sha256::digest(format!("{common}\0{branch}")));
    let current = load(&directory.join(format!("{key}.json")))?
        .filter(|record| paths_equal(&record.source, source));
    let receipt = match current {
        Some(receipt) => Some(receipt),
        None => {
            let identity = format!("{:x}", Sha256::digest(source));
            load(&directory.join(&key).join(format!("{identity}.json")))?
        }
    };
    Ok(receipt.is_some_and(|record| {
        record.state == "integrated"
            && record.source_head == head
            && record.through_commit.is_none()
            && receipt_in_target(target, &target_tip, &record)
    }))
}

fn review(
    row: &GitWorkspace,
    previous: Option<Integration>,
    selected: Option<&str>,
) -> Result<Value, String> {
    let (target, branch) = identity(row)?;
    let source = oid(&row.path, &["rev-parse", "HEAD"])?;
    let target_head = ensure_target(target, branch)?;
    let commits = source_commits(&row.path, &target_head, &source)?;
    let included = reviewed_commit(&commits, &source, selected)?;
    let range = format!("{target_head}...{included}");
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
        "reviewed_commit": included, "source_commits": commits.iter().take(REVIEW_COMMIT_LIMIT).collect::<Vec<_>>(),
        "pull_requests": row.branch.as_deref().is_some_and(|source| source != branch)
            && pull::repository(target, branch).is_ok(),
        "source_dirty": workspace_browser::changes(&row.path)?.has_changes(),
        "target_dirty": workspace_browser::changes(target)?.has_changes(),
        "diff": String::from_utf8_lossy(&output.bytes), "truncated": output.truncated,
        "integration": previous.filter(|record| paths_equal(&row.path, &record.source)
            && (record.state != "integrated" || receipt_in_target(target, &target_head, record))),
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
    let _source = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(&row.path),
        "git-integration-source",
        120,
    )
    .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    let target_head = ensure_target(target, branch)?;
    let source_head = oid(&row.path, &["rev-parse", "HEAD"])?;
    if request.target_head.as_deref() != Some(&target_head)
        || request.source_head.as_deref() != Some(&source_head)
    {
        return Err("PROJECT_GIT_REVIEW_CHANGED".into());
    }
    let submodules = row.independent_clone
        || super::submodules::has_gitlinks(&row.path)?
        || super::submodules::has_gitlinks(target)?;
    require_local_processing(&row.path)?;
    require_local_processing(target)?;
    if workspace_browser::changes(&row.path)?.has_changes() {
        return Err("PROJECT_GIT_SOURCE_DIRTY".into());
    }
    let method = request.method.unwrap_or(Method::Squash);
    let commits = source_commits(&row.path, &target_head, &source_head)?;
    let included = reviewed_commit(&commits, &source_head, request.through_commit.as_deref())?;
    let through_commit = (included != source_head).then(|| included.to_owned());
    if through_commit.is_some() && method != Method::Squash {
        return Err("PROJECT_GIT_PARTIAL_REQUIRES_SQUASH".into());
    }
    if submodules {
        super::submodules::validate_parent_commit(
            &request.project_id,
            &row.path,
            &target_head,
            included,
        )?;
    }
    if row.independent_clone {
        // Import the reviewed commit into the target object store before using
        // the ordinary isolated checkout. A checkout is never shared by clones.
        let source_ref = format!("refs/himind/integration/{included}");
        text(
            target,
            &[
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.file.allow=always",
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--",
                &row.path,
                &format!("{included}:{source_ref}"),
            ],
        )?;
        if oid(target, &["rev-parse", &source_ref])? != included {
            return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
        }
    }
    let mut integration = Integration {
        source: row.path.clone(),
        source_head,
        through_commit,
        pull_request: None,
        submodules,
        target: target.into(),
        target_head,
        target_branch: branch.into(),
        prepared: None,
        method,
        checkout: checkout_path(directory),
        state: "preparing".into(),
    };
    save(record, &integration)?;
    prepare_merge(&mut integration, record)?;
    if integration.state == "conflict" {
        return Ok(integration);
    }
    prepare_commit(&mut integration, record)?;
    synchronize(&request.project_id, &mut integration, record)?;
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
        &[
            "merge",
            strategy,
            "--no-commit",
            integration.included_head(),
        ],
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
        let expected = format!("HiMind-Source: {}", integration.included_head());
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
            integration.target_branch,
            integration.included_head()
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

fn synchronize(project: &str, integration: &mut Integration, record: &Path) -> Result<(), String> {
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
    if target_head != prepared && target_head != integration.target_head {
        return Err("PROJECT_GIT_TARGET_CHANGED".into());
    }
    match super::submodules::validate_pointer_changes(
        project,
        &integration.source,
        &integration.target,
        &integration.target_head,
        prepared,
    ) {
        Ok(changed) => integration.submodules |= changed,
        Err(error) => {
            if target_head != prepared {
                integration.prepared = None;
                integration.state = "needs_commit".into();
                save(record, integration)?;
            }
            return Err(error);
        }
    }
    if target_head != prepared {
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
    if integration.submodules
        && super::submodules::initialized_links_need_sync(&integration.target)?
    {
        integration.state = "submodules_pending_sync".into();
        return save(record, integration);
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
    let common = target_repository(row, target)?;
    let directory = crate::store::paths::agent_home()
        .join("data")
        .join("git-integration");
    let key = format!("{:x}", Sha256::digest(format!("{common}\0{branch}")));
    let record = directory.join(format!("{key}.json"));
    let history = directory.join(&key);
    let receipt_path = |source: &str| {
        let identity = format!("{:x}", Sha256::digest(source));
        history.join(format!("{identity}.json"))
    };
    if operation == "workspace.git.review" {
        let latest = load(&record)?.filter(|receipt| paths_equal(&receipt.source, &row.path));
        let latest = match latest {
            Some(receipt) => Some(receipt),
            None => load(&receipt_path(&row.path))?,
        };
        return review(row, latest, request.through_commit.as_deref());
    }
    let _lock = atomic_file::lock(&record).map_err(|error| error.to_string())?;
    let mut previous = load(&record)?;
    if let Some(existing) = &previous {
        let same =
            paths_equal(&existing.source, &row.path) && paths_equal(&existing.target, target);
        if !existing.finished() && !same {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
    }
    if operation.starts_with("workspace.git.pr.") {
        if operation == "workspace.git.pr.create" {
            if let Some(existing) = previous.as_ref().filter(|item| item.finished()) {
                save(&receipt_path(&existing.source), existing)?;
            }
            return serde_json::to_value(pull::create(row, &request, previous.as_ref(), &record)?)
                .map_err(|error| error.to_string());
        }
        let integration = previous.as_mut().ok_or("PROJECT_GIT_PR_UNAVAILABLE")?;
        if !paths_equal(&integration.source, &row.path) || !paths_equal(&integration.target, target)
        {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
        pull::refresh(integration, &record)?;
        if operation == "workspace.git.pr.sync" && integration.state == "remote_pending_sync" {
            pull::synchronize(integration, &record, &key)?;
        }
        return serde_json::to_value(integration).map_err(|error| error.to_string());
    }
    if operation == "workspace.git.reprepare" {
        let old = previous
            .as_ref()
            .ok_or("PROJECT_GIT_PREPARATION_REQUIRED")?;
        if old.finished()
            || old.pull_request.is_some()
            || !paths_equal(&old.source, &row.path)
            || request.target_head.as_deref() == Some(old.target_head.as_str())
            || request.target_head.as_deref() == old.prepared.as_deref()
            || request.through_commit != old.through_commit
        {
            return Err("PROJECT_GIT_REVIEW_CHANGED".into());
        }
        let saved = directory
            .join("recovery")
            .join(format!("{key}-{:016x}.json", rand::random::<u64>()));
        save(&saved, old)?;
        return serde_json::to_value(start(row, &request, &record, &directory)?)
            .map_err(|error| error.to_string());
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
        if matches!(
            integration.state.as_str(),
            "pending_sync" | "submodules_pending_sync"
        ) {
            synchronize(&request.project_id, integration, &record)?;
        }
        serde_json::to_value(integration)
    } else {
        if previous.as_ref().is_some_and(|item| !item.finished()) {
            return Err("PROJECT_GIT_TARGET_PENDING".into());
        }
        if let Some(existing) = &previous {
            save(&receipt_path(&existing.source), existing)?;
        }
        if let Some(receipt) = load(&receipt_path(&row.path))? {
            let requested = request
                .through_commit
                .as_deref()
                .or(request.source_head.as_deref());
            let current_target = ensure_target(target, branch)?;
            if request.source_head.as_deref() == Some(receipt.source_head.as_str())
                && requested == Some(receipt.included_head())
                && receipt_in_target(target, &current_target, &receipt)
            {
                return serde_json::to_value(receipt).map_err(|error| error.to_string());
            }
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

    pub(super) fn fixture(conflict: bool) -> (Fixture, GitWorkspace, Request, PathBuf) {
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
            through_commit: None,
            title: None,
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
            managed_id: None,
            independent_clone: false,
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
        assert!(review(&row, None, None).unwrap()["diff"]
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
    fn squash_through_reviewed_commit_leaves_the_rest_of_the_snapshot_out() {
        let (_fixture, row, mut request, operations) = fixture(false);
        let selected = request.source_head.clone().unwrap();
        let (target, _) = identity(&row).unwrap();
        fs::write(Path::new(&row.path).join("follow-up.txt"), "follow-up\n").unwrap();
        git(Path::new(&row.path), &["add", "follow-up.txt"]);
        git(Path::new(&row.path), &["commit", "-m", "follow-up"]);
        request.source_head = Some(oid(&row.path, &["rev-parse", "HEAD"]).unwrap());
        request.through_commit = Some(selected.clone());
        let summary = review(&row, None, Some(&selected)).unwrap();
        assert_eq!(summary["reviewed_commit"], selected);
        let diff = summary["diff"].as_str().unwrap();
        assert!(diff.contains("feature.txt"));
        assert!(!diff.contains("follow-up.txt"));
        let receipt = operations.join("record.json");
        let first = start(&row, &request, &receipt, &operations).unwrap();
        assert_eq!(first.state, "integrated");
        assert_eq!(first.through_commit.as_deref(), Some(selected.as_str()));
        assert!(!Path::new(target).join("follow-up.txt").exists());
        assert_eq!(
            fs::read_to_string(Path::new(target).join("feature.txt")).unwrap(),
            "source\n"
        );
        request.target_head = first.prepared;
        request.through_commit = None;
        let next = start(&row, &request, &receipt, &operations).unwrap();
        assert_eq!(next.state, "integrated");
        assert!(next.through_commit.is_none());
        assert!(Path::new(target).join("follow-up.txt").exists());
    }

    #[test]
    fn conflict_resolution_cannot_publish_an_unverified_submodule_pointer() {
        let (_fixture, row, request, operations) = fixture(true);
        let (target, _) = identity(&row).unwrap();
        let original = request.target_head.as_deref().unwrap();
        let receipt = operations.join("record.json");
        let mut record = start(&row, &request, &receipt, &operations).unwrap();
        assert_eq!(record.state, "conflict");
        fs::write(record.checkout.join("feature.txt"), "resolved\n").unwrap();
        fs::write(
            record.checkout.join(".gitmodules"),
            "[submodule \"dependency\"]\n\tpath = dependency\n\turl = https://github.com/fixture/dependency.git\n",
        )
        .unwrap();
        git(&record.checkout, &["add", "feature.txt", ".gitmodules"]);
        let unverified = format!("160000,{original},dependency");
        git(
            &record.checkout,
            &["update-index", "--add", "--cacheinfo", &unverified],
        );
        fs::create_dir(record.checkout.join("dependency")).unwrap();
        prepare_commit(&mut record, &receipt).unwrap();
        assert_eq!(
            synchronize("fixture", &mut record, &receipt).unwrap_err(),
            "PROJECT_GIT_SUBMODULE_NOT_VERIFIED"
        );
        assert_eq!(oid(target, &["rev-parse", "HEAD"]).unwrap(), original);
        assert!(record.prepared.is_none());
        assert_eq!(load(&receipt).unwrap().unwrap().state, "needs_commit");

        git(
            &record.checkout,
            &["update-index", "--force-remove", "dependency"],
        );
        git(&record.checkout, &["rm", ".gitmodules"]);
        git(&record.checkout, &["commit", "--amend", "--no-edit"]);
        prepare_commit(&mut record, &receipt).unwrap();
        synchronize("fixture", &mut record, &receipt).unwrap();
        assert_eq!(record.state, "integrated");
        assert_eq!(
            fs::read_to_string(Path::new(target).join("feature.txt")).unwrap(),
            "resolved\n"
        );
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
        synchronize("fixture", &mut record, &receipt).unwrap();
        assert_eq!(record.state, "pending_sync");
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "new user edit\n");
        fs::write(&target_file, "target\n").unwrap();
        synchronize("fixture", &mut record, &receipt).unwrap();
        assert_eq!(record.state, "integrated");
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "resolved\n");
        assert_eq!(
            oid(target, &["rev-parse", "HEAD^2"]).unwrap(),
            request.source_head.unwrap()
        );
    }
}
