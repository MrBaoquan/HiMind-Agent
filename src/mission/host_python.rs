//! Resolve Python for confirmed host checks without a shell or Store alias.
use std::{
    collections::HashSet,
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const OVERRIDE: &str = "HIMIND_HOST_PYTHON";

fn usable(path: &Path, workspace: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
    {
        return None;
    }
    let Ok(target) = path.canonicalize() else {
        return None;
    };
    #[cfg(not(windows))]
    let inside_workspace = target.starts_with(workspace);
    #[cfg(windows)]
    let inside_workspace = target
        .components()
        .zip(workspace.components())
        .take_while(|(a, b)| {
            a.as_os_str().to_string_lossy().to_lowercase()
                == b.as_os_str().to_string_lossy().to_lowercase()
        })
        .count()
        == workspace.components().count();
    if inside_workspace {
        return None;
    }
    #[cfg(windows)]
    if target
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
    {
        return None;
    }
    fs::metadata(&target)
        .is_ok_and(|file| file.is_file() && file.len() > 0)
        .then_some({
            #[cfg(windows)]
            {
                target
            }
            #[cfg(not(windows))]
            {
                path.to_owned()
            } // Keep a venv's symlink so CPython sees its pyvenv.cfg.
        })
}

pub(super) fn resolve_python(
    workspace: &Path,
    timeout: Duration,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<PathBuf, Box<dyn Error>> {
    let workspace = workspace
        .canonicalize()
        .map_err(|_| "Python check workspace is unavailable")?;
    let explicit = env::var_os(OVERRIDE).filter(|value| !value.is_empty());
    #[cfg(windows)]
    let managed = explicit
        .is_none()
        .then(|| {
            env::var_os("UV_PYTHON_INSTALL_DIR")
                .map(PathBuf::from)
                .into_iter()
                .chain(env::var_os("APPDATA").map(|root| PathBuf::from(root).join("uv/python")))
                .flat_map(|root| uv_python_candidates(&root))
        })
        .into_iter()
        .flatten();
    #[cfg(not(windows))]
    let managed = std::iter::empty();
    let path = env::var_os("PATH").unwrap_or_default();
    #[cfg(windows)]
    let started = std::time::Instant::now();
    choose_python(
        &workspace,
        explicit.as_deref().map(Path::new),
        env::split_paths(&path),
        managed,
        |path| {
            if is_canceled()? || timeout.is_zero() {
                return Err("Python check interpreter preflight canceled or timed out".into());
            }
            #[cfg(windows)]
            {
                let remaining = timeout
                    .min(Duration::from_secs(5))
                    .checked_sub(started.elapsed())
                    .filter(|duration| !duration.is_zero())
                    .ok_or("Python check interpreter preflight exceeded its deadline")?;
                probe_windows_python(path, remaining, is_canceled)
            }
            #[cfg(not(windows))]
            {
                let _ = path;
                Ok(true)
            }
        },
    )
}

fn choose_python(
    workspace: &Path,
    explicit: Option<&Path>,
    directories: impl IntoIterator<Item = PathBuf>,
    managed: impl IntoIterator<Item = PathBuf>,
    mut probe: impl FnMut(&Path) -> Result<bool, Box<dyn Error>>,
) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(path) = explicit {
        let path = usable(path, workspace).ok_or(
            "HIMIND_HOST_PYTHON must point to a real interpreter outside the candidate; no fallback was used",
        )?;
        if probe(&path)? {
            return Ok(path);
        }
        return Err("HIMIND_HOST_PYTHON did not start a usable 64-bit CPython 3.12+ with SQLite; no fallback was used".into());
    }
    // The same installed managed runtime wins in desktop and build processes.
    // Fallback PATH lookup accepts real executables, never .cmd shims.
    // The two approved command spellings describe the same interpreter.
    #[cfg(windows)]
    let names = ["python.exe", "python3.exe"];
    #[cfg(not(windows))]
    let names = ["python3", "python"];
    let candidates = managed.into_iter().chain(
        directories
            .into_iter()
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| names.into_iter().map(move |name| dir.join(name))),
    );
    let mut tried = HashSet::new();
    for candidate in candidates {
        if let Some(path) = usable(&candidate, workspace) {
            if tried.insert(path.clone()) && probe(&path)? {
                return Ok(path);
            }
        }
    }
    #[cfg(windows)]
    return Err("Python check interpreter unavailable; install 64-bit CPython 3.12+ with SQLite or set HIMIND_HOST_PYTHON to its absolute executable path (Windows Store aliases are ignored)".into());
    #[cfg(not(windows))]
    return Err("Python check interpreter unavailable; install Python or set HIMIND_HOST_PYTHON to its absolute executable path".into());
}

// Keep discovery in sync with scripts/build-python.ps1. Do not start uv or
// require its moving minor-version junction to find an installed runtime.
#[cfg(windows)]
fn uv_python_candidates(root: &Path) -> Vec<PathBuf> {
    if !root.is_absolute() {
        return Vec::new();
    }
    let mut patches = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(patch) = name
                .to_str()
                .and_then(|name| name.strip_prefix("cpython-3.12."))
                .and_then(|name| name.strip_suffix("-windows-x86_64-none"))
                .filter(|part| {
                    (1..=9).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
                })
                .and_then(|part| part.parse::<u32>().ok())
            else {
                continue;
            };
            patches.push((patch, entry.path().join("python.exe")));
        }
    }
    patches.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
    std::iter::once(root.join("cpython-3.12-windows-x86_64-none/python.exe"))
        .chain(patches.into_iter().map(|(_, path)| path))
        .collect()
}

pub(super) fn configure_python_command(command: &mut Command, executable: &Path) {
    for (name, _) in env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PYTHON")
        {
            command.env_remove(name);
        }
    }
    command
        .env(OVERRIDE, executable)
        .env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONNOUSERSITE", "1");
}

#[cfg(windows)]
fn probe_windows_python(
    path: &Path,
    timeout: Duration,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<bool, Box<dyn Error>> {
    use crate::runtime::{owned_tree::OwnedTree, process};
    use std::{process::Stdio, thread, time::Instant};

    // Keep the probe independent of candidate code, site startup and PYTHON*
    // settings. No arbitrary child output is exposed in a check receipt.
    let mut command = process::hidden_command(path);
    command
        .current_dir(path.parent().ok_or("Python interpreter has no directory")?)
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            "import sqlite3, sys; ok = sys.implementation.name == 'cpython' and sys.version_info >= (3, 12) and sys.maxsize > 2**32; sqlite3.connect(':memory:').execute('SELECT 1').fetchone(); sys.exit(0 if ok else 1)",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    process::remove_himind_secret_environment(&mut command);
    let started = Instant::now();
    let Ok((mut child, tree)) = OwnedTree::spawn(&mut command) else {
        return Ok(false);
    };
    let mut succeeded = None;
    let result = loop {
        match is_canceled() {
            Ok(false) => {}
            Ok(true) => break Err("Python check interpreter preflight was canceled".into()),
            Err(error) => break Err(error),
        }
        if succeeded.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => succeeded = Some(status.success()),
                Ok(None) => {}
                Err(_) => {
                    break Err(
                        "Python check interpreter preflight could not read exit status".into(),
                    );
                }
            }
        }
        if let Some(success) = succeeded {
            // Windows can report the root exit before the Job accounting
            // catches up. Wait for the same owned tree to drain, not just the PID.
            match tree.has_active_processes() {
                Ok(false) => break Ok(success),
                Ok(true) => {}
                Err(error) => break Err(error),
            }
        }
        let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
            break Err("Python check interpreter preflight exceeded its deadline".into());
        };
        thread::sleep(remaining.min(Duration::from_millis(20)));
    };
    if result.is_err() {
        tree.terminate(&mut child)
            .map_err(|_| "Python check interpreter preflight could not stop its process tree")?;
    }
    result
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn path_fallback_skips_aliases_empty_files_and_candidate_executables() {
        let temp = super::super::runtime_resources::test_support::Fixture::new();
        let root = &temp.root;
        let workspace = root.join("candidate 含空格");
        let aliases = root.join("WindowsApps");
        let broken = root.join("broken");
        let managed = root.join("managed/python.exe");
        for path in [
            &workspace,
            &aliases,
            &broken,
            &managed.parent().unwrap().to_owned(),
        ] {
            fs::create_dir(path).unwrap();
        }
        fs::write(workspace.join("python.exe"), b"untrusted").unwrap();
        fs::write(aliases.join("python.exe"), b"alias").unwrap();
        fs::write(broken.join("python.exe"), b"").unwrap();
        fs::write(&managed, b"placeholder for path-selection test").unwrap();
        let canonical = workspace.canonicalize().unwrap();
        let directories = [
            aliases,
            broken,
            workspace,
            managed.parent().unwrap().to_owned(),
        ];
        assert_eq!(
            choose_python(&canonical, None, directories.clone(), None, |_| Ok(true)).unwrap(),
            managed.canonicalize().unwrap(),
        );
        assert!(
            choose_python(&canonical, None, directories[..3].to_vec(), None, |_| Ok(
                true
            ))
            .is_err()
        );
        assert!(choose_python(
            &canonical,
            Some(Path::new("python.exe")),
            directories,
            Some(managed),
            |_| Ok(true),
        )
        .unwrap_err()
        .to_string()
        .contains("no fallback"));
    }

    #[test]
    fn windows_preflight_rejects_nonempty_broken_python_before_running_a_check() {
        let workspace = super::super::runtime_resources::test_support::Fixture::new();
        let broken = workspace.root.join("partial/python.exe");
        fs::create_dir(broken.parent().unwrap()).unwrap();
        fs::write(&broken, b"not a Windows executable").unwrap();
        let python =
            resolve_python(&workspace.workspace, Duration::from_secs(5), &|| Ok(false)).unwrap();
        let candidate = workspace.workspace.canonicalize().unwrap();
        let probe = |path: &Path| probe_windows_python(path, Duration::from_secs(5), &|| Ok(false));
        assert_eq!(
            choose_python(
                &candidate,
                None,
                [python.parent().unwrap().to_owned()],
                Some(broken.clone()),
                probe
            )
            .unwrap(),
            python
        );
        let failure = choose_python(&candidate, Some(&broken), [], Some(python), probe)
            .unwrap_err()
            .to_string();
        assert!(
            failure.contains("with SQLite; no fallback was used"),
            "{failure}"
        );
    }

    #[test]
    fn managed_runtime_falls_back_to_latest_working_patch_before_path() {
        let fixture = super::super::runtime_resources::test_support::Fixture::new();
        let managed = fixture.root.join("custom uv");
        let on_path = fixture.root.join("path");
        let prepare = |dir: PathBuf| {
            fs::create_dir_all(&dir).unwrap();
            let executable = dir.join("python.exe");
            fs::write(&executable, b"placeholder for path-selection test").unwrap();
            executable.canonicalize().unwrap()
        };
        let old = prepare(managed.join("cpython-3.12.9-windows-x86_64-none"));
        let working = prepare(managed.join("cpython-3.12.13-windows-x86_64-none"));
        let broken = prepare(managed.join("cpython-3.12.14-windows-x86_64-none"));
        let _ = prepare(managed.join("cpython-3.12.99rc1-windows-x86_64-none"));
        let _ = prepare(on_path.clone());
        let mut probes = Vec::new();
        let selected = choose_python(
            &fixture.workspace.canonicalize().unwrap(),
            None,
            [on_path],
            uv_python_candidates(&managed),
            |path| {
                probes.push(path.to_owned());
                Ok(path != broken)
            },
        )
        .unwrap();
        assert_eq!(selected, working);
        assert_eq!(probes, [broken, working]);
        assert_ne!(selected, old);
    }
}
