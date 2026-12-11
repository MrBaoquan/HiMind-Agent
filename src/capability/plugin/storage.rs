use super::{plugin_execution_dir, PluginRegistryItem};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

pub(crate) mod grants;

pub(crate) const EXTENSION_DATA_DIRECTORY: &str = "extension-data";
pub(crate) const CACHE_DIRECTORY: &str = "cache";
pub(crate) const DATA_DIRECTORY: &str = "data";
pub(crate) const WORKSPACES_DIRECTORY: &str = "workspaces";
pub(crate) const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StorageLayout {
    #[serde(rename = "managed-v1")]
    ManagedV1,
}

pub(crate) fn valid_id(id: &str) -> bool {
    super::is_safe_resource_segment(id) && id.bytes().all(|byte| !byte.is_ascii_uppercase())
}

pub(crate) fn validate_package(root: &Path) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        validate_package_entry(&name.to_string_lossy())?;
    }
    Ok(())
}

pub(crate) fn validate_package_entry(path: &str) -> Result<(), Box<dyn Error>> {
    let top = path.split(['/', '\\']).next().unwrap_or_default();
    if matches!(
        top.to_ascii_lowercase().as_str(),
        CACHE_DIRECTORY | DATA_DIRECTORY | WORKSPACES_DIRECTORY | SETTINGS_FILE
    ) {
        return Err(format!(
            "插件包根目录不能包含运行数据条目 {top}，请使用 Agent 分配的拓展数据目录"
        )
        .into());
    }
    Ok(())
}

pub(super) fn storage_identity_for_request(
    plugin: &PluginRegistryItem,
    request: &serde_json::Value,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let workspace = request_workspace_root(request).map(Path::new);
    let directories =
        grants::private_directories(&crate::store::paths::agent_home(), &plugin.id, workspace)?;
    Ok(serde_json::to_vec(&(
        directories.root,
        directories.cache,
        directories.workspace,
    ))?)
}

pub(crate) fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(super) fn configure_process_at(
    command: &mut Command,
    plugin: &PluginRegistryItem,
    request: &serde_json::Value,
    probe_home: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    let package_root = plugin_execution_dir(plugin);
    if !valid_id(&plugin.id) {
        return Err("拓展 ID 不能用作数据目录名".into());
    }
    let agent_home = probe_home
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::store::paths::agent_home);
    let workspace = request_workspace_root(request).map(Path::new);
    let directories = grants::private_directories(&agent_home, &plugin.id, workspace)?;
    prepare_managed_process(command, &directories, &package_root)
}

pub(crate) fn configure_process(
    command: &mut Command,
    plugin: &PluginRegistryItem,
) -> Result<(), Box<dyn Error>> {
    configure_process_at(command, plugin, &serde_json::Value::Null, None)
}

fn request_workspace_root(request: &serde_json::Value) -> Option<&str> {
    request
        .get("workspace_root")
        .or_else(|| {
            request
                .get("params")
                .and_then(|params| params.get("workspace_root"))
        })
        .and_then(serde_json::Value::as_str)
}

#[cfg(test)]
mod request_tests {
    use super::request_workspace_root;
    use serde_json::json;

    #[test]
    fn workspace_root_accepts_direct_and_capability_param_shapes() {
        assert_eq!(
            request_workspace_root(&json!({"workspace_root": "C:/project"})),
            Some("C:/project")
        );
        assert_eq!(
            request_workspace_root(&json!({"params": {"workspace_root": "C:/project"}})),
            Some("C:/project")
        );
    }
}

fn prepare_managed_process(
    command: &mut Command,
    directories: &grants::PrivateDirectories,
    package_root: &Path,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(&directories.data)?;
    fs::create_dir_all(&directories.cache)?;
    fs::create_dir_all(&directories.workspaces)?;
    if let Some(workspace) = &directories.workspace {
        fs::create_dir_all(workspace)?;
    }
    command
        .current_dir(&directories.data)
        .env("HIMIND_PLUGIN_DATA_ROOT", &directories.root)
        .env("HIMIND_PLUGIN_PACKAGE_ROOT", package_root)
        .env(
            "HIMIND_PLUGIN_SETTINGS_FILE",
            directories.root.join(SETTINGS_FILE),
        )
        .env("HIMIND_PLUGIN_DATA_DIR", &directories.data)
        .env("HIMIND_PLUGIN_CACHE_DIR", &directories.cache)
        .env("HIMIND_PLUGIN_WORKSPACES_DIR", &directories.workspaces)
        .env("TMPDIR", &directories.cache)
        .env("TEMP", &directories.cache)
        .env("TMP", &directories.cache);
    if let Some(workspace) = &directories.workspace {
        command.env("HIMIND_PLUGIN_WORKSPACE_DATA_DIR", workspace);
    } else {
        command.env_remove("HIMIND_PLUGIN_WORKSPACE_DATA_DIR");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn managed_plugin_process_routes_relative_writes_and_cache_outside_the_package() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".himind")
            .join("test-tmp")
            .join(format!(
                "himind-managed-storage-{}-{}",
                std::process::id(),
                super::super::next_request_id()
            ));
        let home = root.join("moved agent data");
        let package = root.join("plugin versions").join("v1");
        fs::create_dir_all(&package).unwrap();
        let package = package.canonicalize().unwrap();
        let plugin = home
            .join(EXTENSION_DATA_DIRECTORY)
            .join("com.himind.storage-test");
        #[cfg(windows)]
        let mut command = Command::new(std::env::var_os("ComSpec").unwrap());
        #[cfg(not(windows))]
        let mut command = Command::new("sh");
        let workspace = root.join("linked workspace").join("data");
        fs::create_dir_all(&workspace).unwrap();
        let directories =
            grants::private_directories(&home, "com.himind.storage-test", Some(&workspace))
                .unwrap();
        let data = directories.data.clone();
        let cache = directories.cache.clone();
        prepare_managed_process(&mut command, &directories, &package).unwrap();
        assert_eq!(command.get_current_dir(), Some(data.as_path()));
        let environment: std::collections::HashMap<_, _> = command.get_envs().collect();
        for (key, path) in [
            ("HIMIND_PLUGIN_DATA_ROOT", plugin.clone()),
            ("HIMIND_PLUGIN_DATA_DIR", data.clone()),
            ("HIMIND_PLUGIN_CACHE_DIR", cache.clone()),
            (
                "HIMIND_PLUGIN_PACKAGE_ROOT",
                package.canonicalize().unwrap(),
            ),
            (
                "HIMIND_PLUGIN_WORKSPACES_DIR",
                directories.workspaces.clone(),
            ),
            (
                "HIMIND_PLUGIN_WORKSPACE_DATA_DIR",
                directories.workspace.clone().unwrap(),
            ),
            ("TEMP", cache.clone()),
        ] {
            assert_eq!(environment[OsStr::new(key)], Some(path.as_os_str()));
        }
        assert!(!package.join(DATA_DIRECTORY).exists());
        #[cfg(windows)]
        command.args(["/d", "/c", "echo keep during upgrade>state"]);
        #[cfg(not(windows))]
        command.args(["-c", "echo 'keep during upgrade' >state"]);
        assert!(command.status().unwrap().success());
        assert!(!package.join("state").exists());
        let upgraded = package.with_file_name("v2");
        fs::create_dir(&upgraded).unwrap();
        prepare_managed_process(&mut command, &directories, &upgraded).unwrap();
        assert_eq!(
            fs::read_to_string(data.join("state")).unwrap().trim_end(),
            "keep during upgrade"
        );
        assert!(prepare_managed_process(&mut command, &directories, &root).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
