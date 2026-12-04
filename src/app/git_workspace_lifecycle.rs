//! Lifecycle of workspaces created by the desktop workspace inventory.
use super::{git_path, integration, read_project};
use crate::store::{atomic_file, local_runs::LocalRunLedger};
use crate::workspace_registry::{bind_path, normalize_path, paths_equal, BindInput, Registry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    workspace_root: Option<String>,
    name: Option<String>,
    workspace_id: Option<String>,
    #[serde(default)]
    draft_sessions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Workspace {
    pub(super) id: String,
    project: String,
    pub(super) path: String,
    pub(super) source: String,
    branch: String,
    base: String,
    pub(super) clone: bool,
    pub(super) state: String,
    archived_head: Option<String>,
}

fn directory() -> PathBuf {
    crate::store::paths::agent_home()
        .join("data")
        .join("git-workspaces")
}

fn metadata(root: &Path, id: &str) -> PathBuf {
    root.join("records").join(format!("{id}.json"))
}

fn checkout(root: &Path, id: &str, archived: bool) -> Result<String, String> {
    let path = root
        .join(if archived { "recovery" } else { "checkouts" })
        .join(id);
    normalize_path(path.to_str().ok_or("PROJECT_GIT_WORKSPACE_PATH_INVALID")?)
}

fn id_valid(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn read(path: &Path) -> Result<Workspace, String> {
    serde_json::from_slice(&std::fs::read(path).map_err(|_| "PROJECT_GIT_WORKSPACE_NOT_FOUND")?)
        .map_err(|_| "PROJECT_GIT_WORKSPACE_RECORD_INVALID".into())
}

fn write(path: &Path, workspace: &Workspace) -> Result<(), String> {
    atomic_file::atomic_write(
        path,
        &serde_json::to_vec(workspace).map_err(|err| err.to_string())?,
    )
    .map_err(|err| err.to_string())
}

pub(super) fn records(project: &str) -> Vec<Workspace> {
    let Ok(entries) = std::fs::read_dir(directory().join("records")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| read(&entry.path()).ok())
        .filter(|workspace| workspace.project == project)
        .collect()
}

fn register(workspace: &Workspace, unbind: bool) -> Result<(), String> {
    Registry::update(|registry| {
        if unbind && registry.path_owner(&workspace.path).is_empty() {
            return Ok(());
        }
        if unbind && registry.path_owner(&workspace.path) != workspace.project {
            return Err("PROJECT_GIT_REGISTRY_CHANGED".into());
        }
        bind_path(
            registry,
            BindInput {
                project_ref: workspace.project.clone(),
                path: workspace.path.clone(),
                unbind,
                ..Default::default()
            },
        )?;
        Ok(())
    })
    .map(|_| ())
    .map_err(|err| err.to_string())
}

fn ensure_checkout(workspace: &Workspace, path: &str) -> Result<String, String> {
    if !git_path(path, "--show-toplevel")?.is_some_and(|top| paths_equal(&top, path)) {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    if !workspace.clone {
        integration::ensure_repository(path, &workspace.source)?;
    }
    integration::ensure_target(path, &workspace.branch)
}

fn has_gitlinks(path: &str) -> Result<bool, String> {
    let index = integration::run(path, &["ls-files", "--stage", "-z"], 8 * 1024 * 1024)?;
    if !index.status.success() || index.truncated {
        return Err("PROJECT_GIT_INDEX_UNAVAILABLE".into());
    }
    Ok(index
        .bytes
        .split(|byte| *byte == 0)
        .any(|row| row.starts_with(b"160000 ")))
}

fn create(request: &Request, root: &Path, registry: &Registry) -> Result<Workspace, String> {
    let source = request
        .workspace_root
        .as_deref()
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let inventory = read_project(registry, &request.project_id)?;
    let source = inventory
        .workspaces
        .iter()
        .find(|row| row.main && !row.external && paths_equal(source, &row.path))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 60
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or("PROJECT_GIT_WORKSPACE_NAME_INVALID")?;
    let id = format!("{:016x}", rand::random::<u64>());
    let record = metadata(root, &id);
    let _lock = atomic_file::lock(&record).map_err(|err| err.to_string())?;
    let base = integration::oid(&source.path, &["rev-parse", "HEAD"])?;
    integration::require_local_processing(&source.path)?;
    let path = checkout(root, &id, false)?;
    if Path::new(&path).exists() {
        return Err("PROJECT_GIT_WORKSPACE_PATH_EXISTS".into());
    }
    std::fs::create_dir_all(root.join("checkouts")).map_err(|err| err.to_string())?;
    let mut workspace = Workspace {
        branch: format!("codex/{name}-{}", &id[..6]),
        id,
        project: request.project_id.clone(),
        source: source.path.clone(),
        path,
        base,
        clone: has_gitlinks(&source.path)?,
        state: "creating".into(),
        archived_head: None,
    };
    write(&record, &workspace)?;
    if workspace.clone {
        integration::text(
            &source.path,
            &[
                "-c",
                "protocol.file.allow=always",
                "clone",
                "--no-hardlinks",
                "--no-recurse-submodules",
                "--no-checkout",
                "--",
                &source.path,
                &workspace.path,
            ],
        )?;
        integration::text(
            &workspace.path,
            &["switch", "-c", &workspace.branch, &workspace.base],
        )?;
    } else {
        integration::text(
            &source.path,
            &[
                "worktree",
                "add",
                "-b",
                &workspace.branch,
                &workspace.path,
                &workspace.base,
            ],
        )?;
    }
    confirm_created(&mut workspace, &record)?;
    Ok(workspace)
}

fn confirm_created(workspace: &mut Workspace, record: &Path) -> Result<(), String> {
    if ensure_checkout(workspace, &workspace.path)? != workspace.base {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    register(workspace, false)?;
    workspace.state = "active".into();
    write(record, workspace)
}

fn ensure_idle(workspace: &Workspace, drafts: &[String]) -> Result<(), String> {
    #[cfg(windows)]
    if super::super::workspace_terminal::workspace_in_use(&workspace.path) {
        return Err("PROJECT_GIT_WORKSPACE_OCCUPIED".into());
    }
    let ledger = LocalRunLedger::open_default().map_err(|err| err.to_string())?;
    let workspace_path = Some(workspace.path.as_str());
    let open = ledger
        .session_catalog(1, 0, None, workspace_path, None, Some(false), false)
        .map_err(|err| err.to_string())?;
    if open["total"] != 0 {
        return Err("PROJECT_GIT_WORKSPACE_OPEN_SESSIONS".into());
    }
    let mut offset = 0;
    loop {
        let page = ledger
            .session_catalog(100, offset, None, workspace_path, None, Some(true), false)
            .map_err(|err| err.to_string())?;
        for session in page["sessions"].as_array().into_iter().flatten() {
            let id = session["session_id"]
                .as_str()
                .ok_or("PROJECT_GIT_WORKSPACE_SESSION_INVALID")?;
            if drafts.iter().any(|draft| draft == id)
                || !ledger
                    .session_workspace_idle(id)
                    .map_err(|err| err.to_string())?
            {
                return Err("PROJECT_GIT_WORKSPACE_OCCUPIED".into());
            }
        }
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        offset = next
            .parse()
            .map_err(|_| "PROJECT_GIT_WORKSPACE_SESSION_INVALID")?;
    }
    Ok(())
}

fn reclaim(
    workspace: &mut Workspace,
    record: &Path,
    archive: &str,
    drafts: &[String],
) -> Result<(), String> {
    if matches!(workspace.state.as_str(), "active" | "reclaiming")
        && Path::new(&workspace.path).is_dir()
    {
        if workspace.clone || has_gitlinks(&workspace.path)? {
            return Err("PROJECT_GIT_SUBMODULE_FLOW_REQUIRED".into());
        }
        let _lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
            Path::new(&workspace.path),
            "git-workspace-reclaim",
            120,
        )
        .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
        ensure_idle(workspace, drafts)?;
        let head = ensure_checkout(workspace, &workspace.path)?;
        integration::require_local_processing(&workspace.path)?;
        if crate::session_service::workspace_browser::changes(&workspace.path)?.has_changes() {
            return Err("PROJECT_GIT_SOURCE_DIRTY".into());
        }
        if head != workspace.base
            && !integration::fully_integrated(&workspace.project, &workspace.path, &head)?
        {
            return Err("PROJECT_GIT_WORKSPACE_UNINTEGRATED".into());
        }
        workspace.archived_head = Some(head);
        workspace.state = "reclaiming".into();
        write(record, workspace)?;
        move_checkout(workspace, &workspace.path, archive)?;
    }
    if workspace.state != "reclaiming"
        || Path::new(&workspace.path).exists()
        || ensure_checkout(workspace, archive)?
            != workspace.archived_head.as_deref().unwrap_or_default()
    {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    register(workspace, true)?;
    workspace.state = "archived".into();
    write(record, workspace)
}

fn move_checkout(workspace: &Workspace, from: &str, to: &str) -> Result<(), String> {
    if Path::new(to).exists() {
        return Err("PROJECT_GIT_WORKSPACE_PATH_EXISTS".into());
    }
    let parent = Path::new(to)
        .parent()
        .ok_or("PROJECT_GIT_WORKSPACE_PATH_INVALID")?;
    std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    integration::text(&workspace.source, &["worktree", "move", "--", from, to])?;
    Ok(())
}

fn restore(workspace: &mut Workspace, record: &Path, archive: &str) -> Result<(), String> {
    if matches!(workspace.state.as_str(), "archived" | "restoring") && Path::new(archive).is_dir() {
        if ensure_checkout(workspace, archive)?
            != workspace.archived_head.as_deref().unwrap_or_default()
        {
            return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
        }
        workspace.state = "restoring".into();
        write(record, workspace)?;
        move_checkout(workspace, archive, &workspace.path)?;
    }
    if workspace.state != "restoring"
        || Path::new(archive).exists()
        || ensure_checkout(workspace, &workspace.path)?
            != workspace.archived_head.as_deref().unwrap_or_default()
    {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    register(workspace, false)?;
    workspace.state = "active".into();
    write(record, workspace)
}

pub(crate) fn invoke(operation: &str, input: Value) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(input).map_err(|_| "PROJECT_GIT_REQUEST_INVALID")?;
    let registry = Registry::load().map_err(|err| err.to_string())?;
    if registry.project(&request.project_id).is_none() {
        return Err("PROJECT_NOT_FOUND".into());
    }
    let root = directory();
    if operation == "workspace.git.create" {
        return Ok(json!(create(&request, &root, &registry)?));
    }
    let id = request
        .workspace_id
        .as_deref()
        .filter(|id| id_valid(id))
        .ok_or("PROJECT_GIT_WORKSPACE_NOT_FOUND")?;
    let record = metadata(&root, id);
    let _lock = atomic_file::lock(&record).map_err(|err| err.to_string())?;
    let mut workspace = read(&record)?;
    if workspace.id != id
        || workspace.project != request.project_id
        || !paths_equal(&workspace.path, &checkout(&root, id, false)?)
    {
        return Err("PROJECT_GIT_WORKSPACE_CHANGED".into());
    }
    let archive = checkout(&root, id, true)?;
    match operation {
        "workspace.git.reclaim" => {
            reclaim(&mut workspace, &record, &archive, &request.draft_sessions)?
        }
        "workspace.git.restore" => restore(&mut workspace, &record, &archive)?,
        "workspace.git.finish-create" if workspace.state == "creating" => {
            confirm_created(&mut workspace, &record)?
        }
        _ => return Err("PROJECT_GIT_WORKSPACE_OPERATION_INVALID".into()),
    }
    Ok(json!(workspace))
}

#[cfg(all(test, windows))]
pub(super) mod tests {
    use super::super::tests::{git, Fixture};
    use super::*;
    use crate::workspace_registry::{RegistryProject, RegistryWorkspace};
    use std::{env, fs};

    pub(in super::super) struct TestHome(Option<std::ffi::OsString>, Option<std::ffi::OsString>);

    impl TestHome {
        pub(in super::super) fn new(root: &Path) -> Self {
            let saved = Self(
                env::var_os("HIMIND_AGENT_HOME"),
                env::var_os("HIMIND_WORKSPACE_REGISTRY_FILE"),
            );
            env::set_var("HIMIND_AGENT_HOME", root);
            env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", root.join("registry.json"));
            saved
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            for (name, value) in [
                ("HIMIND_AGENT_HOME", &self.0),
                ("HIMIND_WORKSPACE_REGISTRY_FILE", &self.1),
            ] {
                match value {
                    Some(value) => env::set_var(name, value),
                    None => env::remove_var(name),
                }
            }
        }
    }

    pub(in super::super) fn repository(fixture: &Fixture, name: &str) -> PathBuf {
        let path = fixture.0.join(name);
        fs::create_dir(&path).unwrap();
        git(&path, &["init", "-b", "trunk"]);
        fs::write(path.join(".gitignore"), "scratch.txt\n").unwrap();
        fs::write(path.join("feature.txt"), "base").unwrap();
        git(&path, &["add", "."]);
        git(&path, &["commit", "-m", "fixture"]);
        path
    }

    fn register_fixture(path: &Path) -> String {
        let path = normalize_path(path.to_str().unwrap()).unwrap();
        Registry::update(|registry| {
            registry.projects.push(RegistryProject {
                id: "fixture".into(),
                name: "Fixture".into(),
                ..Default::default()
            });
            registry.workspaces.push(RegistryWorkspace {
                id: "fixture-root".into(),
                project_id: "fixture".into(),
                path: path.clone(),
                ..Default::default()
            });
            Ok(())
        })
        .unwrap();
        path
    }

    #[test]
    fn managed_reclaim_and_restore_preserve_ignored_files_and_workspace_identity() {
        let _serial = crate::store::paths::test_env_lock();
        let fixture = Fixture::new();
        let _home = TestHome::new(&fixture.0.join("agent"));
        let path = register_fixture(&repository(&fixture, "main"));
        let created = invoke(
            "workspace.git.create",
            json!({"project_id":"fixture","workspace_root":path,"name":"task"}),
        )
        .unwrap();
        let workspace = created["path"].as_str().unwrap();
        let id = created["id"].as_str().unwrap();
        let request = json!({"project_id":"fixture","workspace_id":id});
        fs::write(Path::new(workspace).join("scratch.txt"), "local note").unwrap();
        fs::write(Path::new(workspace).join("feature.txt"), "dirty").unwrap();
        assert_eq!(
            invoke("workspace.git.reclaim", request.clone()).unwrap_err(),
            "PROJECT_GIT_SOURCE_DIRTY"
        );
        fs::write(Path::new(workspace).join("feature.txt"), "base").unwrap();
        let archived = invoke("workspace.git.reclaim", request.clone()).unwrap();
        assert_eq!(archived["state"], "archived");
        assert!(!Path::new(workspace).exists());
        assert_eq!(records("fixture")[0].state, "archived");
        let restored = invoke("workspace.git.restore", request).unwrap();
        assert_eq!(restored["id"], id);
        assert_eq!(restored["path"], workspace);
        assert_eq!(
            fs::read_to_string(Path::new(workspace).join("scratch.txt")).unwrap(),
            "local note"
        );
    }

    #[test]
    fn reclaim_checks_all_execution_segments_and_shared_workspace_drafts() {
        let _serial = crate::store::paths::test_env_lock();
        let fixture = Fixture::new();
        let _home = TestHome::new(&fixture.0.join("agent"));
        let path = register_fixture(&repository(&fixture, "main"));
        let created = invoke(
            "workspace.git.create",
            json!({"project_id":"fixture","workspace_root":path,"name":"shared-task"}),
        )
        .unwrap();
        let workspace = created["path"].as_str().unwrap();
        let request = json!({"project_id":"fixture","workspace_id":created["id"]});
        let ledger = LocalRunLedger::open_default().unwrap();
        let codex = crate::runtime::PROVIDER_CODEX;
        let new_session = |native| {
            crate::session_service::runtime::control::SessionRuntimeReference::new_managed(
                codex,
                native,
                Some(workspace.into()),
                Some("fixture".into()),
            )
            .unwrap()
        };
        let root = new_session("shared-root");
        let child = new_session("shared-child");
        let other = new_session("shared-other");
        for reference in [&root, &child, &other] {
            ledger.register_session_binding(reference).unwrap();
        }
        let intent = crate::store::local_runs::session_segments::SwitchIntent {
            provider: codex.into(),
            from: codex.into(),
            access: "read_only".into(),
            create_request: "reclaim-test".into(),
            first_request: None,
            approval: None,
            handoff: String::new(),
        };
        ledger
            .activate_session_segment(&root.session_id, &child.session_id, &intent)
            .unwrap();
        assert_eq!(
            invoke("workspace.git.reclaim", request.clone()).unwrap_err(),
            "PROJECT_GIT_WORKSPACE_OPEN_SESSIONS"
        );
        for reference in [&root, &other] {
            ledger
                .update_session_organization(&reference.session_id, None, None, Some(true), None)
                .unwrap();
        }
        let mut with_draft = request.clone();
        with_draft["draft_sessions"] = json!([other.session_id]);
        assert_eq!(
            invoke("workspace.git.reclaim", with_draft).unwrap_err(),
            "PROJECT_GIT_WORKSPACE_OCCUPIED"
        );
        ledger
            .enqueue_managed_session_message(
                &child.session_id,
                "shared-queued",
                &"e".repeat(64),
                "pending",
                None,
                &json!({}),
            )
            .unwrap();
        assert_eq!(
            invoke("workspace.git.reclaim", request).unwrap_err(),
            "PROJECT_GIT_WORKSPACE_OCCUPIED"
        );
        assert!(Path::new(workspace).is_dir());
    }

    #[test]
    fn submodule_repository_creates_an_independent_clone_without_initializing_modules() {
        let _serial = crate::store::paths::test_env_lock();
        let fixture = Fixture::new();
        let _home = TestHome::new(&fixture.0.join("agent"));
        let child = repository(&fixture, "child");
        let parent = repository(&fixture, "parent");
        git(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                child.to_str().unwrap(),
                "dep",
            ],
        );
        git(&parent, &["commit", "-am", "dependency"]);
        let path = register_fixture(&parent);
        let created = invoke(
            "workspace.git.create",
            json!({"project_id":"fixture","workspace_root":path,"name":"dependency-task"}),
        )
        .unwrap();
        assert_eq!(created["clone"], true);
        let cloned = Path::new(created["path"].as_str().unwrap());
        assert!(cloned.join(".git").is_dir());
        assert!(!cloned.join("dep/.git").exists());
        let inventory = read_project(&Registry::load().unwrap(), "fixture").unwrap();
        assert!(inventory.workspaces.iter().any(|row| row.independent_clone
            && !row.main
            && row.target_path.as_deref() == Some(path.as_str())));
        assert_eq!(
            invoke(
                "workspace.git.reclaim",
                json!({"project_id":"fixture","workspace_id":created["id"]})
            )
            .unwrap_err(),
            "PROJECT_GIT_SUBMODULE_FLOW_REQUIRED"
        );
    }
}
