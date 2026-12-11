//! Submodule dependencies use the parent index and the children actually checked out.
use super::{git_path, integration, read_project};
use crate::store::atomic_file;
use crate::workspace_registry::{normalize_path, paths_equal, Registry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    workspace_root: String,
    path: Option<String>,
    expected_head: Option<String>,
}

#[derive(Serialize)]
struct Step {
    path: String,
    gitlink: String,
    head: Option<String>,
    state: String,
    #[serde(skip)]
    parent: String,
    #[serde(skip)]
    relative: String,
    #[serde(skip)]
    child: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Observation {
    head: String,
    remote_tip: String,
    repository: String,
    state: String,
}

fn gitlinks(root: &str) -> Result<Vec<(String, String)>, String> {
    let output = integration::run(root, &["ls-files", "--stage", "-z"], 8 * 1024 * 1024)?;
    if !output.status.success() || output.truncated {
        return Err("PROJECT_GIT_INDEX_UNAVAILABLE".into());
    }
    let index = std::str::from_utf8(&output.bytes).map_err(|_| "PROJECT_GIT_INDEX_UNAVAILABLE")?;
    index
        .split('\0')
        .filter(|row| row.starts_with("160000 "))
        .map(|row| {
            let (metadata, name) = row
                .split_once('\t')
                .ok_or("PROJECT_GIT_INDEX_UNAVAILABLE")?;
            let (head, stage) = metadata["160000 ".len()..]
                .split_once(' ')
                .ok_or("PROJECT_GIT_INDEX_UNAVAILABLE")?;
            let path = Path::new(name);
            if stage != "0"
                || name.is_empty()
                || !path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err("PROJECT_GIT_SUBMODULE_INDEX_CONFLICT".into());
            }
            Ok((name.into(), head.into()))
        })
        .collect()
}

pub(super) fn has_gitlinks(root: &str) -> Result<bool, String> {
    Ok(!gitlinks(root)?.is_empty())
}

pub(super) fn initialized_links_need_sync(root: &str) -> Result<bool, String> {
    for (path, expected) in gitlinks(root)? {
        let child = normalize_path(&format!("{root}/{path}"))?;
        if Path::new(&child).join(".git").exists()
            && (!git_path(&child, "--show-toplevel")?.is_some_and(|top| paths_equal(&top, &child))
                || integration::oid(&child, &["rev-parse", "HEAD"])? != expected)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tree_links(root: &str, commit: &str) -> Result<BTreeMap<String, String>, String> {
    let result = integration::run(root, &["ls-tree", "-r", "-z", commit], 8 * 1024 * 1024)?;
    if !result.status.success() || result.truncated {
        return Err("PROJECT_GIT_SUBMODULE_TREE_LIMIT".into());
    }
    let text =
        std::str::from_utf8(&result.bytes).map_err(|_| "PROJECT_GIT_SUBMODULE_INDEX_CONFLICT")?;
    text.split('\0')
        .filter_map(|entry| entry.strip_prefix("160000 commit "))
        .map(|entry| {
            let (sha, path) = entry
                .split_once('\t')
                .ok_or("PROJECT_GIT_SUBMODULE_INDEX_CONFLICT")?;
            Ok((path.into(), sha.into()))
        })
        .collect()
}

pub(super) fn validate_parent_commit(
    project: &str,
    source: &str,
    target: &str,
    included: &str,
) -> Result<(), String> {
    let base = integration::oid(source, &["merge-base", target, included])?;
    validate_pointer_changes(project, source, source, &base, included).map(|_| ())
}

pub(super) fn validate_pointer_changes(
    project: &str,
    source: &str,
    repository: &str,
    base: &str,
    commit: &str,
) -> Result<bool, String> {
    // Inspect the changed paths first. Normal integrations do not need a
    // complete tree walk, and conflict resolution can introduce new gitlinks.
    let diff = integration::run(
        repository,
        &[
            "diff-tree",
            "-r",
            "--raw",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            base,
            commit,
        ],
        8 * 1024 * 1024,
    )?;
    if !diff.status.success() || diff.truncated {
        return Err("PROJECT_GIT_SUBMODULE_TREE_LIMIT".into());
    }
    let mut changed_links = false;
    let mut remap = false;
    let mut entries = diff.bytes.split(|byte| *byte == 0);
    while let Some(header) = entries.next().filter(|header| !header.is_empty()) {
        let path = entries
            .next()
            .ok_or("PROJECT_GIT_SUBMODULE_INDEX_CONFLICT")?;
        let mut modes = header.split(|byte| *byte == b' ');
        changed_links |= modes.next() == Some(b":160000") || modes.next() == Some(b"160000");
        remap |= path == b".gitmodules";
    }
    if !changed_links && !remap {
        return Ok(false);
    }
    let after = tree_links(repository, commit)?;
    if after.is_empty() {
        return Ok(false);
    }
    let before = tree_links(repository, base)?;
    let observations = load(&observation_path(project, source))?;
    for (path, head) in after {
        if remap || before.get(&path) != Some(&head) {
            let configured = configured_repository(repository, &path, Some(commit))?;
            if !observations.get(&path).is_some_and(|record| {
                record.head == head && record.repository.eq_ignore_ascii_case(&configured)
            }) {
                return Err("PROJECT_GIT_SUBMODULE_NOT_VERIFIED".into());
            }
        }
    }
    Ok(true)
}

fn inspect(
    root: &str,
    parent: &str,
    prefix: &str,
    depth: usize,
    observed: &BTreeMap<String, Observation>,
    steps: &mut Vec<Step>,
) -> Result<(), String> {
    if depth > 16 || steps.len() > 256 {
        return Err("PROJECT_GIT_SUBMODULE_TREE_LIMIT".into());
    }
    for (relative, gitlink) in gitlinks(parent)? {
        let path = if prefix.is_empty() {
            relative.clone()
        } else {
            format!("{prefix}/{relative}")
        };
        let child = normalize_path(&format!("{parent}/{relative}"))?;
        let original = integration::text(parent, &["ls-tree", "HEAD", "--", &relative])?;
        let original = original
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("160000 commit "))
            .and_then(|line| line.split_once('\t').map(|(sha, _)| sha));
        let initialized = Path::new(&child).join(".git").exists();
        let mut step = Step {
            path: path.clone(),
            gitlink,
            head: None,
            state: "uninitialized".into(),
            parent: parent.into(),
            relative,
            child: child.clone(),
        };
        if initialized {
            let canonical = crate::runtime::process::canonical_workspace(&child)
                .ok()
                .and_then(|path| path.to_str().and_then(|path| normalize_path(path).ok()));
            if !canonical.is_some_and(|actual| paths_equal(&actual, &child))
                || !child.starts_with(&format!("{root}/"))
                || !git_path(&child, "--show-toplevel")?
                    .is_some_and(|actual| paths_equal(&actual, &child))
            {
                return Err("PROJECT_GIT_SUBMODULE_PATH_CHANGED".into());
            }
            let before = steps.len();
            inspect(root, &child, &path, depth + 1, observed, steps)?;
            let descendants_ready = steps[before..].iter().all(|submodule| {
                matches!(
                    submodule.state.as_str(),
                    "unchanged" | "uninitialized" | "staged"
                )
            });
            let head = integration::oid(&child, &["rev-parse", "HEAD"])?;
            step.state = if !descendants_ready {
                "waiting_for_child"
            } else if crate::session_service::workspace_browser::changes(&child)?.has_changes() {
                "dirty"
            } else if let Some(saved) = observed.get(&path).filter(|item| item.head == head) {
                if step.gitlink == saved.head {
                    "staged"
                } else {
                    "verified"
                }
            } else if original == Some(step.gitlink.as_str()) && head == step.gitlink {
                "unchanged"
            } else {
                "publication_required"
            }
            .into();
            step.head = Some(head);
        }
        steps.push(step);
        if steps.len() > 256 {
            return Err("PROJECT_GIT_SUBMODULE_TREE_LIMIT".into());
        }
    }
    Ok(())
}

fn observation_path(project: &str, root: &str) -> PathBuf {
    let key = format!("{:x}", Sha256::digest(format!("{project}\0{root}")));
    crate::store::paths::agent_home()
        .join("data")
        .join("git-submodules")
        .join(format!("{key}.json"))
}

fn load(path: &Path) -> Result<BTreeMap<String, Observation>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| "PROJECT_GIT_SUBMODULE_RECORD_INVALID".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(err) => Err(err.to_string()),
    }
}

fn save(path: &Path, observations: &BTreeMap<String, Observation>) -> Result<(), String> {
    atomic_file::atomic_write(
        path,
        &serde_json::to_vec(observations).map_err(|err| err.to_string())?,
    )
    .map_err(|err| err.to_string())
}

fn configured_repository(
    parent: &str,
    relative: &str,
    commit: Option<&str>,
) -> Result<String, String> {
    let blob;
    let (location, config) = if let Some(commit) = commit {
        blob = format!("{commit}:.gitmodules");
        ("--blob", blob.as_str())
    } else {
        ("--file", ".gitmodules")
    };
    let entries = integration::run(
        parent,
        &[
            "config",
            "--no-includes",
            location,
            config,
            "--null",
            "--get-regexp",
            r"^submodule\..*\.path$",
        ],
        64 * 1024,
    )?;
    if !entries.status.success() || entries.truncated {
        return Err("PROJECT_GIT_SUBMODULE_CONFIG_INVALID".into());
    }
    let entries =
        std::str::from_utf8(&entries.bytes).map_err(|_| "PROJECT_GIT_SUBMODULE_CONFIG_INVALID")?;
    let mut keys = entries
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .filter_map(|(key, path)| {
            (path == relative)
                .then(|| key.strip_suffix(".path"))
                .flatten()
        });
    let key = keys.next().ok_or("PROJECT_GIT_SUBMODULE_CONFIG_INVALID")?;
    if keys.next().is_some() {
        return Err("PROJECT_GIT_SUBMODULE_CONFIG_INVALID".into());
    }
    let url = integration::text(
        parent,
        &[
            "config",
            "--no-includes",
            location,
            config,
            "--get",
            &format!("{key}.url"),
        ],
    )?;
    super::integration::pull::github_repository(url.trim_end())
}

fn verify_published(step: &Step) -> Result<Observation, String> {
    let head = step
        .head
        .as_deref()
        .ok_or("PROJECT_GIT_SUBMODULE_UNINITIALIZED")?;
    let repository = configured_repository(&step.parent, &step.relative, None)?;
    let branch = integration::text(&step.child, &["symbolic-ref", "--short", "HEAD"])
        .map_err(|_| "PROJECT_GIT_SUBMODULE_BRANCH_REQUIRED")?;
    let branch = branch.trim_end();
    let remote = super::integration::pull::repository(&step.child, branch)?;
    if !remote.eq_ignore_ascii_case(&repository) {
        return Err("PROJECT_GIT_SUBMODULE_REPOSITORY_CHANGED".into());
    }
    let branch = integration::text(
        &step.child,
        &["config", "--get", &format!("branch.{branch}.merge")],
    )
    .unwrap_or_else(|_| format!("refs/heads/{branch}"));
    let reference = branch.trim_end();
    if !reference.starts_with("refs/heads/") {
        return Err("PROJECT_GIT_SUBMODULE_BRANCH_REQUIRED".into());
    }
    let remote_tip = super::integration::pull::published_tip(&repository, reference)?;
    if !integration::run(
        &step.child,
        &["merge-base", "--is-ancestor", head, &remote_tip],
        8192,
    )?
    .status
    .success()
    {
        return Err("PROJECT_GIT_SUBMODULE_NOT_PUBLISHED".into());
    }
    Ok(Observation {
        head: head.into(),
        remote_tip,
        repository,
        state: "verified".into(),
    })
}

fn stage(
    root: &str,
    path: &str,
    expected: &str,
    record: &Path,
    probe: impl FnOnce(&Step) -> Result<Observation, String>,
) -> Result<(), String> {
    let mut observations = load(record)?;
    let mut steps = Vec::new();
    inspect(root, root, "", 0, &observations, &mut steps)?;
    let step = steps
        .iter()
        .find(|step| step.path == path)
        .ok_or("PROJECT_GIT_SUBMODULE_NOT_FOUND")?;
    if step.head.as_deref() != Some(expected)
        || !matches!(
            step.state.as_str(),
            "verified" | "publication_required" | "staged"
        )
    {
        return Err("PROJECT_GIT_SUBMODULE_NOT_READY".into());
    }
    let _root = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(root),
        "git-submodule-parent",
        120,
    )
    .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    let _parent = if paths_equal(root, &step.parent) {
        None
    } else {
        Some(
            crate::workspace_lease::RuntimeLeaseGuard::acquire(
                Path::new(&step.parent),
                "git-submodule-parent",
                120,
            )
            .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?,
        )
    };
    let _child = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(&step.child),
        "git-submodule-child",
        120,
    )
    .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    let observation = probe(step)?;
    if observation.head != expected
        || integration::oid(&step.child, &["rev-parse", "HEAD"])? != expected
        || crate::session_service::workspace_browser::changes(&step.child)?.has_changes()
    {
        return Err("PROJECT_GIT_SUBMODULE_CHANGED".into());
    }
    observations.insert(path.into(), observation);
    save(record, &observations)?;
    integration::require_local_processing(&step.parent)?;
    integration::text(&step.parent, &["add", "--", &step.relative])?;
    if !gitlinks(&step.parent)?
        .iter()
        .any(|(relative, head)| relative == &step.relative && head == expected)
    {
        return Err("PROJECT_GIT_SUBMODULE_CHANGED".into());
    }
    Ok(())
}

pub(crate) fn invoke(operation: &str, input: Value) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(input).map_err(|_| "PROJECT_GIT_REQUEST_INVALID")?;
    let workspace = normalize_path(&request.workspace_root)?;
    let registry = Registry::load().map_err(|err| err.to_string())?;
    let inventory = read_project(&registry, &request.project_id)?;
    let row = inventory
        .workspaces
        .iter()
        .find(|row| paths_equal(&row.path, &workspace))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let record = observation_path(&request.project_id, &row.path);
    if operation == "workspace.git.submodules.stage" {
        let _lock = atomic_file::lock(&record).map_err(|err| err.to_string())?;
        stage(
            &row.path,
            request
                .path
                .as_deref()
                .ok_or("PROJECT_GIT_SUBMODULE_NOT_FOUND")?,
            request
                .expected_head
                .as_deref()
                .ok_or("PROJECT_GIT_SUBMODULE_CHANGED")?,
            &record,
            verify_published,
        )?;
    }
    let mut steps = Vec::new();
    inspect(&row.path, &row.path, "", 0, &load(&record)?, &mut steps)?;
    Ok(json!({"steps":steps}))
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::lifecycle::tests::{repository, TestHome};
    use super::super::tests::{git, Fixture};
    use super::*;
    use std::fs;

    fn add(parent: &Path, child: &Path, path: &str) {
        git(
            parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                child.to_str().unwrap(),
                path,
            ],
        );
        git(parent, &["commit", "-am", "add dependency"]);
    }

    fn simulated_remote(step: &Step) -> Result<Observation, String> {
        let head = step.head.clone().unwrap();
        Ok(Observation {
            remote_tip: head.clone(),
            head,
            repository: "fixture/dependency".into(),
            state: "verified".into(),
        })
    }

    #[test]
    fn partial_validation_reads_the_reviewed_commit_submodule_repository() {
        let _serial = crate::store::paths::test_env_lock();
        let fixture = Fixture::new();
        let _home = TestHome::new(&fixture.0.join("agent"));
        let parent = repository(&fixture, "parent");
        let path = normalize_path(parent.to_str().unwrap()).unwrap();
        let base = integration::oid(&path, &["rev-parse", "HEAD"]).unwrap();
        fs::write(
            parent.join(".gitmodules"),
            "[submodule \"dependency\"]\n\tpath = deps/modules\n\turl = https://github.com/fixture/approved.git\n",
        ).unwrap();
        git(&parent, &["add", ".gitmodules"]);
        let pointer = format!("160000,{base},deps/modules");
        git(&parent, &["update-index", "--add", "--cacheinfo", &pointer]);
        git(&parent, &["commit", "-m", "add dependency"]);
        let reviewed = integration::oid(&path, &["rev-parse", "HEAD"]).unwrap();
        git(
            &parent,
            &[
                "config",
                "--file",
                ".gitmodules",
                "submodule.dependency.url",
                "https://github.com/fixture/different.git",
            ],
        );
        git(&parent, &["add", ".gitmodules"]);
        git(&parent, &["commit", "-m", "remap dependency"]);
        let latest = integration::oid(&path, &["rev-parse", "HEAD"]).unwrap();
        let observation = observation_path("project", &path);
        save(
            &observation,
            &BTreeMap::from([(
                "deps/modules".into(),
                Observation {
                    head: base.clone(),
                    remote_tip: base.clone(),
                    repository: "fixture/approved".into(),
                    state: "verified".into(),
                },
            )]),
        )
        .unwrap();
        validate_parent_commit("project", &path, &base, &reviewed).unwrap();
        assert_eq!(
            validate_parent_commit("project", &path, &base, &latest).unwrap_err(),
            "PROJECT_GIT_SUBMODULE_NOT_VERIFIED",
        );
    }

    #[test]
    fn downstream_pointer_waits_for_descendant_and_resumes_after_a_failed_publication_check() {
        let _serial = crate::store::paths::test_env_lock();
        let fixture = Fixture::new();
        let _home = TestHome::new(&fixture.0.join("agent"));
        let leaf = repository(&fixture, "leaf");
        let child = repository(&fixture, "child");
        let parent = repository(&fixture, "parent");
        add(&child, &leaf, "leaf");
        add(&parent, &child, "child");
        git(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--recursive",
            ],
        );
        let leaf = parent.join("child/leaf");
        let child = parent.join("child");
        fs::write(leaf.join("feature.txt"), "leaf resolution").unwrap();
        git(&leaf, &["commit", "-am", "leaf before parent"]);
        let root = normalize_path(parent.to_str().unwrap()).unwrap();
        let record = fixture.0.join("submodule-observations.json");
        let mut steps = Vec::new();
        inspect(&root, &root, "", 0, &load(&record).unwrap(), &mut steps).unwrap();
        assert_eq!(
            steps
                .iter()
                .map(|step| (step.path.as_str(), step.state.as_str()))
                .collect::<Vec<_>>(),
            [
                ("child/leaf", "publication_required"),
                ("child", "waiting_for_child")
            ]
        );
        let leaf_head = steps[0].head.as_deref().unwrap();
        let child_head = steps[1].head.as_deref().unwrap();
        assert!(stage(&root, "child", child_head, &record, |_| panic!(
            "parent must wait"
        ))
        .is_err());
        assert!(stage(&root, "child/leaf", leaf_head, &record, |_| Err(
            "remote unavailable".into()
        ))
        .is_err());
        assert!(!record.exists());
        stage(&root, "child/leaf", leaf_head, &record, simulated_remote).unwrap();
        assert_eq!(load(&record).unwrap()["child/leaf"].head, leaf_head);
        git(&child, &["commit", "-m", "publish parent of leaf"]);
        let child_tip = integration::oid(child.to_str().unwrap(), &["rev-parse", "HEAD"]).unwrap();
        stage(&root, "child", &child_tip, &record, simulated_remote).unwrap();
        assert_eq!(gitlinks(&root).unwrap(), vec![("child".into(), child_tip)]);
    }
}
