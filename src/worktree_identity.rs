use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;

const AGENT_LOCAL_EXCLUDES: [&str; 3] = [
    ":(exclude).himind/checkpoints/**",
    ":(exclude).himind/handoffs/**",
    ":(exclude).himind/artifacts/**",
];

pub(crate) fn status_arguments() -> Vec<&'static str> {
    let mut arguments = vec![
        "status",
        "--porcelain=v1",
        "--untracked-files=all",
        "--",
        ".",
    ];
    arguments.extend(AGENT_LOCAL_EXCLUDES);
    arguments
}

pub(crate) fn worktree_tree_digest(repository: &Path) -> Result<String, Box<dyn Error>> {
    worktree_tree_digest_with(|args| {
        let mut command = crate::runtime::process::hidden_command("git");
        // 深层工作区（构建临时目录、嵌套工程）会让 .git/objects 的完整路径超过
        // MAX_PATH。不开 core.longpaths 时 Git 无法读取这些对象，
        // read-tree/write-tree 会直接失败；这与仓库其它 Git 入口保持一致。
        command
            .current_dir(repository)
            .args(["-c", "core.longpaths=true"])
            .args(args);
        Ok(command)
    })
}

pub(crate) fn prepared_worktree_tree_digest(
    repository: &Path,
    storage: &Path,
) -> Result<String, Box<dyn Error>> {
    // The candidate's long object names remain readable, but Git for Windows
    // may not create new loose objects there. Stage under the existing short
    // host storage, then publish before returning the actual tree identity.
    let objects = crate::scheduler::candidate::SnapshotObjects::allocate(storage)?;
    let tree = worktree_tree_digest_with(|args| objects.checkpoint_command(repository, args))?;
    objects.publish(repository)?;
    drop(objects);
    crate::scheduler::candidate::checkpoint_git_text(
        repository,
        &["cat-file", "-e", &format!("{tree}^{{tree}}")],
    )?;
    Ok(tree)
}

fn worktree_tree_digest_with(
    command: impl Fn(&[&OsStr]) -> Result<std::process::Command, Box<dyn Error>>,
) -> Result<String, Box<dyn Error>> {
    let directory = std::env::temp_dir().join(format!("hi-idx-{:016x}", rand::random::<u64>()));
    fs::create_dir(&directory)?;
    let index = directory.join("index");
    let pathspec = directory.join("paths");
    let result = (|| {
        let git = |args: &[&OsStr]| -> Result<Vec<u8>, Box<dyn Error>> {
            let output = command(args)?.env("GIT_INDEX_FILE", &index).output()?;
            if !output.status.success() {
                return Err(format!(
                    "Git temporary index command failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )
                .into());
            }
            Ok(output.stdout)
        };
        git(&["read-tree", "HEAD"].map(OsStr::new))?;

        // Passing an exclusion pathspec directly to "git add ." can make Git
        // reject an ignored parent directory. Enumerate eligible paths first.
        let mut args = vec![
            "ls-files",
            "-z",
            "--modified",
            "--deleted",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ];
        args.extend(AGENT_LOCAL_EXCLUDES);
        let args = args.into_iter().map(OsStr::new).collect::<Vec<_>>();
        let paths = git(&args)?;
        if !paths.is_empty() {
            fs::write(&pathspec, paths)?;
            let mut from_file = OsString::from("--pathspec-from-file=");
            from_file.push(&pathspec);
            git(&[
                OsStr::new("--literal-pathspecs"),
                OsStr::new("add"),
                OsStr::new("-A"),
                &from_file,
                OsStr::new("--pathspec-file-nul"),
            ])?;
        }

        Ok(String::from_utf8(git(&[OsStr::new("write-tree")])?)?
            .trim()
            .to_owned())
    })();
    let _ = fs::remove_file(pathspec);
    let _ = fs::remove_file(index);
    let _ = fs::remove_file(directory.join("index.lock"));
    let _ = fs::remove_dir(directory);
    result
}

#[cfg(test)]
mod tests {
    use super::status_arguments;

    #[test]
    fn agent_audit_metadata_is_excluded_from_source_identity() {
        let status = status_arguments();
        for path in [
            ":(exclude).himind/checkpoints/**",
            ":(exclude).himind/handoffs/**",
            ":(exclude).himind/artifacts/**",
        ] {
            assert!(status.contains(&path));
        }
    }

    // Git for Windows cannot read loose objects whose full path exceeds
    // MAX_PATH unless core.longpaths is enabled. DevelopmentCheckpoint and the
    // Workflow candidate digest both run on user workspaces, so a deep
    // workspace must not break the tree identity.
    #[cfg(windows)]
    #[test]
    fn tree_digest_reads_objects_beyond_max_path() {
        use std::fs;
        use std::os::windows::ffi::OsStrExt;

        let base = std::env::temp_dir().join(format!(
            "himind-longpath-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let staging = base.join("staging");
        let mut root = base.join("deep");
        let mut index = 0;
        while root.as_os_str().encode_wide().count() < 215 {
            root.push(format!("n{index:02}-padding-padding"));
            index += 1;
        }
        assert!(
            root.as_os_str().encode_wide().count() < 250,
            "fixture directory must stay usable as the working directory"
        );
        // Seed loose objects at a short path. Some Git for Windows versions
        // cannot create those objects at the deep path even with core.longpaths.
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("tracked.txt"), "baseline\n").unwrap();
        let git = |args: &[&str]| {
            let output = crate::runtime::process::hidden_command("git")
                .current_dir(&staging)
                .args(["-c", "core.longpaths=true"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        git(&["add", "--all"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "--quiet",
            "-m",
            "baseline",
        ]);
        let tree = git(&["rev-parse", "HEAD^{tree}"]);
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::rename(&staging, &root).unwrap();
        let (prefix, suffix) = tree.split_at(2);
        let object = root.join(".git/objects").join(prefix).join(suffix);
        assert!(object.as_os_str().encode_wide().count() > 260);
        assert!(object.is_file());
        assert_eq!(super::worktree_tree_digest(&root).unwrap(), tree);
        let _ = fs::remove_dir_all(&base);
    }
}
