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
        command.current_dir(repository).args(args);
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
}
