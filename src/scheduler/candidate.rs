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

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_command(root, args)?.output()?;
    if !output.status.success() {
        return Err(format!("代码候选 Git 操作失败：{}", args.first().unwrap_or(&"git")).into());
    }
    Ok(output.stdout)
}

/// Git for Windows can read long loose-object names with core.longpaths, but
/// object temp-file creation still fails when the final name crosses MAX_PATH.
/// During host snapshot creation only, write objects to a shorter sibling under
/// the same managed storage. Rust then publishes them into this candidate's own
/// .git; no alternate, config pointer or environment override survives.
struct SnapshotObjects(PathBuf);

impl SnapshotObjects {
    fn allocate(storage: &Path) -> Result<Self> {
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

    fn publish(&self, candidate: &Path) -> Result<()> {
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
            fs::create_dir_all(target.join(&name))?;
            for object in fs::read_dir(folder.path())? {
                let object = object?;
                let filename = object.file_name().to_string_lossy().into_owned();
                if !object.file_type()?.is_file()
                    || filename.len() != 38
                    || !filename.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err("候选 Git 对象内容不是独立 SHA-1 松散对象".into());
                }
                fs::copy(object.path(), target.join(&name).join(filename))?;
            }
        }
        Ok(())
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
    let authorization =
        super::authorization::active(&binding.authorization, super::now_epoch().max(0) as u64)?;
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
    let patch_path = allocation.join("candidate.patch");
    let result_path = allocation.join("result.json");
    let result_bytes = serde_json::to_vec_pretty(&json!({
            "schema_version":"scheduled_candidate_result.v1","occurrence_id":binding.occurrence_id,"mission_id":binding.mission_id,
            "authorization":binding.authorization,"source_manifest_sha256":receipt.source_manifest_sha256,
            "source_root":receipt.source_root,"candidate_root":receipt.candidate_root,"changes":changes,
            "patch_path":path_text(&patch_path)?,"patch_sha256":digest(patch.as_bytes()),
            "delivery":"candidate_review","applied_to_source":false,"project_scripts_executed":false,
            "checks":["host.diff-check.v1","read-only-review.v1"]
    }))?;
    ordinary_chain(&result_path)?;
    ordinary_chain(&patch_path)?;
    match fs::read(&result_path) {
        Ok(existing) => {
            if existing != result_bytes || fs::read(&patch_path)? != patch.as_bytes() {
                return Err("已有候选结果与当前交付内容不一致，已保留原件".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::store::atomic_file::atomic_write(&patch_path, patch.as_bytes())?;
            crate::store::atomic_file::atomic_write(&result_path, &result_bytes)?;
        }
        Err(error) => return Err(error.into()),
    }
    path_text(&result_path)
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
