//! Resolve a conversation result to an existing local folder. Never executes a file.
use std::error::Error;
use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};

pub(super) fn local_path(value: &str) -> Result<PathBuf, Box<dyn Error>> {
    if value.is_empty()
        || value.len() > 4096
        || value.trim() != value
        || value.chars().any(char::is_control)
        || value.starts_with("\\\\")
        || value.starts_with("//")
    {
        return Err("SESSION_RESULT_PATH_INVALID".into());
    }
    let normalized = value.replace('\\', "/");
    // The only permitted colon is a local absolute Windows drive prefix.
    if normalized.char_indices().any(|(index, ch)| {
        ch == ':'
            && !(cfg!(windows)
                && index == 1
                && normalized.as_bytes()[0].is_ascii_alphabetic()
                && normalized.as_bytes().get(2) == Some(&b'/'))
    }) {
        return Err("SESSION_RESULT_PATH_INVALID".into());
    }
    let path = PathBuf::from(normalized);
    for component in path.components() {
        match component {
            Component::ParentDir => return Err("SESSION_RESULT_OUTSIDE_WORKSPACE".into()),
            Component::Normal(part) => {
                #[cfg(windows)]
                {
                    let name = part.to_string_lossy();
                    let stem = name
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_uppercase();
                    let numbered_device = stem.len() == 4
                        && (stem.starts_with("COM") || stem.starts_with("LPT"))
                        && matches!(stem.as_bytes()[3], b'1'..=b'9');
                    if name.ends_with(['.', ' '])
                        || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                        || numbered_device
                    {
                        return Err("SESSION_RESULT_PATH_INVALID".into());
                    }
                }
                #[cfg(not(windows))]
                let _ = part;
            }
            #[cfg(windows)]
            Component::Prefix(prefix) if !matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {
                return Err("SESSION_RESULT_PATH_INVALID".into());
            }
            _ => {}
        }
    }
    // A rooted path without its own local drive must not inherit another drive.
    if path.has_root() && !path.is_absolute() {
        return Err("SESSION_RESULT_PATH_INVALID".into());
    }
    Ok(path)
}

pub(super) fn is_reparse(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    false
}

pub(super) fn ordinary_chain(path: &Path) -> Result<Metadata, Box<dyn Error>> {
    let mut current = PathBuf::new();
    let mut last = None;
    for component in path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let metadata = fs::symlink_metadata(&current).map_err(|_| "SESSION_RESULT_NOT_FOUND")?;
        if is_reparse(&metadata) {
            return Err("SESSION_RESULT_REPARSE_POINT".into());
        }
        if !metadata.is_dir() && !metadata.is_file() {
            return Err("SESSION_RESULT_PATH_INVALID".into());
        }
        last = Some(metadata);
    }
    last.ok_or_else(|| "SESSION_RESULT_PATH_INVALID".into())
}

fn within(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|expected| {
        let Some(actual) = parts.next() else {
            return false;
        };
        #[cfg(windows)]
        return actual
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected.as_os_str().to_string_lossy());
        #[cfg(not(windows))]
        return actual == expected;
    })
}

/// Names only. The selected path does not authorize reading or sending bytes.
pub(crate) fn search_workspace_files(
    workspace_root: &str,
    query: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    if query.len() > 240 || query.chars().any(char::is_control) {
        return Err("SESSION_FILE_QUERY_INVALID".into());
    }
    let root = local_path(workspace_root)?;
    if !root.is_absolute() || !ordinary_chain(&root)?.is_dir() {
        return Err("SESSION_RESULT_WORKSPACE_UNAVAILABLE".into());
    }
    let query = query.replace('\\', "/").to_lowercase();
    let mut matches = Vec::new();
    for entry in walkdir::WalkDir::new(&root)
        .min_depth(1)
        .max_depth(10)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !name.starts_with('.')
                && !matches!(name.as_ref(), "node_modules" | "target" | "dist")
                && entry
                    .metadata()
                    .is_ok_and(|metadata| !is_reparse(&metadata))
        })
        .take(10_000)
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(path) = entry.path().strip_prefix(&root).ok().and_then(Path::to_str) else {
            continue;
        };
        let path = path.replace('\\', "/");
        if local_path(&path).is_err() || path.contains(['\n', '\r', '\u{fffd}']) {
            continue;
        }
        let lower = path.to_lowercase();
        if lower.contains(&query) {
            let file_name = lower.rsplit('/').next().unwrap_or(&lower);
            matches.push((!file_name.starts_with(&query), path));
        }
    }
    matches.sort_unstable();
    Ok(matches.into_iter().take(24).map(|(_, path)| path).collect())
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceFileReference {
    pub path: String,
    pub identity: String,
}

/// A label and filesystem identity only. The adapter's existing permission
/// mode still determines whether the executor can read or edit the path.
pub(crate) fn reference_workspace_file(
    workspace: &str,
    relative: &str,
) -> Result<WorkspaceFileReference, Box<dyn Error>> {
    let path = local_path(relative)?;
    if relative.len() > 1024
        || path.components().any(|part| !matches!(
            part, Component::Normal(name) if name.to_str().is_some_and(|name| !name.starts_with('.'))
        ))
    {
        return Err("SESSION_FILE_REFERENCE_INVALID".into());
    }
    let workspace = local_path(workspace)?;
    let target = workspace.join(path);
    if !workspace.is_absolute() || !ordinary_chain(&target)?.is_file() {
        return Err("SESSION_FILE_REFERENCE_INVALID".into());
    }
    #[cfg(windows)]
    let (path, identity) = super::runtime::workspace_file_identity(&workspace, &target)?;
    #[cfg(unix)]
    let (path, identity) = {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        let root = workspace.canonicalize()?;
        let resolved = target.canonicalize()?;
        let metadata = ordinary_chain(&target)?;
        let path = resolved
            .strip_prefix(&root)?
            .to_str()
            .ok_or("SESSION_FILE_REFERENCE_INVALID")?;
        let identity = format!(
            "{:x}",
            Sha256::digest(format!("{}:{}", metadata.dev(), metadata.ino()))
        );
        (path.to_owned(), identity)
    };
    #[cfg(not(any(unix, windows)))]
    return Err("SESSION_FILE_REFERENCE_INVALID".into());
    #[cfg(any(unix, windows))]
    Ok(WorkspaceFileReference { path, identity })
}

pub(crate) fn verify_file_references(
    workspace: &str,
    references: &[WorkspaceFileReference],
) -> Result<(), &'static str> {
    if references.len() > 8 {
        return Err("SESSION_FILE_REFERENCE_INVALID");
    }
    let mut paths = std::collections::HashSet::new();
    for reference in references {
        let current = reference_workspace_file(workspace, &reference.path)
            .map_err(|_| "SESSION_FILE_REFERENCE_STALE")?;
        if current.identity != reference.identity || current.path != reference.path {
            return Err("SESSION_FILE_REFERENCE_STALE");
        }
        if !paths.insert(&reference.path) {
            return Err("SESSION_FILE_REFERENCE_INVALID");
        }
    }
    Ok(())
}

pub(crate) fn file_reference_message(
    content: &str,
    paths: &[WorkspaceFileReference],
) -> Result<String, &'static str> {
    let labels = paths
        .iter()
        .map(|reference| &reference.path)
        .collect::<Vec<_>>();
    let labels = serde_json::to_string(&labels).map_err(|_| "SESSION_FILE_REFERENCE_INVALID")?;
    let labels = labels.replace('$', "\\u0024");
    let message = format!("{content}\n\nReferenced workspace paths: {labels}");
    if message.encode_utf16().count() > 32_000 {
        return Err("SESSION_MESSAGE_INVALID");
    }
    Ok(message)
}

fn resolve_target(
    workspace_root: &str,
    requested: &str,
) -> Result<(PathBuf, PathBuf, Metadata), Box<dyn Error>> {
    let workspace = local_path(workspace_root)?;
    if !workspace.is_absolute() || !ordinary_chain(&workspace)?.is_dir() {
        return Err("SESSION_RESULT_WORKSPACE_UNAVAILABLE".into());
    }
    let requested = local_path(requested)?;
    let candidate = if requested.is_absolute() {
        requested
    } else {
        workspace.join(requested)
    };
    // Check lexical containment before probing any caller-supplied absolute path.
    if !within(&candidate, &workspace) {
        return Err("SESSION_RESULT_OUTSIDE_WORKSPACE".into());
    }
    let metadata = ordinary_chain(&candidate)?;
    let root = fs::canonicalize(workspace).map_err(|_| "SESSION_RESULT_WORKSPACE_UNAVAILABLE")?;
    let target = fs::canonicalize(candidate).map_err(|_| "SESSION_RESULT_NOT_FOUND")?;
    if !within(&target, &root) {
        return Err("SESSION_RESULT_OUTSIDE_WORKSPACE".into());
    }
    Ok((root, target, metadata))
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct LocatedResult {
    pub path: String,
    pub absolute_path: String,
    pub directory: bool,
}

/// Resolve a literal path from the persisted conversation workspace.
pub(crate) fn locate(
    workspace_root: &str,
    requested: &str,
) -> Result<LocatedResult, Box<dyn Error>> {
    let (root, target, metadata) = resolve_target(workspace_root, requested)?;
    let relative = target
        .components()
        .skip(root.components().count())
        .collect::<PathBuf>();
    let path = relative
        .to_str()
        .ok_or("SESSION_RESULT_PATH_INVALID")?
        .replace('\\', "/");
    if path
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Err("SESSION_RESULT_PATH_INVALID".into());
    }
    Ok(LocatedResult {
        path,
        absolute_path: crate::extension_workspace::display_path(&target),
        directory: metadata.is_dir(),
    })
}

/// Reveal a result's containing directory using the host directory action.
pub(crate) fn resolve(workspace_root: &str, requested: &str) -> Result<PathBuf, Box<dyn Error>> {
    let (root, target, metadata) = resolve_target(workspace_root, requested)?;
    let folder = if metadata.is_file() {
        target
            .parent()
            .ok_or("SESSION_RESULT_PATH_INVALID")?
            .to_path_buf()
    } else {
        target
    };
    if !within(&folder, &root) {
        return Err("SESSION_RESULT_OUTSIDE_WORKSPACE".into());
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn locates_files_and_directories_within_the_conversation_workspace() {
        let fixture = Fixture::new();
        let workspace = fixture.workspace();
        let file = locate(&workspace, "src/result file.md").unwrap();
        assert_eq!(file.path, "src/result file.md");
        assert!(!file.directory);
        assert_eq!(
            locate(&workspace, &file.absolute_path).unwrap().path,
            file.path
        );
        assert!(locate(&workspace, "src").unwrap().directory);
        assert!(locate(&workspace, ".").unwrap().path.is_empty());
        assert!(locate(&workspace, "../工作区-other").is_err());
        assert!(locate(&workspace, "missing")
            .unwrap_err()
            .to_string()
            .contains("NOT_FOUND"));
    }

    static NEXT: AtomicU64 = AtomicU64::new(1);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-local-results-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("工作区/src")).unwrap();
            fs::create_dir_all(root.join("工作区-other")).unwrap();
            fs::write(root.join("工作区/src/result file.md"), "result").unwrap();
            Self(root)
        }
        fn workspace(&self) -> String {
            self.0.join("工作区").to_string_lossy().into_owned()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.is_absolute()
                && self.0.starts_with(std::env::temp_dir())
                && self
                    .0
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("himind-local-results-")
            {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn file_search_returns_only_matching_workspace_relative_names() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        fs::write(Path::new(&root).join(".result.md"), "hidden").unwrap();
        fs::write(fixture.0.join("工作区-other/result.md"), "outside").unwrap();
        let paths = search_workspace_files(&root, "RESULT").unwrap();
        assert_eq!(paths, ["src/result file.md"]);
        assert!(search_workspace_files(&root, "bad\nquery").is_err());
    }

    #[test]
    fn file_and_directory_resolve_to_existing_folder() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        let expected = fs::canonicalize(Path::new(&root).join("src")).unwrap();
        assert_eq!(resolve(&root, "src/result file.md").unwrap(), expected);
        assert_eq!(resolve(&root, "src").unwrap(), expected);
        assert_eq!(
            resolve(
                &root,
                &Path::new(&root)
                    .join("src/result file.md")
                    .to_string_lossy()
            )
            .unwrap(),
            expected
        );
        assert_eq!(
            resolve(&root, ".").unwrap(),
            fs::canonicalize(root).unwrap()
        );
    }

    #[test]
    fn missing_files_and_workspace_are_not_opened() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        assert!(resolve(&root, "src/deleted.md")
            .unwrap_err()
            .to_string()
            .contains("NOT_FOUND"));
        assert!(resolve(&format!("{root}/missing"), ".").is_err());
        assert!(resolve(".", ".").is_err());
        assert!(resolve(&format!("{root}/src/result file.md"), ".").is_err());
    }

    #[test]
    fn rejects_external_paths_and_protocols_before_opening() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        for path in [
            "../outside",
            "src/../../outside",
            "file:///C:/test",
            "https://example.invalid/",
            "javascript:noop",
            "//server/share",
            "\\\\server\\share",
            "\\\\?\\C:\\test",
            "src/a\n.md",
            "src/a\0.md",
            "C:relative",
            "src/file.md:stream",
            "",
        ] {
            assert!(resolve(&root, path).is_err(), "accepted {path:?}");
        }
        let sibling = fixture.0.join("工作区-other");
        assert!(resolve(&root, &sibling.to_string_lossy())
            .unwrap_err()
            .to_string()
            .contains("OUTSIDE_WORKSPACE"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_even_when_target_is_inside_workspace() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        std::os::unix::fs::symlink(
            Path::new(&root).join("src"),
            Path::new(&root).join("linked"),
        )
        .unwrap();
        assert!(resolve(&root, "linked/result file.md")
            .unwrap_err()
            .to_string()
            .contains("REPARSE_POINT"));
        assert!(resolve(&format!("{root}/linked"), "result file.md")
            .unwrap_err()
            .to_string()
            .contains("REPARSE_POINT"));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_junctions_and_a_junction_workspace() {
        let fixture = Fixture::new();
        let root = fixture.workspace();
        let link = Path::new(&root).join("linked");
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "New-Item -ItemType Junction -Path $env:HIMIND_RESULT_TEST_LINK -Target $env:HIMIND_RESULT_TEST_TARGET -ErrorAction Stop | Out-Null"])
            .env("HIMIND_RESULT_TEST_LINK", &link)
            .env("HIMIND_RESULT_TEST_TARGET", Path::new(&root).join("src"))
            .status().unwrap();
        assert!(
            status.success(),
            "failed to create isolated junction fixture"
        );
        assert!(resolve(&root, "linked/result file.md")
            .unwrap_err()
            .to_string()
            .contains("REPARSE_POINT"));
        assert!(resolve(&link.to_string_lossy(), "result file.md")
            .unwrap_err()
            .to_string()
            .contains("REPARSE_POINT"));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_devices_and_alternate_streams() {
        let fixture = Fixture::new();
        for path in [
            "NUL",
            "con.txt",
            "COM1.log",
            "lpt9",
            "src.",
            "src ",
            "C:/other:stream",
            "/Windows",
        ] {
            assert!(
                resolve(&fixture.workspace(), path).is_err(),
                "accepted {path:?}"
            );
        }
    }
}
