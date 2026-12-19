use super::{valid_id, CACHE_DIRECTORY, EXTENSION_DATA_DIRECTORY, WORKSPACES_DIRECTORY};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};

type StorageResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Area {
    Private,
    Cache,
    Workspace,
    Output,
}

impl Area {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Private => "私有数据",
            Self::Cache => "缓存",
            Self::Workspace => "工作区数据",
            Self::Output => "项目输出",
        }
    }

    fn needs_workspace(self) -> bool {
        matches!(self, Self::Workspace | Self::Output)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    #[serde(default)]
    plugins: BTreeMap<String, PluginLocations>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PluginLocations {
    private: Option<PathBuf>,
    cache: Option<PathBuf>,
    #[serde(default)]
    workspaces: BTreeMap<String, PathBuf>,
    #[serde(default)]
    outputs: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct WorkspaceLocation {
    pub workspace_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocationOverrides {
    pub private: Option<String>,
    pub cache: Option<String>,
    pub workspaces: Vec<WorkspaceLocation>,
    pub outputs: Vec<WorkspaceLocation>,
}

pub(crate) struct Change {
    plugin_id: String,
    area: Area,
    workspace_id: Option<String>,
    path: Option<PathBuf>,
}

impl Change {
    pub(crate) fn new(
        plugin_id: &str,
        area: Area,
        workspace_root: Option<&Path>,
        path: Option<&Path>,
    ) -> StorageResult<Self> {
        if !valid_id(plugin_id) {
            return Err("拓展 ID 无效".into());
        }
        let workspace_id = if area.needs_workspace() {
            Some(workspace_key(
                workspace_root.ok_or("此目录用途需要当前工作区")?,
            )?)
        } else {
            if workspace_root.is_some() {
                return Err("私有数据和缓存位置适用于整个拓展".into());
            }
            None
        };
        Ok(Self {
            plugin_id: plugin_id.into(),
            area,
            workspace_id,
            path: path.map(canonical_directory).transpose()?,
        })
    }

    pub(crate) fn save(self) -> StorageResult<serde_json::Value> {
        self.save_at(&crate::store::paths::agent_home())
    }

    fn save_at(self, home: &Path) -> StorageResult<serde_json::Value> {
        let file = registry_path(home);
        let _lock = crate::store::atomic_file::lock(&file)?;
        let mut registry = read(home)?;
        let locations = registry.plugins.entry(self.plugin_id.clone()).or_default();
        match self.area {
            Area::Private => locations.private = self.path.clone(),
            Area::Cache => locations.cache = self.path.clone(),
            Area::Workspace => {
                set_workspace(&mut locations.workspaces, &self.workspace_id, &self.path)?
            }
            Area::Output => set_workspace(&mut locations.outputs, &self.workspace_id, &self.path)?,
        }
        crate::store::atomic_file::atomic_write(&file, &serde_json::to_vec_pretty(&registry)?)?;
        Ok(serde_json::json!({
            "plugin_id": self.plugin_id,
            "area": self.area,
            "workspace_id": self.workspace_id,
            "path": self.path.as_deref().map(crate::skill::target::display_path)
        }))
    }
}

fn set_workspace(
    entries: &mut BTreeMap<String, PathBuf>,
    workspace: &Option<String>,
    path: &Option<PathBuf>,
) -> StorageResult<()> {
    let key = workspace.as_deref().ok_or("缺少工作区身份")?;
    if let Some(path) = path {
        entries.insert(key.into(), path.clone());
    } else {
        entries.remove(key);
    }
    Ok(())
}

pub(crate) struct PrivateDirectories {
    pub root: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub workspaces: PathBuf,
    pub workspace: Option<PathBuf>,
}

pub(crate) fn private_directories(
    home: &Path,
    plugin_id: &str,
    workspace_root: Option<&Path>,
) -> StorageResult<PrivateDirectories> {
    if !valid_id(plugin_id) {
        return Err("拓展 ID 无效".into());
    }
    let defaults = home.join(EXTENSION_DATA_DIRECTORY).join(plugin_id);
    let registry = read(home)?;
    let locations = registry.plugins.get(plugin_id);
    let root = locations
        .and_then(|item| item.private.clone())
        .unwrap_or(defaults);
    let data = root.join("data");
    let cache = locations
        .and_then(|item| item.cache.clone())
        .unwrap_or_else(|| root.join(CACHE_DIRECTORY));
    let workspaces = root.join(WORKSPACES_DIRECTORY);
    let workspace = workspace_root.map(workspace_key).transpose()?.map(|id| {
        locations
            .and_then(|item| item.workspaces.get(&id).cloned())
            .unwrap_or_else(|| workspaces.join(id))
    });
    Ok(PrivateDirectories {
        root,
        data,
        cache,
        workspaces,
        workspace,
    })
}

pub(crate) fn location_overrides(home: &Path, plugin_id: &str) -> StorageResult<LocationOverrides> {
    let locations = read(home)?.plugins.remove(plugin_id).unwrap_or_default();
    let entries = |values: BTreeMap<String, PathBuf>| {
        values
            .into_iter()
            .map(|(workspace_id, path)| WorkspaceLocation {
                workspace_id,
                path: crate::skill::target::display_path(&path),
            })
            .collect()
    };
    Ok(LocationOverrides {
        private: locations
            .private
            .as_deref()
            .map(crate::skill::target::display_path),
        cache: locations
            .cache
            .as_deref()
            .map(crate::skill::target::display_path),
        workspaces: entries(locations.workspaces),
        outputs: entries(locations.outputs),
    })
}

pub(crate) fn output_directory(
    plugin_id: &str,
    workspace_root: &Path,
    selection: Option<&Path>,
    default_relative: &Path,
) -> StorageResult<PathBuf> {
    output_directory_at(
        &crate::store::paths::agent_home(),
        plugin_id,
        workspace_root,
        selection,
        default_relative,
    )
}

fn is_extension_authoring_dir(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        ancestor.join("extensions.json").is_file() || ancestor.join("plugin.json").is_file()
    })
}

fn output_directory_at(
    home: &Path,
    plugin_id: &str,
    workspace_root: &Path,
    selection: Option<&Path>,
    default_relative: &Path,
) -> StorageResult<PathBuf> {
    if !valid_id(plugin_id) {
        return Err("拓展 ID 无效".into());
    }
    if let Some(path) = selection {
        return canonical_directory(path);
    }
    let registry = read(home)?;
    let workspace_id = workspace_key(workspace_root)?;
    if let Some(path) = registry
        .plugins
        .get(plugin_id)
        .and_then(|item| item.outputs.get(&workspace_id))
    {
        return Ok(path.clone());
    }
    if default_relative.as_os_str().is_empty()
        || default_relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("输出默认值必须是工作区内的相对子目录".into());
    }
    let root = canonical_directory(workspace_root)?;
    if is_extension_authoring_dir(&root) {
        let private = private_directories(home, plugin_id, None)?;
        return crate::path_guard::resolve_real_path(&private.data.join(default_relative));
    }
    crate::path_guard::resolve_real_path(&root.join(default_relative))
}

fn registry_path(home: &Path) -> PathBuf {
    home.join("data").join("extension-storage.json")
}

fn read(home: &Path) -> StorageResult<Registry> {
    match fs::read(registry_path(home)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(error) => Err(error.into()),
    }
}

fn workspace_key(root: &Path) -> StorageResult<String> {
    let root = canonical_directory(root)?;
    let display = crate::skill::target::display_path(&root);
    let registry = crate::workspace_registry::Registry::load()?;
    if let Some(entry) = registry.workspaces.iter().find(|entry| {
        valid_id(&entry.id) && crate::workspace_registry::paths_equal(&entry.path, &display)
    }) {
        return Ok(entry.id.clone());
    }
    Ok(crate::skill::target::workspace_id(&root).replace(':', "-"))
}

fn canonical_directory(path: &Path) -> StorageResult<PathBuf> {
    if !path.is_absolute() {
        return Err("目录必须是绝对路径".into());
    }
    let canonical = path.canonicalize()?;
    if !canonical.is_dir() {
        return Err("请选择已存在的文件夹".into());
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_user_selected_directories_are_resolved_by_ownership() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".himind")
            .join("test-tmp")
            .join(format!(
                "himind-storage-locations-{}-{}",
                std::process::id(),
                crate::capability::plugin::next_request_id()
            ));
        let home = root.join("agent-state");
        let workspace = root.join("workspace");
        let outside = root.join("user-selected elsewhere");
        let output = root.join("user-selected exports");
        let persistent = root.join("user-selected data");
        let cache = root.join("user-selected cache");
        for path in [&workspace, &outside, &output, &persistent, &cache] {
            fs::create_dir_all(path).unwrap();
        }
        let workspace = workspace.canonicalize().unwrap();
        let outside = outside.canonicalize().unwrap();
        let output = output.canonicalize().unwrap();
        let persistent = persistent.canonicalize().unwrap();
        let cache = cache.canonicalize().unwrap();
        for change in [
            Change::new("com.himind.one", Area::Private, None, Some(&persistent)).unwrap(),
            Change::new("com.himind.one", Area::Cache, None, Some(&cache)).unwrap(),
            Change::new(
                "com.himind.one",
                Area::Workspace,
                Some(&workspace),
                Some(&outside),
            )
            .unwrap(),
            Change::new(
                "com.himind.one",
                Area::Output,
                Some(&workspace),
                Some(&output),
            )
            .unwrap(),
        ] {
            change.save_at(&home).unwrap();
        }
        let locations = private_directories(&home, "com.himind.one", Some(&workspace)).unwrap();
        assert_eq!(locations.root, persistent);
        assert_eq!(locations.data, persistent.join("data"));
        assert_eq!(locations.cache, cache);
        assert_eq!(locations.workspace.as_ref(), Some(&outside));
        assert_eq!(locations.workspaces, persistent.join(WORKSPACES_DIRECTORY));
        fs::create_dir_all(&locations.data).unwrap();
        fs::write(locations.data.join("state.json"), b"persistent").unwrap();
        fs::write(locations.cache.join("thumbnail.webp"), b"cache").unwrap();
        fs::write(outside.join("workspace.json"), b"workspace").unwrap();
        assert_eq!(
            output_directory_at(
                &home,
                "com.himind.one",
                &workspace,
                None,
                Path::new("输出/封面"),
            )
            .unwrap(),
            output
        );
        fs::write(output.join("cover.png"), b"cover").unwrap();

        let selected_program_directory = root.join("installed version");
        fs::create_dir_all(&selected_program_directory).unwrap();
        let selected_program_directory = selected_program_directory.canonicalize().unwrap();
        assert_eq!(
            output_directory_at(
                &home,
                "com.himind.two",
                &workspace,
                Some(&selected_program_directory),
                Path::new("输出/封面")
            )
            .unwrap(),
            selected_program_directory
        );
        let default_output = workspace.join("输出/封面");
        assert_eq!(
            output_directory_at(
                &home,
                "com.himind.two",
                &workspace,
                None,
                Path::new("输出/封面"),
            )
            .unwrap(),
            default_output
        );
        let default = private_directories(&home, "com.himind.two", None).unwrap();
        assert_eq!(
            default.root,
            home.join(EXTENSION_DATA_DIRECTORY).join("com.himind.two")
        );
        assert_eq!(default.cache, default.root.join(CACHE_DIRECTORY));
        assert_eq!(default.workspaces, default.root.join(WORKSPACES_DIRECTORY));
        let workspace_data =
            private_directories(&home, "com.himind.two", Some(&workspace)).unwrap();
        assert!(workspace_data
            .workspace
            .as_ref()
            .unwrap()
            .starts_with(&default.workspaces));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_output_directory_never_targets_extension_authoring_repo() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".himind")
            .join("test-tmp")
            .join(format!(
                "himind-storage-ext-guard-{}-{}",
                std::process::id(),
                crate::capability::plugin::next_request_id()
            ));
        let home = root.join("agent-state");
        let ext_repo = root.join("himind-short-video");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&ext_repo).unwrap();
        fs::write(ext_repo.join("extensions.json"), "{}").unwrap();
        let resolved = output_directory_at(
            &home,
            "com.himind.video-cover",
            &ext_repo,
            None,
            Path::new("输出/封面"),
        )
        .unwrap();
        assert!(
            !resolved.starts_with(&ext_repo),
            "default output leaked into extension authoring repo: {}",
            resolved.display()
        );
        let expected_prefix = private_directories(&home, "com.himind.video-cover", None)
            .unwrap()
            .data;
        let resolved_display = PathBuf::from(crate::skill::target::display_path(&resolved));
        assert!(
            resolved_display.starts_with(&expected_prefix),
            "expected output under plugin private data dir {}, got {}",
            expected_prefix.display(),
            resolved_display.display()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
