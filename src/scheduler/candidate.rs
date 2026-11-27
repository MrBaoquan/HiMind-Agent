//! Host-owned snapshots for scheduled code candidates. Source is never written.
//!
//! Only Git-tracked and non-ignored untracked files are copied. Every copied
//! byte is hashed; Git metadata, ignored build output and reparse points are
//! excluded. The candidate has its own Git metadata, so even a commit made in
//! the candidate cannot change the source repository.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceFile {
    pub path: String,
    pub sha256: Option<String>,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateReceipt {
    pub schema_version: String,
    pub occurrence_id: String,
    pub source_root: String,
    pub source_head: String,
    pub source_manifest_sha256: String,
    pub files: Vec<SourceFile>,
    pub candidate_root: String,
    pub baseline_head: String,
    pub git_config_sha256: String,
    pub excluded: Vec<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn path_text(path: &Path) -> Result<String> {
    let text = path.to_str().ok_or("候选目录必须使用 Unicode 路径")?;
    #[cfg(windows)]
    {
        // The Mission contract accepts local drive paths, not Win32 device
        // syntax. Only remove canonicalize's prefix after checking the drive
        // kind; UNC, device paths and traversal never become local grants.
        use std::path::Prefix;
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
            || !matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err("代码候选只支持无上级跳转的本地盘符绝对路径".into());
        }
        return crate::workspace_registry::normalize_path(text).map_err(Into::into);
    }
    #[cfg(not(windows))]
    Ok(text.to_owned())
}

fn ordinary_chain(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        let metadata = match fs::symlink_metadata(ancestor) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let mut linked = metadata.file_type().is_symlink();
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            linked |= metadata.file_attributes() & 0x400 != 0;
        }
        if linked {
            return Err("代码候选不接受符号链接或重解析目录".into());
        }
    }
    Ok(())
}

fn safe_relative(value: &str) -> Result<&Path> {
    let path = Path::new(value);
    if value.is_empty()
        || value.chars().any(char::is_control)
        || value.contains('\\')
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || path.components().any(|part| {
            part.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(".git")
        })
    {
        return Err("源码清单含不安全的相对路径".into());
    }
    Ok(path)
}

fn git_command(root: &Path, args: &[&str]) -> Result<Command> {
    let executable =
        crate::runtime::process::resolve_executable("git").ok_or("Git 检查程序不可用")?;
    if !executable.is_absolute() {
        return Err("Git 检查程序必须由宿主解析完整路径".into());
    }
    let mut command = Command::new(executable);
    command
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.longpaths=true",
            "-c",
            "core.hooksPath=",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        // CreateProcessW still rejects a long process cwd. The runtime helper
        // uses an existing identity-checked short alias when the volume has
        // one, otherwise gives a precise unsupported-path error before spawn.
        .current_dir(crate::runtime::process::canonical_workspace(&path_text(
            root,
        )?)?);
    // Git must not inherit an unrelated repository, index or object store.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_TEMPLATE_DIR",
    ] {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_CONFIG_") {
            command.env_remove(name);
        }
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    // Candidate add/commit must never execute inherited clean filters, hooks,
    // signing programs or fsmonitor commands from personal Git configuration.
    command.env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    );
    command.env("GIT_NO_LAZY_FETCH", "1");
    crate::runtime::process::configure_hidden_process(&mut command);
    Ok(command)
}

/// The prepared checkpoint must not receive opt-in filters, alternate object
/// databases, global attributes, or a detached index from the host environment.
pub(crate) fn checkpoint_git_command(root: &Path, args: &[&std::ffi::OsStr]) -> Result<Command> {
    let mut command = git_command(root, &[])?;
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            &format!("core.attributesFile={null}"),
            "-c",
            &format!("core.excludesFile={null}"),
        ])
        .args(args);
    Ok(command)
}

pub(crate) fn checkpoint_git_text(root: &Path, args: &[&str]) -> Result<String> {
    let args = args.iter().map(std::ffi::OsStr::new).collect::<Vec<_>>();
    let output = checkpoint_git_command(root, &args)?.output()?;
    if !output.status.success() {
        return Err("isolated checkpoint Git command failed".into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_command(root, args)?.output()?;
    if !output.status.success() {
        return Err(format!("代码候选 Git 操作失败：{}", args.first().unwrap_or(&"git")).into());
    }
    Ok(output.stdout)
}

/// Git for Windows can read long loose-object names with core.longpaths, but
/// object temp-file creation still fails when the final name crosses MAX_PATH.
/// During host snapshot/checkpoint capture only, write objects to a shorter
/// sibling under the same managed storage. Rust then publishes them into this
/// candidate's own .git; no alternate, config pointer or environment override
/// survives.
pub(crate) struct SnapshotObjects(PathBuf);

impl SnapshotObjects {
    pub(crate) fn allocate(storage: &Path) -> Result<Self> {
        ordinary_chain(storage)?;
        for _ in 0..4 {
            let path = storage.join(format!("o-{:016x}", rand::random::<u64>()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err("无法分配独立 Git 对象准备目录".into())
    }

    fn git(&self, root: &Path, args: &[&str]) -> Result<()> {
        let output = git_command(root, args)?
            .env("GIT_OBJECT_DIRECTORY", path_text(&self.0)?)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "代码候选 Git 对象准备失败：{}",
                args.first().unwrap_or(&"git")
            )
            .into());
        }
        Ok(())
    }

    pub(crate) fn checkpoint_command(
        &self,
        root: &Path,
        args: &[&std::ffi::OsStr],
    ) -> Result<Command> {
        let mut command = checkpoint_git_command(root, args)?;
        // This exact relative directory is the validated candidate object
        // store. It is resolved from the same root used by checkpoint Git,
        // avoids Windows drive/list-separator quoting, and is never persisted.
        command
            .env("GIT_OBJECT_DIRECTORY", path_text(&self.0)?)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", ".git/objects");
        Ok(command)
    }

    pub(crate) fn publish(&self, candidate: &Path) -> Result<()> {
        let target = candidate.join(".git/objects");
        ordinary_chain(&target)?;
        for folder in fs::read_dir(&self.0)? {
            let folder = folder?;
            let name = folder.file_name().to_string_lossy().into_owned();
            if name == "info" || name == "pack" {
                if !folder.file_type()?.is_dir() || fs::read_dir(folder.path())?.next().is_some() {
                    return Err("候选 Git 对象准备产生了非预期的打包或外部引用".into());
                }
                continue;
            }
            if !folder.file_type()?.is_dir()
                || name.len() != 2
                || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("候选 Git 对象准备目录结构异常".into());
            }
            let fanout = target.join(&name);
            ordinary_chain(&fanout)?;
            fs::create_dir_all(&fanout)?;
            for object in fs::read_dir(folder.path())? {
                let object = object?;
                let filename = object.file_name().to_string_lossy().into_owned();
                if !object.file_type()?.is_file()
                    || filename.len() != 38
                    || !filename.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err("候选 Git 对象内容不是独立 SHA-1 松散对象".into());
                }
                Self::publish_loose_object(&object.path(), &fanout.join(filename))?;
            }
        }
        Ok(())
    }

    fn publish_loose_object(source: &Path, target: &Path) -> Result<()> {
        use std::io::Write;

        ordinary_chain(target)?;
        let bytes = fs::read(source)?;
        let temporary = target.with_file_name(format!(".hi-object-{:016x}", rand::random::<u64>()));
        let result = (|| -> Result<()> {
            // Flush before publishing. An interrupted write leaves only an
            // unaddressed staging file, never a truncated Git object.
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            // Both paths are under the same candidate object store. Linking
            // is atomic and create-only, so replay cannot replace an object
            // or follow a pre-existing final symlink/reparse point.
            match fs::hard_link(&temporary, target) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    ordinary_chain(target)?;
                    if !fs::symlink_metadata(target)?.is_file() || fs::read(target)? != bytes {
                        return Err(
                            "candidate Git object collision or invalid existing object".into()
                        );
                    }
                    Ok(())
                }
                Err(error) => Err(error.into()),
            }
        })();
        let _ = fs::remove_file(&temporary);
        result
    }
}

impl Drop for SnapshotObjects {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(root, args)?)?.trim().to_owned())
}

fn source_manifest(source: &Path) -> Result<Vec<SourceFile>> {
    let listed = git(
        source,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )?;
    let paths = listed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|bytes| std::str::from_utf8(bytes).map(str::to_owned))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    if paths.len() > MAX_FILES {
        return Err("源码清单超过代码候选文件数量上限".into());
    }
    let mut total = 0u64;
    let mut result = Vec::with_capacity(paths.len());
    for path in paths {
        let target = source.join(safe_relative(&path)?);
        ordinary_chain(&target)?;
        let (sha256, bytes) = match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    return Err("代码候选不接受子模块、目录条目或特殊文件".into());
                }
                total = total.checked_add(metadata.len()).ok_or("源码大小溢出")?;
                if total > MAX_BYTES {
                    return Err("源码清单超过代码候选 256 MiB 上限".into());
                }
                let bytes = fs::read(&target)?;
                if bytes.len() as u64 != metadata.len() {
                    return Err("冻结期间源码发生变化，请重试".into());
                }
                (Some(digest(&bytes)), metadata.len())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, 0),
            Err(error) => return Err(error.into()),
        };
        result.push(SourceFile {
            path,
            sha256,
            bytes,
        });
    }
    Ok(result)
}

/// Source observation recorded under the source read lease. The porcelain
/// hash captures staged and unstaged state while the manifest hashes bytes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceState {
    pub head: String,
    pub manifest_sha256: String,
    pub status_sha256: String,
    pub index_sha256: Option<String>,
    pub dirty: bool,
}

pub(crate) fn capture_source_state(source: &Path) -> Result<SourceState> {
    ordinary_chain(source)?;
    let source = source.canonicalize()?;
    let head = git_text(&source, &["rev-parse", "HEAD"])?;
    let files = source_manifest(&source)?;
    let index = PathBuf::from(git_text(&source, &["rev-parse", "--git-path", "index"])?);
    let index = if index.is_absolute() {
        index
    } else {
        source.join(index)
    };
    ordinary_chain(&index)?;
    let index_sha256 = match fs::read(&index) {
        Ok(bytes) => Some(digest(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let output = git_command(
        &source,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?
    .env("GIT_OPTIONAL_LOCKS", "0")
    .output()?;
    if !output.status.success() {
        return Err("could not inspect source Git status for snapshot evidence".into());
    }
    Ok(SourceState {
        head,
        manifest_sha256: digest(&serde_json::to_vec(&files)?),
        status_sha256: digest(&output.stdout),
        index_sha256,
        dirty: !output.stdout.is_empty(),
    })
}

/// Check the trusted allocation, stored receipt, pristine host copy and
/// independent Git metadata. This proves provenance only, never authorization.
/// Candidate worktree edits are expected over time. The original source need
/// not be accessible or unchanged after the host adopts its frozen copy.
pub(crate) fn validate_prepared_snapshot(receipt: &CandidateReceipt, storage: &Path) -> Result<()> {
    ordinary_chain(storage)?;
    let storage = storage.canonicalize()?;
    let allocation = storage.join(digest(receipt.occurrence_id.as_bytes()));
    let candidate = allocation.join("workspace");
    let document = allocation.join("source-manifest.json");
    ordinary_chain(&candidate)?;
    ordinary_chain(&document)?;
    let stored: CandidateReceipt = serde_json::from_slice(&fs::read(document)?)?;
    if &stored != receipt
        || receipt.schema_version != "scheduled_candidate.v1"
        || receipt.candidate_root != path_text(&candidate)?
        || receipt.source_manifest_sha256 != digest(&serde_json::to_vec(&receipt.files)?)
    {
        return Err("prepared workspace allocation or source manifest receipt changed".into());
    }
    let baseline = allocation.join("baseline-source");
    for file in &receipt.files {
        let path = baseline.join(safe_relative(&file.path)?);
        ordinary_chain(&path)?;
        match (&file.sha256, fs::symlink_metadata(&path)) {
            (Some(expected), Ok(metadata))
                if metadata.is_file() && metadata.len() == file.bytes =>
            {
                if digest(&fs::read(&path)?) != *expected {
                    return Err("frozen source snapshot contents changed".into());
                }
            }
            (None, Err(error))
                if error.kind() == std::io::ErrorKind::NotFound && file.bytes == 0 => {}
            _ => return Err("frozen source snapshot file identity changed".into()),
        }
    }
    validate_snapshot_git(&candidate, receipt)?;
    Ok(())
}

pub(crate) fn validate_initial_snapshot(receipt: &CandidateReceipt) -> Result<()> {
    let candidate = Path::new(&receipt.candidate_root);
    validate_snapshot_git(candidate, receipt)?;
    let expected = receipt.files.iter().filter(|file| file.sha256.is_some());
    let actual = source_manifest(candidate)?;
    if !expected.eq(actual.iter()) {
        return Err("prepared workspace files changed before initial confirmation".into());
    }
    let status = git_command(
        candidate,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored",
        ],
    )?
    .env("GIT_OPTIONAL_LOCKS", "0")
    .output()?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Err(
            "prepared workspace index or untracked files changed before initial confirmation"
                .into(),
        );
    }
    Ok(())
}

fn validate_snapshot_git(candidate: &Path, receipt: &CandidateReceipt) -> Result<()> {
    let metadata = candidate.join(".git");
    ordinary_chain(&metadata)?;
    ordinary_chain(&metadata.join("config"))?;
    ordinary_chain(&metadata.join("objects/info"))?;
    if !metadata.is_dir()
        || digest(&fs::read(metadata.join("config"))?) != receipt.git_config_sha256
        || fs::symlink_metadata(metadata.join("objects/info/alternates")).is_ok()
        || fs::symlink_metadata(metadata.join("commondir")).is_ok()
        || fs::symlink_metadata(metadata.join("config.worktree")).is_ok()
    {
        return Err("candidate Git config or independent object store changed".into());
    }
    let common =
        PathBuf::from(checkpoint_git_text(candidate, &["rev-parse", "--git-common-dir"])?.trim());
    let common = if common.is_absolute() {
        common
    } else {
        candidate.join(common)
    };
    if common.canonicalize()? != metadata.canonicalize()?
        || checkpoint_git_text(candidate, &["rev-parse", "HEAD"])?.trim() != receipt.baseline_head
    {
        return Err("candidate Git root or frozen baseline changed".into());
    }
    Ok(())
}

/// Validate both existing path chains before a caller creates a durable lock
/// under host storage. This prevents the lock itself from mutating the source.
pub(crate) fn validate_snapshot_storage(source: &Path, storage: &Path) -> Result<()> {
    ordinary_chain(source)?;
    ordinary_chain(storage)?;
    let source = source.canonicalize()?;
    let mut absolute = std::path::absolute(storage)?;
    let mut suffix = Vec::new();
    while !absolute.exists() {
        suffix.push(
            absolute
                .file_name()
                .ok_or("snapshot storage has no existing parent")?
                .to_owned(),
        );
        if !absolute.pop() {
            return Err("snapshot storage has no existing parent".into());
        }
    }
    let mut resolved = absolute.canonicalize()?;
    for name in suffix.into_iter().rev() {
        resolved.push(name);
    }
    if resolved.starts_with(&source) || source.starts_with(&resolved) {
        return Err("snapshot storage must be separate from the source workspace".into());
    }
    Ok(())
}

const MAX_MISSION_DIFF_BYTES: usize = 16 * 1024 * 1024;

pub(crate) struct FrozenMissionDiff {
    pub changed_paths: Vec<String>,
    pub uri: String,
    pub sha256: String,
    pub size_bytes: usize,
}

pub(crate) fn scheduled_storage_root() -> PathBuf {
    crate::store::paths::agent_home().join("scheduled-code-candidates")
}

pub(crate) fn completion_receipt(
    storage: &Path,
    binding: &super::authorization::Binding,
    source_root: &str,
) -> Result<CandidateReceipt> {
    ordinary_chain(storage)?;
    let receipt_path = storage
        .canonicalize()?
        .join(digest(binding.occurrence_id.as_bytes()))
        .join("source-manifest.json");
    ordinary_chain(&receipt_path)?;
    let receipt: CandidateReceipt = serde_json::from_slice(&fs::read(receipt_path)?)?;
    if receipt.occurrence_id != binding.occurrence_id
        || receipt.candidate_root != binding.candidate_root
        || receipt.source_manifest_sha256 != binding.source_manifest_sha256
        || !crate::workspace_registry::paths_equal(&receipt.source_root, source_root)
    {
        return Err("native completion snapshot does not match the frozen occurrence".into());
    }
    Ok(receipt)
}

/// Compute a standard, binary-capable Git patch from two frozen trees. The
/// checkpoint tree includes non-ignored files via the host's temporary index.
/// No checkout, index write, patch application or project script is needed.
pub(crate) fn freeze_mission_diff(
    receipt: &CandidateReceipt,
    storage: &Path,
    tree: &str,
    validate_paths: impl FnOnce(&[String]) -> Result<()>,
) -> Result<FrozenMissionDiff> {
    validate_prepared_snapshot(receipt, storage)?;
    let valid_object = |id: &str| id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid_object(tree) || !valid_object(&receipt.baseline_head) {
        return Err("scheduled result lacks a frozen Git object identity".into());
    }
    let candidate = Path::new(&receipt.candidate_root);
    if checkpoint_git_text(candidate, &["cat-file", "-t", tree])?.trim() != "tree" {
        return Err("scheduled result checkpoint does not reference a Git tree".into());
    }
    let names = capture_mission_diff_git(
        candidate,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            &receipt.baseline_head,
            tree,
            "--",
        ],
    )?;
    let paths = names
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let path = std::str::from_utf8(part)?;
            safe_relative(path)?;
            Ok(path.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    validate_paths(&paths)?;
    let patch = capture_mission_diff_git(
        candidate,
        &[
            "-c",
            "diff.external=",
            "diff",
            "--binary",
            "--full-index",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &receipt.baseline_head,
            tree,
            "--",
        ],
    )?;
    if patch.is_empty() != paths.is_empty() {
        return Err("scheduled result diff is inconsistent with its changed paths".into());
    }
    let sha256 = digest(&patch);
    let path = mission_diff_path(storage, &receipt.occurrence_id, &sha256)?;
    let _lock = crate::store::atomic_file::lock(&path)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == patch.len() as u64 => {
            if fs::read(&path)? != patch {
                return Err(
                    "existing scheduled diff content conflicts with its frozen receipt".into(),
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::store::atomic_file::write_without_backup(&path, &patch)?;
        }
        Ok(_) => return Err("existing scheduled diff is not the expected artifact".into()),
        Err(error) => return Err(error.into()),
    }
    Ok(FrozenMissionDiff {
        changed_paths: paths,
        uri: path_text(&path)?,
        sha256,
        size_bytes: patch.len(),
    })
}

fn capture_mission_diff_git(candidate: &Path, args: &[&str]) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Duration;

    let args = args.iter().map(std::ffi::OsStr::new).collect::<Vec<_>>();
    let mut command = checkpoint_git_command(candidate, &args)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, _tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)?;
    let stdout = child
        .stdout
        .take()
        .ok_or("scheduled diff has no output pipe")?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        stdout
            .take((MAX_MISSION_DIFF_BYTES + 1) as u64)
            .read_to_end(&mut output)?;
        Ok::<_, std::io::Error>(output)
    });
    let status = crate::runtime::process::wait_for_child_until_with_cancel(
        &mut child,
        Duration::from_secs(15),
        "scheduled Git diff",
        &mut || Ok(false),
    )?;
    let bytes = reader
        .join()
        .map_err(|_| "scheduled diff output reader stopped")??;
    if bytes.len() > MAX_MISSION_DIFF_BYTES {
        return Err("scheduled diff exceeds the artifact size limit".into());
    }
    if !status.success() {
        return Err("scheduled Git diff failed".into());
    }
    Ok(bytes)
}

fn mission_diff_path(storage: &Path, occurrence_id: &str, sha256: &str) -> Result<PathBuf> {
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid scheduled diff SHA-256".into());
    }
    ordinary_chain(storage)?;
    let allocation = storage
        .canonicalize()?
        .join(digest(occurrence_id.as_bytes()));
    let path = allocation.join(format!("diff-{sha256}.patch"));
    ordinary_chain(&path)?;
    ordinary_chain(&crate::store::atomic_file::lock_path(&path))?;
    Ok(path)
}

pub(crate) fn validate_mission_diff(
    storage: &Path,
    occurrence_id: &str,
    uri: &str,
    sha256: &str,
    size_bytes: usize,
) -> Result<()> {
    read_mission_diff(storage, occurrence_id, uri, sha256, size_bytes).map(drop)
}

pub(crate) fn read_mission_diff(
    storage: &Path,
    occurrence_id: &str,
    uri: &str,
    sha256: &str,
    size_bytes: usize,
) -> Result<Vec<u8>> {
    let path = mission_diff_path(storage, occurrence_id, sha256)?;
    if uri != path_text(&path)? || size_bytes > MAX_MISSION_DIFF_BYTES {
        return Err("frozen scheduled diff failed its identity, size or content hash".into());
    }
    read_frozen_artifact(&path, sha256, size_bytes)
}

pub(crate) fn read_frozen_artifact(
    path: &Path,
    sha256: &str,
    size_bytes: usize,
) -> Result<Vec<u8>> {
    use std::io::Read;

    ordinary_chain(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() != size_bytes as u64 {
        return Err("frozen artifact no longer has its recorded size or file type".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(size_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() != size_bytes || digest(&bytes) != sha256 {
        return Err("frozen artifact failed verification against its recorded SHA-256".into());
    }
    Ok(bytes)
}

/// Allocate a durable candidate once. Replays retain its code changes and never
/// refresh it from a source workspace that may since have changed.
pub(crate) fn prepare(
    source: &Path,
    storage: &Path,
    occurrence_id: &str,
) -> Result<CandidateReceipt> {
    if occurrence_id.is_empty()
        || occurrence_id.len() > 512
        || occurrence_id.chars().any(char::is_control)
    {
        return Err("代码候选缺少有效的触发身份".into());
    }
    ordinary_chain(source)?;
    let source = source.canonicalize()?;
    if !source.is_dir() {
        return Err("代码候选源目录不可用".into());
    }
    ordinary_chain(storage)?;
    let absolute_storage = std::path::absolute(storage)?;
    if absolute_storage.starts_with(&source) || source.starts_with(&absolute_storage) {
        return Err("代码候选存储必须与源工作区分离".into());
    }
    fs::create_dir_all(&absolute_storage)?;
    let storage = absolute_storage.canonicalize()?;
    if storage.starts_with(&source) || source.starts_with(&storage) {
        return Err("代码候选存储与源目录重叠".into());
    }
    let allocation = storage.join(digest(occurrence_id.as_bytes()));
    ordinary_chain(&allocation)?;
    let _lock = crate::store::atomic_file::lock(&allocation.with_extension("lock"))?;
    let receipt_path = allocation.join("source-manifest.json");
    let candidate = allocation.join("workspace");
    let baseline = allocation.join("baseline-source");
    if receipt_path.is_file() {
        let receipt: CandidateReceipt = serde_json::from_slice(&fs::read(&receipt_path)?)?;
        if receipt.schema_version != "scheduled_candidate.v1"
            || receipt.occurrence_id != occurrence_id
            || Path::new(&receipt.source_root).canonicalize()? != source
            || Path::new(&receipt.candidate_root).canonicalize()? != candidate
            || receipt.source_manifest_sha256 != digest(&serde_json::to_vec(&receipt.files)?)
        {
            return Err("已保存代码候选的身份或源码清单不匹配".into());
        }
        ordinary_chain(&candidate)?;
        for file in &receipt.files {
            if let Some(expected) = &file.sha256 {
                let path = baseline.join(safe_relative(&file.path)?);
                ordinary_chain(&path)?;
                if digest(&fs::read(path)?) != *expected {
                    return Err("候选原始源码快照已变化，停止自动处理".into());
                }
            }
        }
        if git_text(&candidate, &["rev-parse", "HEAD"])? != receipt.baseline_head {
            return Err("代码候选基线已变化，保留候选并等待人工检查".into());
        }
        return Ok(receipt);
    }
    if allocation.exists() {
        return Err("代码候选准备曾中断，保留已有文件并等待人工检查".into());
    }
    let top =
        PathBuf::from(git_text(&source, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    if top != source {
        return Err("首批代码候选需要登记完整 Git 工作区根目录".into());
    }
    let head = git_text(&source, &["rev-parse", "HEAD"])?;
    let files = source_manifest(&source)?;
    fs::create_dir_all(&candidate)?;
    for file in &files {
        let Some(expected) = &file.sha256 else {
            continue;
        };
        let relative = safe_relative(&file.path)?;
        let from = source.join(relative);
        ordinary_chain(&from)?;
        let content = fs::read(&from)?;
        if digest(&content) != *expected {
            return Err("冻结期间源码发生变化，已保留准备记录".into());
        }
        let target = candidate.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, &content)?;
        let original = baseline.join(relative);
        if let Some(parent) = original.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(original, content)?;
    }
    if source_manifest(&source)? != files || git_text(&source, &["rev-parse", "HEAD"])? != head {
        return Err("冻结期间源码发生变化，已保留代码候选供检查".into());
    }
    git(
        &candidate,
        &["init", "--quiet", "--template=", "--object-format=sha1"],
    )?;
    let objects = SnapshotObjects::allocate(&storage)?;
    objects.git(&candidate, &["add", "--force", "--all", "--", "."])?;
    objects.git(
        &candidate,
        &[
            "-c",
            "user.name=HiMind Candidate Snapshot",
            "-c",
            "user.email=candidate@localhost",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Host-frozen scheduled candidate baseline",
        ],
    )?;
    objects.publish(&candidate)?;
    drop(objects);
    git(&candidate, &["cat-file", "-e", "HEAD^{commit}"])?;
    let receipt = CandidateReceipt {
        schema_version: "scheduled_candidate.v1".into(),
        occurrence_id: occurrence_id.into(),
        source_root: path_text(&source)?,
        source_head: head,
        source_manifest_sha256: digest(&serde_json::to_vec(&files)?),
        files,
        candidate_root: path_text(&candidate)?,
        baseline_head: git_text(&candidate, &["rev-parse", "HEAD"])?,
        git_config_sha256: digest(&fs::read(candidate.join(".git/config"))?),
        excluded: vec![
            "Git metadata".into(),
            "Git-ignored untracked files and build output".into(),
        ],
    };
    crate::store::atomic_file::atomic_write(&receipt_path, &serde_json::to_vec_pretty(&receipt)?)?;
    Ok(receipt)
}

/// Save a reviewable full replacement patch from immutable host copies. This
/// does not invoke project Git filters, text converters, hooks or test scripts.
pub(crate) fn write_result(binding: &super::authorization::Binding) -> Result<String> {
    use serde_json::json;
    verify_source_unchanged(binding)?;
    let candidate = Path::new(&binding.candidate_root);
    ordinary_chain(candidate)?;
    let allocation = candidate.parent().ok_or("候选目录缺少宿主存储")?;
    let receipt: CandidateReceipt =
        serde_json::from_slice(&fs::read(allocation.join("source-manifest.json"))?)?;
    if receipt.occurrence_id != binding.occurrence_id
        || receipt.source_manifest_sha256 != binding.source_manifest_sha256
        || Path::new(&receipt.candidate_root) != candidate
        || receipt.source_manifest_sha256 != digest(&serde_json::to_vec(&receipt.files)?)
    {
        return Err("代码候选结果与冻结源码身份不一致".into());
    }
    let patch_path = allocation.join("candidate.patch");
    let result_path = allocation.join("result.json");
    let _result_lock = crate::store::atomic_file::lock(&result_path)?;
    let authorization =
        super::authorization::authority_for_binding(binding, super::now_epoch().max(0) as u64)?;
    if let Some(existing) =
        existing_result_path(&allocation, binding, &receipt, Some(&authorization.policy))?
    {
        return path_text(&existing);
    }
    let native_evidence = if authorization.policy.is_native() {
        Some(native_result_evidence(binding, &authorization.policy)?)
    } else {
        None
    };
    // The verified source tree excludes host audit metadata such as the
    // checkpoint written during publication. Compare that same tree before
    // creating this supplemental archive, then use its frozen changed paths.
    if let Some(evidence) = &native_evidence {
        if crate::worktree_identity::prepared_worktree_tree_digest(
            candidate,
            &scheduled_storage_root(),
        )? != evidence["tree_digest"]
            .as_str()
            .ok_or("native tree identity missing")?
        {
            return Err("原生候选已偏离独立复核冻结的源码树，保留正式结果且不归档新改动".into());
        }
    }
    let current = source_manifest(candidate)?;
    let paths = receipt
        .files
        .iter()
        .chain(&current)
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    let mut patch = String::new();
    let mut changes = Vec::new();
    for path in paths {
        if let Some(evidence) = &native_evidence {
            let changed = evidence["changed_paths"]
                .as_array()
                .ok_or("native frozen changed paths missing")?;
            if !changed
                .iter()
                .any(|value| value.as_str() == Some(path.as_str()))
            {
                continue;
            }
        }
        let before = receipt
            .files
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.sha256.as_ref());
        let after = current
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.sha256.as_ref());
        if before == after {
            continue;
        }
        if !crate::mission::schedule_authorization::path_in_scope(
            &path,
            &authorization.policy.write_paths,
        ) {
            return Err(format!("候选改动超出已批准交付范围：{path}").into());
        }
        let relative = safe_relative(&path)?;
        let original = allocation.join("baseline-source").join(relative);
        ordinary_chain(&original)?;
        let old = if let Some(expected) = before {
            let bytes = fs::read(&original)?;
            if digest(&bytes) != *expected {
                return Err("候选原始源码快照已变化".into());
            }
            bytes
        } else {
            vec![]
        };
        let updated = candidate.join(relative);
        ordinary_chain(&updated)?;
        let new = if let Some(expected) = after {
            let bytes = fs::read(&updated)?;
            if digest(&bytes) != *expected {
                return Err("生成差异时候选发生变化".into());
            }
            bytes
        } else {
            vec![]
        };
        patch.push_str(&format!(
            "diff --git a/{path} b/{path}\n--- {}\n+++ {}\n",
            if before.is_some() {
                format!("a/{path}")
            } else {
                "/dev/null".into()
            },
            if after.is_some() {
                format!("b/{path}")
            } else {
                "/dev/null".into()
            }
        ));
        match (std::str::from_utf8(&old), std::str::from_utf8(&new)) {
            (Ok(old), Ok(new)) if !old.contains('\0') && !new.contains('\0') => {
                let old_lines = old.split_inclusive('\n').collect::<Vec<_>>();
                let new_lines = new.split_inclusive('\n').collect::<Vec<_>>();
                let old_start = if old_lines.is_empty() { 0 } else { 1 };
                let new_start = if new_lines.is_empty() { 0 } else { 1 };
                patch.push_str(&format!(
                    "@@ -{old_start},{} +{new_start},{} @@\n",
                    old_lines.len(),
                    new_lines.len()
                ));
                for (prefix, lines) in [('-', old_lines), ('+', new_lines)] {
                    for line in lines {
                        patch.push(prefix);
                        patch.push_str(line);
                        if !line.ends_with('\n') {
                            patch.push_str("\n\\ No newline at end of file\n");
                        }
                    }
                }
            }
            _ => patch.push_str(
                "Binary files differ; inspect the candidate file and SHA-256 manifest.\n",
            ),
        }
        changes.push(json!({"path":path,"before_sha256":before,"after_sha256":after}));
    }
    // This is a supplemental candidate artifact. The Mission completion event
    // and its canonical result remain the only successful-delivery authority.
    let mut result = json!({
        "schema_version":"scheduled_candidate_result.v1","occurrence_id":binding.occurrence_id,"mission_id":binding.mission_id,
        "authorization":binding.authorization,"source_manifest_sha256":receipt.source_manifest_sha256,
        "source_root":receipt.source_root,"candidate_root":receipt.candidate_root,"changes":changes,
        "patch_path":path_text(&patch_path)?,"patch_sha256":digest(patch.as_bytes()),
        "delivery":"candidate_review","applied_to_source":false,"project_scripts_executed":false,
        "checks":["host.diff-check.v1","read-only-review.v1"]
    });
    if let Some(evidence) = native_evidence {
        result["schema_version"] = json!("scheduled_candidate_result.v2");
        result
            .as_object_mut()
            .unwrap()
            .remove("project_scripts_executed");
        result["native"] = serde_json::to_value(&authorization.policy.native)?;
        result["checks"] = serde_json::to_value(&authorization.policy.checks)?;
        result["required_checks"] = serde_json::to_value(authorization.policy.required_checks())?;
        result["execution_evidence"] = evidence;
    }
    crate::store::atomic_file::atomic_write(&patch_path, patch.as_bytes())?;
    crate::store::atomic_file::atomic_write(&result_path, &serde_json::to_vec_pretty(&result)?)?;
    path_text(&result_path)
}

fn native_result_evidence(
    binding: &super::authorization::Binding,
    policy: &crate::mission::schedule_authorization::CandidatePolicy,
) -> Result<serde_json::Value> {
    let store = crate::mission::MissionStore::open_default()?;
    let mission = store.get(&binding.mission_id)?;
    if !policy.is_native()
        || mission.status != crate::mission::MissionStatus::Completed
        || mission.plan_sha256 != binding.plan_sha256
        || mission.workspace.root != binding.candidate_root
        || !mission.handoff.as_ref().is_some_and(|handoff| {
            handoff.source_client == "scheduler-candidate"
                && handoff.source_reference == binding.occurrence_id
        })
    {
        return Err("原生候选结果缺少同一已完成 Mission 的冻结身份".into());
    }
    let proposal = store
        .proposed_plan(&binding.mission_id)?
        .ok_or("原生候选结果缺少已批准计划")?;
    policy.validate_plan(&mission, &proposal)?;
    let prepared = store
        .scheduled_completion_preparation(&binding.mission_id)?
        .ok_or("原生候选结果缺少最终复核事务冻结的 completion 证据")?;
    crate::mission::completion::validate_preparation(&mission, &prepared)?;
    let mut commands = policy.required_checks().to_vec();
    commands.sort();
    commands.dedup();
    if prepared["checkpoint"]["tests"] != serde_json::to_value(commands)? {
        return Err("原生候选冻结的功能检查与已批准合同不一致".into());
    }
    Ok(serde_json::json!({
        "source":"scheduled_completion_prepared",
        "preparation_sha256":crate::mission::schedule_authorization::sha256(&prepared)?,
        "plan_sha256":mission.plan_sha256,
        "checkpoint_id":prepared["checkpoint"]["checkpoint_id"],
        "tree_digest":prepared["checkpoint"]["tree_digest"],
        "changed_paths":prepared["checkpoint"]["artifacts"][0]["changed_paths"],
        "checks":prepared["result"]["checks"],
        "evidence_refs":prepared["result"]["evidence_refs"],
    }))
}

fn existing_result_path(
    allocation: &Path,
    binding: &super::authorization::Binding,
    receipt: &CandidateReceipt,
    expected_policy: Option<&crate::mission::schedule_authorization::CandidatePolicy>,
) -> Result<Option<PathBuf>> {
    let patch_path = allocation.join("candidate.patch");
    let result_path = allocation.join("result.json");
    ordinary_chain(&patch_path)?;
    ordinary_chain(&result_path)?;
    let patch_metadata = match fs::symlink_metadata(&patch_path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let result_metadata = match fs::symlink_metadata(&result_path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    match (patch_metadata, result_metadata) {
        (None, None) => return Ok(None),
        (Some(_), None) | (None, Some(_)) => {
            return Err("定时代码候选结果不完整，保留现状并等待人工检查".into())
        }
        (Some(patch_metadata), Some(result_metadata)) => {
            if !patch_metadata.is_file() || !result_metadata.is_file() {
                return Err("定时代码候选结果路径不是普通文件，已停止覆盖".into());
            }
        }
    }

    let patch = fs::read(&patch_path)?;
    let result: serde_json::Value = serde_json::from_slice(&fs::read(&result_path)?)?;
    let patch_sha256 = digest(&patch);
    let native = result["schema_version"] == "scheduled_candidate_result.v2";
    if expected_policy.is_some_and(|policy| policy.is_native() != native)
        || (!native && result["schema_version"] != "scheduled_candidate_result.v1")
        || result["occurrence_id"] != binding.occurrence_id
        || result["mission_id"] != binding.mission_id
        || result["authorization"] != serde_json::to_value(&binding.authorization)?
        || result["source_manifest_sha256"] != receipt.source_manifest_sha256
        || result["source_root"] != receipt.source_root
        || result["candidate_root"] != receipt.candidate_root
        || result["patch_path"] != path_text(&patch_path)?
        || result["patch_sha256"] != patch_sha256
        || result["delivery"] != "candidate_review"
        || result["applied_to_source"] != false
        || (!native && result["project_scripts_executed"] != false)
    {
        return Err("已保存的定时代码候选结果身份或 patch 哈希不匹配，已停止覆盖".into());
    }
    if native {
        let authorization =
            super::authorization::authority_for_binding(binding, super::now_epoch().max(0) as u64)?;
        if !authorization.policy.is_native()
            || result["native"] != serde_json::to_value(&authorization.policy.native)?
            || result["checks"] != serde_json::to_value(&authorization.policy.checks)?
            || result["required_checks"]
                != serde_json::to_value(authorization.policy.required_checks())?
            || result["execution_evidence"]
                != native_result_evidence(binding, &authorization.policy)?
            || result.get("project_scripts_executed").is_some()
        {
            return Err("已保存原生候选结果与真实 completion 或已批准运行合同不一致".into());
        }
    }
    Ok(Some(result_path))
}

pub(crate) fn verify_source_unchanged(binding: &super::authorization::Binding) -> Result<()> {
    let candidate = Path::new(&binding.candidate_root);
    ordinary_chain(candidate)?;
    let allocation = candidate.parent().ok_or("候选目录缺少宿主存储")?;
    ordinary_chain(allocation)?;
    let receipt: CandidateReceipt =
        serde_json::from_slice(&fs::read(allocation.join("source-manifest.json"))?)?;
    if receipt.occurrence_id != binding.occurrence_id
        || receipt.candidate_root != binding.candidate_root
        || receipt.source_manifest_sha256 != binding.source_manifest_sha256
        || receipt.source_manifest_sha256 != digest(&serde_json::to_vec(&receipt.files)?)
    {
        return Err("代码候选源码收据不匹配".into());
    }
    let source = Path::new(&receipt.source_root);
    ordinary_chain(source)?;
    if source_manifest(source)? != receipt.files
        || git_text(source, &["rev-parse", "HEAD"])? != receipt.source_head
    {
        return Err("运行期间原工作区源码已变化，已保留代码候选并等待人工核对".into());
    }
    Ok(())
}

pub(crate) fn run_diff_check(
    candidate_root: &Path,
    timeout: std::time::Duration,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<crate::mission::HostCheck> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    if timeout.is_zero() || cancel()? {
        return Err("候选差异检查已取消或总时限已用完，未启动 Git".into());
    }
    let started = Instant::now();
    ordinary_chain(candidate_root)?;
    let candidate = candidate_root.canonicalize()?;
    let allocation = candidate.parent().ok_or("候选目录缺少宿主存储")?;
    ordinary_chain(allocation)?;
    let receipt: CandidateReceipt =
        serde_json::from_slice(&fs::read(allocation.join("source-manifest.json"))?)?;
    if Path::new(&receipt.candidate_root).canonicalize()? != candidate
        || receipt.source_manifest_sha256 != digest(&serde_json::to_vec(&receipt.files)?)
    {
        return Err("固定差异检查的候选身份不匹配".into());
    }
    let metadata = candidate.join(".git");
    ordinary_chain(&metadata)?;
    ordinary_chain(&metadata.join("config"))?;
    if !metadata.is_dir()
        || digest(&fs::read(metadata.join("config"))?) != receipt.git_config_sha256
        || metadata.join("objects/info/alternates").exists()
    {
        return Err("候选 Git 配置或对象库已变化，固定差异检查已停止".into());
    }
    let common = PathBuf::from(git_text(&candidate, &["rev-parse", "--git-common-dir"])?);
    let common = if common.is_absolute() {
        common
    } else {
        candidate.join(common)
    };
    if common.canonicalize()? != metadata.canonicalize()?
        || git_text(&candidate, &["rev-parse", "HEAD"])? != receipt.baseline_head
    {
        return Err("固定差异检查只能访问独立候选的原始 Git 元数据".into());
    }
    let mut command = git_command(
        &candidate,
        &[
            "-c",
            "diff.external=",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--check",
            "HEAD",
            "--",
        ],
    )?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let remaining = timeout
        .min(Duration::from_secs(30))
        .saturating_sub(started.elapsed());
    if remaining.is_zero() || cancel()? {
        return Err("候选差异检查已取消或总时限已用完，未启动 Git".into());
    }
    let (mut child, _tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)?;
    let stdout = child
        .stdout
        .take()
        .map(crate::runtime::process::capture_output);
    let stderr = child
        .stderr
        .take()
        .map(crate::runtime::process::capture_output);
    let status = crate::runtime::process::wait_for_child_until_with_cancel(
        &mut child,
        remaining,
        "固定候选差异检查",
        &mut || cancel(),
    )?;
    let output = format!(
        "{}\n{}",
        crate::runtime::process::join_output(stdout),
        crate::runtime::process::join_output(stderr)
    );
    Ok(crate::mission::HostCheck {
        command: crate::mission::schedule_authorization::DIFF_CHECK.into(),
        exit_code: status.code().unwrap_or(-1),
        output_sha256: digest(output.as_bytes()),
        test_summary: "仅候选差异格式检查；项目脚本未执行".into(),
        elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        error: if status.success() {
            String::new()
        } else {
            "候选差异格式检查失败".into()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("scheduled-candidate-{}", rand::random::<u64>()));
        let source = root.join("源码 workspace");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join(".gitignore"), "target/\n").unwrap();
        fs::write(source.join("tracked.txt"), "baseline").unwrap();
        git(&source, &["init", "--quiet"]).unwrap();
        git(&source, &["add", "--all"]).unwrap();
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "--quiet",
                "-m",
                "baseline",
            ],
        )
        .unwrap();
        (source, root.join("host-storage"))
    }

    #[test]
    fn dirty_source_is_frozen_without_touching_original_or_ignored_output() {
        let (source, storage) = fixture();
        fs::write(source.join("tracked.txt"), "user dirty edit").unwrap();
        fs::write(source.join("new.txt"), "untracked source").unwrap();
        fs::create_dir(source.join("target")).unwrap();
        fs::write(source.join("target/build.bin"), "ignored output").unwrap();
        let before = git(&source, &["status", "--porcelain=v1", "-z"]).unwrap();
        let source_head = git_text(&source, &["rev-parse", "HEAD"]).unwrap();
        let receipt = prepare(&source, &storage, "occurrence-a").unwrap();
        let candidate = Path::new(&receipt.candidate_root);
        assert_eq!(
            fs::read_to_string(candidate.join("tracked.txt")).unwrap(),
            "user dirty edit"
        );
        assert_eq!(
            fs::read_to_string(candidate.join("new.txt")).unwrap(),
            "untracked source"
        );
        assert!(!candidate.join("target").exists());
        fs::write(candidate.join("tracked.txt"), "generated candidate").unwrap();
        assert_eq!(prepare(&source, &storage, "occurrence-a").unwrap(), receipt);
        assert_eq!(
            fs::read_to_string(candidate.join("tracked.txt")).unwrap(),
            "generated candidate"
        );
        assert_eq!(
            git(&source, &["status", "--porcelain=v1", "-z"]).unwrap(),
            before
        );
        assert_eq!(
            git_text(&source, &["rev-parse", "HEAD"]).unwrap(),
            source_head
        );
        assert_eq!(
            fs::read_to_string(source.join("tracked.txt")).unwrap(),
            "user dirty edit"
        );
        assert_eq!(
            fs::read_to_string(source.join("target/build.bin")).unwrap(),
            "ignored output"
        );
    }

    #[test]
    fn deletion_and_interrupted_allocation_never_recreate_source_files() {
        let (source, storage) = fixture();
        fs::remove_file(source.join("tracked.txt")).unwrap();
        let receipt = prepare(&source, &storage, "deletion").unwrap();
        assert!(!source.join("tracked.txt").exists());
        assert!(!Path::new(&receipt.candidate_root)
            .join("tracked.txt")
            .exists());
        assert_eq!(
            receipt
                .files
                .iter()
                .find(|file| file.path == "tracked.txt")
                .unwrap()
                .sha256,
            None
        );
        fs::create_dir_all(storage.join(digest(b"interrupted"))).unwrap();
        assert!(prepare(&source, &storage, "interrupted").is_err());
        assert!(prepare(&source, &source.join("nested-storage"), "overlap").is_err());
    }

    #[test]
    fn unsafe_selectors_and_forged_receipt_are_rejected() {
        for selector in [
            "../escape",
            ".git/config",
            "src/../../escape",
            "src\\escape",
            "/absolute",
            "",
        ] {
            assert!(safe_relative(selector).is_err());
        }
        let (source, storage) = fixture();
        let receipt = prepare(&source, &storage, "forgery").unwrap();
        let path = Path::new(&receipt.candidate_root)
            .parent()
            .unwrap()
            .join("source-manifest.json");
        let mut changed = receipt;
        changed.files.clear();
        fs::write(path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(prepare(&source, &storage, "forgery").is_err());
    }

    #[test]
    fn mission_diff_freezes_git_bytes_and_rejects_out_of_scope_or_tampered_artifact() {
        let (source, storage) = fixture();
        fs::write(source.join("tracked.txt"), "user's dirty baseline\n").unwrap();
        let receipt = prepare(&source, &storage, "mission-diff").unwrap();
        let candidate = Path::new(&receipt.candidate_root);
        fs::write(candidate.join("tracked.txt"), "task delivery\n").unwrap();
        fs::write(candidate.join("binary.bin"), b"\0binary contents").unwrap();
        let tree = crate::worktree_identity::worktree_tree_digest(candidate).unwrap();
        assert!(
            freeze_mission_diff(&receipt, &storage, &tree, |_| Err("not approved".into())).is_err()
        );
        let saved = freeze_mission_diff(&receipt, &storage, &tree, |paths| {
            assert_eq!(
                paths,
                &["binary.bin".to_string(), "tracked.txt".to_string()]
            );
            Ok(())
        })
        .unwrap();
        let bytes = fs::read(&saved.uri).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("GIT binary patch"));
        assert!(String::from_utf8_lossy(&bytes).contains("-user's dirty baseline\n+task delivery"));
        assert_eq!(
            fs::read_to_string(source.join("tracked.txt")).unwrap(),
            "user's dirty baseline\n"
        );
        let replay = freeze_mission_diff(&receipt, &storage, &tree, |_| Ok(())).unwrap();
        assert_eq!(saved.uri, replay.uri);
        assert_eq!(saved.sha256, replay.sha256);
        validate_mission_diff(
            &storage,
            &receipt.occurrence_id,
            &saved.uri,
            &saved.sha256,
            saved.size_bytes,
        )
        .unwrap();
        let mut changed = bytes;
        changed[0] ^= 1;
        fs::write(&saved.uri, changed).unwrap();
        assert!(validate_mission_diff(
            &storage,
            &receipt.occurrence_id,
            &saved.uri,
            &saved.sha256,
            saved.size_bytes
        )
        .is_err());
        assert!(freeze_mission_diff(&receipt, &storage, &tree, |_| Ok(())).is_err());
    }

    fn result_binding(receipt: &CandidateReceipt) -> crate::scheduler::authorization::Binding {
        crate::scheduler::authorization::Binding {
            continuation_id: String::new(),
            occurrence_id: receipt.occurrence_id.clone(),
            schedule_id: "schedule-a".into(),
            authorization: crate::mission::schedule_authorization::AuthorizationRef {
                id: "authorization-a".into(),
                revision: 2,
                policy_sha256: "a".repeat(64),
            },
            candidate_root: receipt.candidate_root.clone(),
            source_manifest_sha256: receipt.source_manifest_sha256.clone(),
            mission_id: "mission-a".into(),
            plan_sha256: "b".repeat(64),
            phase: "candidate_ready".into(),
            error: String::new(),
            planning_started_at: None,
            deadline_at: Some(1),
        }
    }

    fn write_existing_result(
        allocation: &Path,
        binding: &crate::scheduler::authorization::Binding,
        receipt: &CandidateReceipt,
        patch: &[u8],
    ) -> Vec<u8> {
        use serde_json::json;
        let patch_path = allocation.join("candidate.patch");
        fs::write(&patch_path, patch).unwrap();
        let result = json!({
            "schema_version": "scheduled_candidate_result.v1",
            "occurrence_id": binding.occurrence_id,
            "mission_id": binding.mission_id,
            "authorization": binding.authorization,
            "source_manifest_sha256": receipt.source_manifest_sha256,
            "source_root": receipt.source_root,
            "candidate_root": receipt.candidate_root,
            "patch_path": path_text(&patch_path).unwrap(),
            "patch_sha256": digest(patch),
            "delivery": "candidate_review",
            "applied_to_source": false,
            "project_scripts_executed": false
        });
        let bytes = serde_json::to_vec_pretty(&result).unwrap();
        fs::write(allocation.join("result.json"), &bytes).unwrap();
        bytes
    }

    #[test]
    fn persisted_result_is_reused_only_when_identity_and_patch_match() {
        let (source, storage) = fixture();
        let receipt = prepare(&source, &storage, "result-replay").unwrap();
        let allocation = Path::new(&receipt.candidate_root).parent().unwrap();
        let binding = result_binding(&receipt);
        let patch = b"candidate patch\n";
        let result_bytes = write_existing_result(allocation, &binding, &receipt, patch);
        let patch_bytes = fs::read(allocation.join("candidate.patch")).unwrap();

        assert_eq!(
            existing_result_path(allocation, &binding, &receipt, None).unwrap(),
            Some(allocation.join("result.json"))
        );
        assert_eq!(
            fs::read(allocation.join("result.json")).unwrap(),
            result_bytes
        );
        assert_eq!(
            fs::read(allocation.join("candidate.patch")).unwrap(),
            patch_bytes
        );

        let result_path = allocation.join("result.json");
        let mut changed: serde_json::Value = serde_json::from_slice(&result_bytes).unwrap();
        changed["mission_id"] = serde_json::json!("other-mission");
        fs::write(&result_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let mismatched = fs::read(&result_path).unwrap();
        assert!(existing_result_path(allocation, &binding, &receipt, None).is_err());
        assert_eq!(fs::read(&result_path).unwrap(), mismatched);
        assert_eq!(
            fs::read(allocation.join("candidate.patch")).unwrap(),
            patch_bytes
        );

        fs::write(&result_path, &result_bytes).unwrap();
        fs::write(allocation.join("candidate.patch"), b"changed patch\n").unwrap();
        let changed_patch = fs::read(allocation.join("candidate.patch")).unwrap();
        assert!(existing_result_path(allocation, &binding, &receipt, None).is_err());
        assert_eq!(fs::read(&result_path).unwrap(), result_bytes);
        assert_eq!(
            fs::read(allocation.join("candidate.patch")).unwrap(),
            changed_patch
        );
    }

    #[test]
    fn partial_persisted_result_is_preserved_and_rejected() {
        let (source, storage) = fixture();
        let receipt = prepare(&source, &storage, "result-partial").unwrap();
        let allocation = Path::new(&receipt.candidate_root).parent().unwrap();
        let binding = result_binding(&receipt);
        let patch_path = allocation.join("candidate.patch");
        fs::write(&patch_path, b"partial patch\n").unwrap();

        assert!(existing_result_path(allocation, &binding, &receipt, None).is_err());
        assert_eq!(fs::read(&patch_path).unwrap(), b"partial patch\n");
        assert!(!allocation.join("result.json").exists());
    }

    #[test]
    fn prepared_checkpoint_tree_uses_short_store_and_preserves_candidate_index() {
        let (source, storage) = fixture();
        let needed =
            234usize.saturating_sub(storage.as_os_str().len() + 1 + 64 + 1 + "workspace".len());
        let storage = storage.join("s".repeat(needed.max(1)));
        let receipt = prepare(&source, &storage, "long-checkpoint").unwrap();
        let candidate = Path::new(&receipt.candidate_root);
        let original_index = fs::read(candidate.join(".git/index")).unwrap();
        fs::write(candidate.join("tracked.txt"), "changed checkpoint bytes\n").unwrap();
        fs::write(candidate.join("image.bin"), [0u8, 255, 1, 2]).unwrap();

        let tree =
            crate::worktree_identity::prepared_worktree_tree_digest(candidate, &storage).unwrap();
        let replay =
            crate::worktree_identity::prepared_worktree_tree_digest(candidate, &storage).unwrap();
        assert_eq!(tree, replay);
        assert_eq!(
            fs::read(candidate.join(".git/index")).unwrap(),
            original_index
        );
        assert_eq!(
            git_text(candidate, &["rev-parse", "HEAD"]).unwrap(),
            receipt.baseline_head
        );
        assert!(!candidate.join(".git/objects/info/alternates").exists());
        checkpoint_git_text(candidate, &["cat-file", "-e", &format!("{tree}^{{tree}}")]).unwrap();
        let diff = checkpoint_git_text(
            candidate,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                "--full-index",
                "HEAD",
                &tree,
                "--",
            ],
        )
        .unwrap();
        assert!(diff.contains("GIT binary patch"));
        assert!(diff.contains("+changed checkpoint bytes"));
        assert!(!fs::read_dir(&storage).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("o-")));
    }

    #[test]
    fn object_publication_replays_identical_bytes_and_refuses_collisions() {
        let (_, storage) = fixture();
        fs::create_dir_all(&storage).unwrap();
        let objects = SnapshotObjects::allocate(&storage).unwrap();
        fs::create_dir(objects.0.join("ab")).unwrap();
        let suffix = "c".repeat(38);
        let source = objects.0.join("ab").join(&suffix);
        fs::write(&source, b"immutable staged object").unwrap();
        let candidate = storage.join("synthetic-candidate");
        fs::create_dir_all(candidate.join(".git/objects")).unwrap();

        objects.publish(&candidate).unwrap();
        objects.publish(&candidate).unwrap();
        let target = candidate.join(".git/objects/ab").join(&suffix);
        assert_eq!(fs::read(&target).unwrap(), b"immutable staged object");
        fs::write(&source, b"collision bytes").unwrap();
        assert!(objects.publish(&candidate).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"immutable staged object");
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn long_candidate_paths_keep_git_objects_and_checks_available() {
        let (source, storage) = fixture();
        // The process cwd stays in Windows' supported range, while real source
        // files and Git objects exceed MAX_PATH. A >260 cwd is a separate OS
        // limitation, not something core.longpaths can fix.
        let needed =
            210usize.saturating_sub(storage.as_os_str().len() + 1 + 64 + 1 + "workspace".len());
        let storage = storage.join("s".repeat(needed.max(1)));
        let relative = PathBuf::from("nested-source-".repeat(5)).join("code-with-long-name.txt");
        fs::create_dir_all(source.join(relative.parent().unwrap())).unwrap();
        fs::write(source.join(&relative), "long source file\n").unwrap();
        let receipt = prepare(&source, &storage, "long-path").unwrap();
        let candidate = Path::new(&receipt.candidate_root);
        assert!(candidate.to_string_lossy().len() < 248);
        assert!(
            candidate
                .join(".git/objects/00")
                .join("0".repeat(38))
                .to_string_lossy()
                .len()
                > 260
        );
        assert!(candidate.join(&relative).to_string_lossy().len() > 260);
        assert_eq!(
            fs::read_to_string(candidate.join(relative)).unwrap(),
            "long source file\n"
        );
        assert_eq!(prepare(&source, &storage, "long-path").unwrap(), receipt);
        assert!(!candidate.join(".git/objects/info/alternates").exists());
        let object_files = fs::read_dir(candidate.join(".git/objects"))
            .unwrap()
            .flat_map(|folder| fs::read_dir(folder.unwrap().path()).unwrap())
            .map(|item| item.unwrap().path())
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        assert!(object_files
            .iter()
            .any(|path| path.to_string_lossy().len() > 260));
        assert!(!fs::read_dir(&storage).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("o-")));
        assert_eq!(
            run_diff_check(candidate, std::time::Duration::from_secs(30), &|| Ok(false))
                .unwrap()
                .exit_code,
            0
        );
    }

    #[test]
    fn diff_check_honors_zero_budget_and_cancellation_before_and_during_spawn() {
        assert!(
            run_diff_check(Path::new("unavailable"), std::time::Duration::ZERO, &|| Ok(
                false
            ))
            .unwrap_err()
            .to_string()
            .contains("未启动 Git")
        );
        assert!(run_diff_check(
            Path::new("unavailable"),
            std::time::Duration::from_secs(30),
            &|| Ok(true)
        )
        .unwrap_err()
        .to_string()
        .contains("未启动 Git"));
        let (source, storage) = fixture();
        let receipt = prepare(&source, &storage, "cancel-check").unwrap();
        let calls = std::cell::Cell::new(0);
        let result = run_diff_check(
            Path::new(&receipt.candidate_root),
            std::time::Duration::from_secs(30),
            &|| {
                calls.set(calls.get() + 1);
                Ok(calls.get() >= 3)
            },
        );
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("execution was canceled"));
        assert_eq!(calls.get(), 3);
    }

    #[cfg(windows)]
    #[test]
    fn host_paths_use_local_drive_syntax_without_accepting_device_or_unc_roots() {
        assert_eq!(
            path_text(Path::new(r"\\?\C:\candidate\workspace")).unwrap(),
            "C:/candidate/workspace"
        );
        for unsafe_root in [
            r"\\?\UNC\server\share",
            r"\\server\share",
            r"\\.\pipe\candidate",
            r"\\?\C:\candidate\..\outside",
            r"C:relative",
        ] {
            assert!(path_text(Path::new(unsafe_root)).is_err(), "{unsafe_root}");
        }
    }
}
