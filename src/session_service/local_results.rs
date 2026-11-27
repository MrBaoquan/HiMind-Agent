//! Resolve a conversation result to an existing local folder. Never executes a file.
use std::error::Error;
use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};

fn local_path(value: &str) -> Result<PathBuf, Box<dyn Error>> {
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

fn is_reparse(metadata: &Metadata) -> bool {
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

fn ordinary_chain(path: &Path) -> Result<Metadata, Box<dyn Error>> {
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

/// The caller supplies the persisted session workspace, never a caller-chosen root.
/// The returned folder must be opened with the host's existing directory action.
pub(crate) fn resolve(workspace_root: &str, requested: &str) -> Result<PathBuf, Box<dyn Error>> {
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
