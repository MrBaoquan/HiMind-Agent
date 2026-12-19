//! Read-only views for the desktop conversation's registered workspace.

use super::local_results::{is_reparse, local_path, ordinary_chain};
use serde::Serialize;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 1000;
const MAX_TEXT: usize = 256 * 1024;
const MAX_STATUS: usize = 2 * 1024 * 1024;
const INVALID: &str = "SESSION_WORKSPACE_PATH_INVALID";
const UNAVAILABLE: &str = "SESSION_WORKSPACE_RESOURCE_UNAVAILABLE";
const TOO_LARGE: &str = "SESSION_WORKSPACE_RESOURCE_TOO_LARGE";
const NO_TEXT: &str = "SESSION_WORKSPACE_RESOURCE_NOT_TEXT";

pub(crate) fn root(workspace: &str) -> Result<PathBuf, &'static str> {
    let path = local_path(workspace).map_err(|_| INVALID)?;
    if !path.is_absolute() || !ordinary_chain(&path).is_ok_and(|entry| entry.is_dir()) {
        return Err(UNAVAILABLE);
    }
    Ok(path)
}

pub(crate) fn relative(value: &str) -> Result<PathBuf, &'static str> {
    // Leave Git metadata, including a linked worktree's pointer, out of the browser.
    if value.is_empty()
        || value.len() > 4096
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part.eq_ignore_ascii_case(".git"))
        || value.contains('\\')
    {
        return Err(INVALID);
    }
    let path = local_path(value).map_err(|_| INVALID)?;
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(INVALID);
    }
    Ok(path)
}

#[derive(Serialize)]
pub(crate) struct DirectoryEntry {
    name: String,
    path: String,
    directory: bool,
}

#[derive(Serialize)]
pub(crate) struct Listing<T> {
    entries: Vec<T>,
    truncated: bool,
}

pub(crate) fn directory(
    workspace: &str,
    path: &str,
) -> Result<Listing<DirectoryEntry>, &'static str> {
    let root = root(workspace)?;
    let target = if path.is_empty() {
        root.clone()
    } else {
        root.join(relative(path)?)
    };
    if !ordinary_chain(&target).is_ok_and(|entry| entry.is_dir()) {
        return Err(UNAVAILABLE);
    }
    let mut entries = Vec::new();
    let mut truncated = false;
    for item in fs::read_dir(&target).map_err(|_| UNAVAILABLE)? {
        let item = item.map_err(|_| UNAVAILABLE)?;
        let Some(name) = item.file_name().into_string().ok() else {
            continue;
        };
        let path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        if relative(&path).is_err() {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(item.path()) else {
            continue;
        };
        if is_reparse(&metadata) || (!metadata.is_file() && !metadata.is_dir()) {
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        entries.push(DirectoryEntry {
            name,
            path,
            directory: metadata.is_dir(),
        });
    }
    entries.sort_unstable_by(|a, b| {
        b.directory.cmp(&a.directory).then_with(|| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.name.cmp(&b.name))
        })
    });
    Ok(Listing { entries, truncated })
}

#[derive(Serialize)]
pub(crate) struct TextPreview {
    pub text: String,
}

fn text_preview(bytes: Vec<u8>) -> Result<TextPreview, &'static str> {
    let text = String::from_utf8(bytes).map_err(|_| NO_TEXT)?;
    if text
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\r' | '\n' | '\t'))
    {
        return Err(NO_TEXT);
    }
    Ok(TextPreview { text })
}

pub(crate) fn read(workspace: &str, path: &str) -> Result<TextPreview, &'static str> {
    text_preview(read_file(workspace, path, MAX_TEXT)?)
}

pub(crate) fn preview_media(workspace: &str, path: &str) -> Result<serde_json::Value, String> {
    let target = relative(path)?;
    let extension = target
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "pdf" | "png" | "jpg" | "jpeg" | "webp") {
        return Err(NO_TEXT.into());
    }
    let bytes = read_file(
        workspace,
        path,
        super::workflow_artifacts::MAX_DOCUMENT_BYTES,
    )?;
    super::workflow_artifacts::preview_format(&target, bytes).map_err(|error| error.to_string())
}

fn read_file(workspace: &str, path: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
    let root = root(workspace)?;
    let target = root.join(relative(path)?);
    let metadata = ordinary_chain(&target).map_err(|_| UNAVAILABLE)?;
    if !metadata.is_file() {
        return Err(UNAVAILABLE);
    }
    if metadata.len() > limit as u64 {
        return Err(TOO_LARGE);
    }
    #[cfg(windows)]
    let bytes = super::runtime::read_workspace_preview(&root, &target, limit)
        .map_err(|_| UNAVAILABLE)?
        .bytes()
        .to_vec();
    #[cfg(not(windows))]
    let bytes = {
        let root = root.canonicalize().map_err(|_| UNAVAILABLE)?;
        let resolved = target.canonicalize().map_err(|_| UNAVAILABLE)?;
        if !resolved.starts_with(root)
            || !ordinary_chain(&target).is_ok_and(|entry| entry.is_file())
        {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Vec::new();
        fs::File::open(resolved)
            .map_err(|_| UNAVAILABLE)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() > limit {
            return Err(TOO_LARGE);
        }
        bytes
    };
    Ok(bytes)
}

pub(crate) fn reveal(workspace: &str, path: &str) -> Result<PathBuf, &'static str> {
    let _ = relative(path)?;
    super::local_results::resolve(workspace, path).map_err(|_| UNAVAILABLE)
}

pub(crate) fn git(root: &Path, filters: &[String]) -> Result<Command, &'static str> {
    let executable = crate::runtime::process::resolve_executable("git")
        .filter(|path| path.is_absolute())
        .ok_or("SESSION_WORKSPACE_GIT_UNAVAILABLE")?;
    let root = root.to_str().ok_or(INVALID)?;
    let cwd = crate::runtime::process::canonical_workspace(root).map_err(|_| UNAVAILABLE)?;
    let mut command = crate::runtime::process::hidden_command(executable);
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.longpaths=true",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "diff.renames=false",
            "-c",
            "core.quotePath=false",
        ]);
    for key in filters {
        command.arg("-c").arg(format!("{key}="));
    }
    Ok(command)
}

pub(crate) struct GitOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) bytes: Vec<u8>,
    pub(crate) truncated: bool,
}

pub(crate) fn git_output(
    mut command: Command,
    max_bytes: usize,
) -> Result<GitOutput, &'static str> {
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    let stdout = child.stdout.take().ok_or(UNAVAILABLE)?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let until = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(UNAVAILABLE);
            }
        }
    };
    let mut bytes = reader
        .join()
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    Ok(GitOutput {
        status,
        bytes,
        truncated,
    })
}

pub(crate) fn git_read(
    workspace: &Path,
    arguments: &[&str],
    max_bytes: usize,
) -> Result<Option<String>, &'static str> {
    let mut command = git(workspace, &[])?;
    command.args(arguments);
    let output = git_output(command, max_bytes)?;
    if output.truncated {
        return Err(TOO_LARGE);
    }
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8(output.bytes).map_err(|_| UNAVAILABLE)?,
    ))
}

pub(crate) struct GitWorkspace {
    root: PathBuf,
    prefix: String,
    filters: Vec<String>,
}

pub(crate) fn git_workspace(workspace: &str) -> Result<Option<GitWorkspace>, &'static str> {
    let root = root(workspace)?;
    let mut expected_top = None;
    for parent in root.ancestors() {
        match fs::symlink_metadata(parent.join(".git")) {
            Ok(metadata) if !is_reparse(&metadata) && (metadata.is_dir() || metadata.is_file()) => {
                expected_top = Some(parent.canonicalize().map_err(|_| UNAVAILABLE)?);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(UNAVAILABLE),
        }
    }
    let Some(expected_top) = expected_top else {
        return Ok(None);
    };
    let mut top = git(&root, &[])?;
    top.args(["rev-parse", "--show-toplevel"]);
    let top = git_output(top, 8192)?;
    let top_path = std::str::from_utf8(&top.bytes)
        .map_err(|_| UNAVAILABLE)?
        .trim_end_matches(['\n', '\r']);
    if !top.status.success()
        || top.truncated
        || !Path::new(top_path)
            .canonicalize()
            .is_ok_and(|path| path == expected_top)
    {
        return Err(UNAVAILABLE);
    }
    let mut discovery = git(&root, &[])?;
    discovery.args(["rev-parse", "--show-prefix"]);
    let discovery = git_output(discovery, 4096)?;
    if !discovery.status.success() || discovery.truncated {
        return Err(UNAVAILABLE);
    }
    let prefix = String::from_utf8(discovery.bytes).map_err(|_| UNAVAILABLE)?;
    // Worktree inspection may otherwise run clean/process filters from repository config.
    let mut config = git(&root, &[])?;
    config.args([
        "config",
        "--null",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.(clean|process)$",
    ]);
    let config = git_output(config, 64 * 1024)?;
    if config.truncated || (!config.status.success() && config.status.code() != Some(1)) {
        return Err(UNAVAILABLE);
    }
    let config = String::from_utf8(config.bytes).map_err(|_| UNAVAILABLE)?;
    let filters = config.split_terminator('\0').map(str::to_owned).collect();
    Ok(Some(GitWorkspace {
        root,
        prefix: prefix.trim_end_matches(['\n', '\r']).to_owned(),
        filters,
    }))
}

#[derive(Serialize)]
pub(crate) struct GitEntry {
    path: String,
    staged: String,
    unstaged: String,
}

#[derive(Serialize)]
pub(crate) struct GitChanges {
    repository: bool,
    #[serde(flatten)]
    files: Listing<GitEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<LineTotals>,
}

impl GitChanges {
    pub(crate) fn has_changes(&self) -> bool {
        self.files.truncated || !self.files.entries.is_empty()
    }
}

#[derive(Default, Serialize)]
struct LineTotals {
    added: u64,
    deleted: u64,
}

fn parse_numstat(bytes: &[u8]) -> Option<LineTotals> {
    let mut lines = LineTotals::default();
    for record in bytes.split_inclusive(|byte| *byte == 0) {
        let mut fields = record.strip_suffix(b"\0")?.splitn(3, |byte| *byte == b'\t');
        let added = fields.next()?;
        let deleted = fields.next()?;
        if fields.next()?.is_empty() {
            return None;
        }
        if added == b"-" && deleted == b"-" {
            continue;
        }
        lines.added = lines
            .added
            .checked_add(std::str::from_utf8(added).ok()?.parse().ok()?)?;
        lines.deleted = lines
            .deleted
            .checked_add(std::str::from_utf8(deleted).ok()?.parse().ok()?)?;
    }
    Some(lines)
}

fn tracked_lines(root: &Path, filters: &[String]) -> Option<LineTotals> {
    let mut command = git(root, filters).ok()?;
    command.args([
        "diff",
        "HEAD",
        "--numstat",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--ignore-submodules=all",
        "--",
        ".",
    ]);
    let output = git_output(command, MAX_STATUS).ok()?;
    if output.truncated || !output.status.success() {
        return None;
    }
    parse_numstat(&output.bytes)
}

pub(crate) fn changes(workspace: &str) -> Result<GitChanges, &'static str> {
    changes_with_summary(workspace, false)
}

pub(crate) fn changes_with_summary(
    workspace: &str,
    summary: bool,
) -> Result<GitChanges, &'static str> {
    let Some(GitWorkspace {
        root,
        prefix,
        filters,
    }) = git_workspace(workspace)?
    else {
        return Ok(GitChanges {
            repository: false,
            lines: None,
            files: Listing {
                entries: vec![],
                truncated: false,
            },
        });
    };
    let mut command = git(&root, &filters)?;
    command.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
        "--ignore-submodules=all",
        "--",
        ".",
    ]);
    let output = git_output(command, MAX_STATUS)?;
    if !output.status.success() && !output.truncated {
        return Err(UNAVAILABLE);
    }
    // Porcelain v1 is repository-relative even in a registered nested workspace.
    let end = output
        .bytes
        .iter()
        .rposition(|byte| *byte == 0)
        .map_or(0, |index| index + 1);
    let mut entries = Vec::new();
    let mut truncated = output.truncated;
    for record in output.bytes[..end].split(|byte| *byte == 0) {
        if record.len() < 4 || record[2] != b' ' {
            continue;
        }
        let Ok(path) = std::str::from_utf8(&record[3..]) else {
            continue;
        };
        let Some(path) = path
            .strip_prefix(&prefix)
            .filter(|path| relative(path).is_ok())
        else {
            continue;
        };
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        entries.push(GitEntry {
            path: path.to_owned(),
            staged: char::from(record[0]).into(),
            unstaged: char::from(record[1]).into(),
        });
    }
    Ok(GitChanges {
        repository: true,
        lines: if summary {
            tracked_lines(&root, &filters)
        } else {
            None
        },
        files: Listing { entries, truncated },
    })
}

#[derive(Serialize)]
pub(crate) struct GitDiff {
    staged: String,
    unstaged: String,
    truncated: bool,
}

pub(crate) fn diff(workspace: &str, path: &str) -> Result<GitDiff, &'static str> {
    let relative_path = relative(path)?;
    let GitWorkspace { root, filters, .. } =
        git_workspace(workspace)?.ok_or("SESSION_WORKSPACE_NOT_GIT")?;
    // Git can show a tracked deletion. Validate the path on disk when present,
    // and reject changes that would enter a linked directory.
    for ancestor in relative_path
        .ancestors()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let candidate = root.join(ancestor);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {
                let metadata = ordinary_chain(&candidate).map_err(|_| UNAVAILABLE)?;
                if ancestor == relative_path && !metadata.is_file() {
                    return Err(UNAVAILABLE);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    let run_diff = |staged| -> Result<(String, bool), &'static str> {
        let mut command = git(&root, &filters)?;
        command.args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
        ]);
        if staged {
            command.arg("--cached");
        }
        command.args([OsStr::new("--"), relative_path.as_os_str()]);
        let output = git_output(command, MAX_TEXT)?;
        if !output.status.success() && !output.truncated {
            return Err(UNAVAILABLE);
        }
        Ok((
            String::from_utf8_lossy(&output.bytes).into_owned(),
            output.truncated,
        ))
    };
    let (staged, staged_truncated) = run_diff(true)?;
    let (unstaged, unstaged_truncated) = run_diff(false)?;
    Ok(GitDiff {
        staged,
        unstaged,
        truncated: staged_truncated || unstaged_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestWorkspace(PathBuf);

    impl TestWorkspace {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("himind-workspace-{:016x}", rand::random::<u64>()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lists_one_directory_and_reads_only_bounded_workspace_text() {
        let workspace = TestWorkspace::new();
        let dir = workspace.0.join("文档");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(workspace.0.join(".git")).unwrap();
        fs::write(dir.join("空.md"), "").unwrap();
        fs::write(dir.join("说明.md"), "# 内容\n").unwrap();
        fs::write(dir.join("binary.bin"), [0, 1, 2]).unwrap();
        fs::write(dir.join("large.txt"), vec![b'a'; MAX_TEXT + 1]).unwrap();
        let root = workspace.0.to_str().unwrap();
        let listing = directory(root, "").unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].path, "文档");
        assert!(listing.entries[0].directory);
        assert_eq!(directory(root, "文档").unwrap().entries.len(), 4);
        assert_eq!(read(root, "文档/空.md").unwrap().text, "");
        assert_eq!(read(root, "文档/说明.md").unwrap().text, "# 内容\n");
        assert_eq!(read(root, "文档/binary.bin").err(), Some(NO_TEXT));
        assert_eq!(read(root, "文档/large.txt").err(), Some(TOO_LARGE));
        assert_eq!(read(root, "../outside").err(), Some(INVALID));
        assert_eq!(directory(root, ".git").err(), Some(INVALID));
        #[cfg(windows)]
        {
            let outside = TestWorkspace::new();
            let source = outside.0.join("outside.txt");
            fs::write(&source, "not in workspace").unwrap();
            fs::hard_link(&source, dir.join("linked.txt")).unwrap();
            assert_eq!(read(root, "文档/linked.txt").err(), Some(UNAVAILABLE));
        }
    }

    #[test]
    fn numstat_counts_only_text_and_rejects_partial_records() {
        let lines = parse_numstat(b"2\t1\ta\tb\0-\t-\tbin\x003\t4\tfile\0").unwrap();
        assert_eq!((lines.added, lines.deleted), (5, 5));
        assert!(parse_numstat(b"1\t2\tpartial").is_none());
    }

    #[test]
    fn keeps_staged_and_unstaged_diffs_separate_in_nested_workspace() {
        let workspace = TestWorkspace::new();
        let root = workspace.0.to_str().unwrap();
        assert!(!changes(root).unwrap().repository);
        let run = |args: &[&str]| {
            let output = git(&workspace.0, &[]).unwrap().args(args).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q"]);
        assert!(changes_with_summary(root, true).unwrap().lines.is_none());
        let nested = workspace.0.join("工作 目录");
        fs::create_dir(&nested).unwrap();
        let file = nested.join("a [file].txt");
        let deleted = nested.join("deleted.txt");
        fs::write(&file, "original\n").unwrap();
        fs::write(&deleted, "removed\n").unwrap();
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=Workspace test",
            "-c",
            "user.email=workspace@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ]);
        fs::write(&file, "staged\n").unwrap();
        run(&["add", "工作 目录/a [file].txt"]);
        fs::write(&file, "unstaged\n").unwrap();
        fs::remove_file(deleted).unwrap();
        fs::write(nested.join("新文件.txt"), "new\n").unwrap();
        fs::write(workspace.0.join("outside.txt"), "outside\n").unwrap();
        let root = nested.to_str().unwrap();
        run(&["add", "outside.txt"]);
        let summary = changes_with_summary(root, true).unwrap();
        let lines = summary.lines.unwrap();
        assert_eq!((lines.added, lines.deleted), (1, 2));
        let changes = changes(root).unwrap();
        assert!(serde_json::to_value(&changes)
            .unwrap()
            .get("lines")
            .is_none());
        assert!(changes.repository && !changes.files.truncated);
        assert_eq!(
            changes
                .files
                .entries
                .iter()
                .map(|entry| (
                    entry.path.as_str(),
                    entry.staged.as_str(),
                    entry.unstaged.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("a [file].txt", "M", "M"),
                ("deleted.txt", " ", "D"),
                ("新文件.txt", "?", "?")
            ]
        );
        let patch = diff(root, "a [file].txt").unwrap();
        assert!(patch.staged.contains("-original\n+staged"));
        assert!(patch.unstaged.contains("-staged\n+unstaged"));
        assert!(diff(root, "deleted.txt")
            .unwrap()
            .unstaged
            .contains("-removed"));
        assert_eq!(diff(root, "../outside.txt").err(), Some(INVALID));
    }
}
