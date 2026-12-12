//! Read-only inventory of Git workspaces that belong to a registered project.
use crate::session_service::workspace_browser;
use crate::workspace_registry::{normalize_path, paths_equal, resolve_path, Registry};
use serde::Serialize;
use std::path::Path;

#[path = "git_workspace_merge.rs"]
pub(super) mod integration;
#[path = "git_workspace_lifecycle.rs"]
pub(super) mod lifecycle;
#[path = "git_workspace_submodules.rs"]
pub(super) mod submodules;

#[derive(Debug, Serialize)]
pub(crate) struct GitWorkspaces {
    workspaces: Vec<GitWorkspace>,
    incomplete: bool,
    recovery: Vec<lifecycle::Workspace>,
}

#[derive(Debug, Serialize)]
struct GitWorkspace {
    path: String,
    branch: Option<String>,
    main: bool,
    external: bool,
    locked: bool,
    target_path: Option<String>,
    target_branch: Option<String>,
    managed_id: Option<String>,
    independent_clone: bool,
    #[serde(skip)]
    head: Option<String>,
    #[serde(skip)]
    prunable: bool,
}

#[derive(Serialize)]
pub(crate) struct GitWorkspaceStatus {
    has_local_changes: bool,
    has_submodules: Option<bool>,
    ahead: Option<u64>,
    behind: Option<u64>,
}

fn read_git(path: &str, args: &[&str], max: usize) -> Result<Option<String>, &'static str> {
    workspace_browser::git_read(Path::new(path), args, max)
}

fn git_path(path: &str, arg: &str) -> Result<Option<String>, &'static str> {
    read_git(path, &["rev-parse", "--path-format=absolute", arg], 8192)?
        .map(|output| {
            normalize_path(output.trim_end_matches(['\r', '\n']))
                .map_err(|_| "SESSION_WORKSPACE_UNAVAILABLE")
        })
        .transpose()
}

fn parse_worktrees(output: &str) -> Vec<GitWorkspace> {
    // Line porcelain works with Git for Windows 2.32. The registry uses
    // Windows paths, which cannot contain newline or carriage return.
    let mut workspaces = Vec::new();
    let mut current: Option<GitWorkspace> = None;
    for line in output.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(row) = current.take() {
                workspaces.push(row);
            }
        } else if let Some(path) = line.strip_prefix("worktree ") {
            let Ok(path) = normalize_path(path) else {
                continue;
            };
            current = Some(GitWorkspace {
                path,
                branch: None,
                main: workspaces.is_empty(),
                external: true,
                locked: false,
                target_path: None,
                target_branch: None,
                managed_id: None,
                independent_clone: false,
                head: None,
                prunable: false,
            });
        } else if let Some(row) = current.as_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                row.branch = Some(branch.to_owned());
            } else if let Some(head) = line.strip_prefix("HEAD ").filter(|head| {
                matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) {
                row.head = Some(head.to_owned());
            } else if line == "locked" || line.starts_with("locked ") {
                row.locked = true;
            } else if line == "bare" || line == "prunable" || line.starts_with("prunable ") {
                row.prunable = true;
            }
        }
    }
    workspaces
}

fn read_project(registry: &Registry, project_id: &str) -> Result<GitWorkspaces, String> {
    if registry.project(project_id).is_none() {
        return Err("PROJECT_NOT_FOUND".into());
    }
    let bindings = registry.workspaces_of(project_id);
    let managed = lifecycle::records(project_id);
    let mut result = GitWorkspaces {
        workspaces: Vec::new(),
        incomplete: false,
        recovery: managed
            .iter()
            .filter(|row| row.state != "active")
            .cloned()
            .collect(),
    };
    let mut visited = Vec::<String>::new();
    for binding in &bindings {
        let path = &binding.path;
        if !Path::new(path).is_dir() || visited.iter().any(|known| paths_equal(known, path)) {
            continue;
        }
        let top = match git_path(path, "--show-toplevel") {
            Ok(Some(top)) => top,
            Ok(None) => continue,
            Err(_) => {
                result.incomplete = true;
                continue;
            }
        };
        // A registered project folder inside a parent repository does not
        // acquire ownership of that repository or its linked worktrees.
        if !paths_equal(path, &top) {
            continue;
        }
        let mut rows = match read_git(path, &["worktree", "list", "--porcelain"], 512 * 1024) {
            Ok(Some(output)) => parse_worktrees(&output),
            _ => {
                result.incomplete = true;
                continue;
            }
        };
        // An absorbed submodule (and some separate-git-dir checkouts) can
        // report the administrative directory as the first porcelain record.
        if let Some(main) = rows.first_mut().filter(|row| row.main && !row.prunable) {
            if !paths_equal(&main.path, path)
                && git_path(path, "--git-common-dir")
                    .ok()
                    .flatten()
                    .is_some_and(|common| paths_equal(&common, &main.path))
            {
                if git_path(path, "--git-dir")
                    .ok()
                    .flatten()
                    .is_some_and(|git_dir| paths_equal(&git_dir, &main.path))
                {
                    main.path = path.clone();
                } else if let Some(resolved) = bindings.iter().find(|candidate| {
                    Path::new(&candidate.path).is_dir()
                        && git_path(&candidate.path, "--git-dir")
                            .ok()
                            .flatten()
                            .is_some_and(|git_dir| paths_equal(&git_dir, &main.path))
                }) {
                    main.path = resolved.path.clone();
                } else {
                    main.prunable = true;
                }
            }
        }
        visited.extend(rows.iter().map(|row| row.path.clone()));
        let mut rows: Vec<_> = rows
            .into_iter()
            .filter(|row| {
                !row.prunable
                    && Path::new(&row.path).is_dir()
                    && resolve_path(registry, &row.path)
                        .ok()
                        .flatten()
                        .is_none_or(|hit| {
                            // A broad registration may contain an external checkout.
                            hit.project.id == project_id
                                || !paths_equal(&hit.workspace.path, &row.path)
                        })
            })
            .collect();
        let target = rows.iter().find(|row| row.main).and_then(|row| {
            row.branch
                .as_ref()
                .map(|branch| (row.path.clone(), branch.clone()))
        });
        for mut row in rows.drain(..) {
            if let Some(managed) = managed
                .iter()
                .find(|managed| managed.state == "active" && paths_equal(&managed.path, &row.path))
            {
                row.managed_id = Some(managed.id.clone());
                row.independent_clone = managed.clone;
                if managed.clone {
                    row.main = false;
                    row.target_path = Some(managed.source.clone());
                    row.target_branch =
                        read_git(&managed.source, &["symbolic-ref", "--short", "HEAD"], 2048)
                            .ok()
                            .flatten()
                            .map(|branch| branch.trim_end().to_owned());
                }
            }
            row.external = !bindings
                .iter()
                .any(|binding| paths_equal(&binding.path, &row.path));
            if !row.main {
                if let Some((path, branch)) = target.as_ref().filter(|_| !row.independent_clone) {
                    row.target_path = Some(path.clone());
                    row.target_branch = Some(branch.clone());
                }
            }
            if !result
                .workspaces
                .iter()
                .any(|existing| paths_equal(&existing.path, &row.path))
            {
                result.workspaces.push(row);
            }
        }
    }
    Ok(result)
}

pub(crate) fn list(project_id: &str) -> Result<GitWorkspaces, String> {
    let registry = Registry::load().map_err(|error| error.to_string())?;
    read_project(&registry, project_id)
}

pub(crate) fn status(project_id: &str, path: &str) -> Result<GitWorkspaceStatus, String> {
    inspect(&list(project_id)?, path)
}

pub(super) fn archive_safe(project: Option<&str>, workspace: Option<&str>) -> Result<bool, String> {
    let Some(workspace) = workspace else {
        return Ok(true);
    };
    if !Path::new(workspace).is_dir() {
        return Ok(false);
    }
    if project.is_some_and(|project| {
        lifecycle::records(project).iter().any(|record| {
            record.clone && record.state == "active" && paths_equal(workspace, &record.path)
        })
    }) {
        return Ok(false);
    }
    let Some(top) = git_path(workspace, "--show-toplevel")? else {
        return Ok(true);
    };
    if workspace_browser::changes(&top)?.has_changes() {
        return Ok(false);
    }
    let branch = integration::text(&top, &["symbolic-ref", "--short", "HEAD"]).ok();
    let main = read_git(&top, &["worktree", "list", "--porcelain"], 512 * 1024)?
        .and_then(|text| parse_worktrees(&text).into_iter().next())
        .is_some_and(|row| paths_equal(&row.path, &top));
    if main && branch.is_some() {
        let upstream = integration::run(&top, &["rev-parse", "--verify", "@{upstream}"], 2048)?;
        if !upstream.status.success() {
            // A repository without remotes can be fully local.
            return Ok(integration::text(&top, &["remote"])?.trim().is_empty());
        }
        let counts = integration::text(&top, &["rev-list", "--count", "@{upstream}..HEAD"])?;
        return Ok(counts.trim() == "0");
    }
    let Some(project) = project else {
        return Ok(false);
    };
    let head = integration::oid(&top, &["rev-parse", "HEAD"])?;
    integration::fully_integrated(project, &top, &head)
}

fn inspect(inventory: &GitWorkspaces, path: &str) -> Result<GitWorkspaceStatus, String> {
    let requested = normalize_path(path)?;
    let row = inventory
        .workspaces
        .iter()
        .find(|row| paths_equal(&row.path, &requested))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    if !git_path(&row.path, "--show-toplevel")?.is_some_and(|top| paths_equal(&top, &row.path)) {
        return Err("PROJECT_GIT_WORKSPACE_NOT_FOUND".into());
    }
    let changes = workspace_browser::changes(&row.path)?;
    let submodules = read_git(&row.path, &["ls-files", "--stage", "-z"], 2 * 1024 * 1024)
        .ok()
        .flatten()
        .map(|output| output.split('\0').any(|entry| entry.starts_with("160000 ")));
    let comparison = row.target_path.as_ref().and_then(|target| {
        let target = inventory
            .workspaces
            .iter()
            .find(|main| paths_equal(&main.path, target))?;
        let range = format!("{}...{}", target.head.as_deref()?, row.head.as_deref()?);
        let counts = read_git(
            &row.path,
            &["rev-list", "--left-right", "--count", &range],
            4096,
        )
        .ok()??;
        let mut columns = counts.split_whitespace();
        Some((columns.next()?.parse().ok()?, columns.next()?.parse().ok()?))
    });
    Ok(GitWorkspaceStatus {
        has_local_changes: changes.has_changes(),
        has_submodules: submodules,
        ahead: comparison.map(|(_, ahead)| ahead),
        behind: comparison.map(|(behind, _)| behind),
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::workspace_registry::{RegistryProject, RegistryWorkspace};
    use std::{fs, path::PathBuf};

    pub(super) struct Fixture(pub PathBuf);

    impl Fixture {
        pub(super) fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("himind-git-{:016x}", rand::random::<u64>()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(super) fn git(path: &Path, args: &[&str]) {
        let git = crate::runtime::process::resolve_executable("git").unwrap();
        let output = crate::runtime::process::hidden_command(git)
            .current_dir(path)
            .args([
                "-c",
                "user.name=HiMind Test",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn register(registry: &mut Registry, id: &str, paths: &[&Path]) {
        registry.projects.push(RegistryProject {
            id: id.into(),
            name: id.into(),
            ..Default::default()
        });
        registry
            .workspaces
            .extend(
                paths
                    .iter()
                    .enumerate()
                    .map(|(index, path)| RegistryWorkspace {
                        id: format!("{id}-{index}"),
                        project_id: id.into(),
                        path: normalize_path(path.to_str().unwrap()).unwrap(),
                        ..Default::default()
                    }),
            );
    }

    #[test]
    fn discovers_worktrees_deduplicates_bindings_and_limits_scope() {
        let fixture = Fixture::new();
        let main = fixture.0.join("main");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-b", "trunk"]);
        fs::write(main.join("one.txt"), "one").unwrap();
        git(&main, &["add", "one.txt"]);
        git(&main, &["commit", "-m", "base"]);
        let external = fixture.0.join("探索 任务");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-b",
                "task/external",
                external.to_str().unwrap(),
            ],
        );
        let registered = fixture.0.join("registered");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-b",
                "task/registered",
                registered.to_str().unwrap(),
            ],
        );
        let nested = main.join("docs");
        let notes = fixture.0.join("notes");
        fs::create_dir(&nested).unwrap();
        fs::create_dir(&notes).unwrap();
        let mut registry = Registry::default();
        register(&mut registry, "repo", &[&registered, &main]);
        register(&mut registry, "plain", &[&nested, &notes]);
        let inventory = read_project(&registry, "repo").unwrap();
        assert!(!inventory.incomplete);
        assert_eq!(inventory.workspaces.len(), 3);
        assert_eq!(
            inventory.workspaces.iter().filter(|row| row.main).count(),
            1
        );
        assert!(
            inventory
                .workspaces
                .iter()
                .find(|row| row.branch.as_deref() == Some("task/external"))
                .unwrap()
                .external
        );
        assert!(
            !inventory
                .workspaces
                .iter()
                .find(|row| row.branch.as_deref() == Some("task/registered"))
                .unwrap()
                .external
        );
        assert!(read_project(&registry, "plain")
            .unwrap()
            .workspaces
            .is_empty());
        assert!(!notes.join(".git").exists());
        assert!(inspect(&inventory, notes.to_str().unwrap()).is_err());
        fs::write(external.join("one.txt"), "two").unwrap();
        let dirty = inspect(&inventory, external.to_str().unwrap()).unwrap();
        assert!(dirty.has_local_changes);
        git(&external, &["add", "one.txt"]);
        git(&external, &["commit", "-m", "isolated"]);
        let fresh = read_project(&registry, "repo").unwrap();
        let observed = inspect(&fresh, external.to_str().unwrap()).unwrap();
        assert_eq!(
            (observed.ahead, observed.behind, observed.has_submodules),
            (Some(1), Some(0), Some(false))
        );
        assert!(!observed.has_local_changes);
    }

    #[test]
    fn detects_gitlinks_without_initializing_submodules() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        git(repo, &["init", "-b", "main"]);
        fs::write(repo.join("one.txt"), "one").unwrap();
        git(repo, &["add", "one.txt"]);
        git(repo, &["commit", "-m", "base"]);
        let head = read_git(repo.to_str().unwrap(), &["rev-parse", "HEAD"], 4096)
            .unwrap()
            .unwrap();
        let gitlink = format!("160000,{},deps/child", head.trim());
        git(repo, &["update-index", "--add", "--cacheinfo", &gitlink]);
        let mut registry = Registry::default();
        register(&mut registry, "repo", &[repo]);
        let inventory = read_project(&registry, "repo").unwrap();
        assert_eq!(
            inspect(&inventory, repo.to_str().unwrap())
                .unwrap()
                .has_submodules,
            Some(true)
        );
        assert!(!repo.join("deps/child").exists());
    }
}
