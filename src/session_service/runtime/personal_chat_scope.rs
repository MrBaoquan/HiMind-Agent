//! Canonical, reparse-free scratch directories for personal ChatOnly sessions.
use crate::store::local_runs::LocalRunLedger;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const ROOT_INVALID: &str = "PERSONAL_CHAT_SCRATCH_ROOT_INVALID";
const NOT_EMPTY: &str = "PERSONAL_CHAT_SCRATCH_NOT_EMPTY";

pub(crate) fn ensure_directory(
    parent: &Path,
    name: impl AsRef<Path>,
    error: &'static str,
) -> Result<PathBuf, String> {
    let path = parent.join(name);
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(&path).map_err(|_| error)?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(error.into());
    }
    Ok(path)
}

pub(crate) fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// Validate or create only the scratch root beneath the local-run ledger root.
/// No workspace registry or user-controlled path participates in this choice.
pub(crate) fn validate_scratch_root(ledger: &LocalRunLedger) -> Result<PathBuf, String> {
    let ledger_root = ledger
        .path()
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or(ROOT_INVALID)?;
    validate_scratch_root_at(ledger_root)
}

pub(crate) fn validate_scratch_root_at(ledger_root: &Path) -> Result<PathBuf, String> {
    validate_directory_chain(ledger_root)?;
    let canonical_root = fs::canonicalize(ledger_root).map_err(|_| ROOT_INVALID)?;
    let scratch_root = ensure_directory(&canonical_root, "conversation-scratch", ROOT_INVALID)?;
    let canonical_scratch = fs::canonicalize(&scratch_root).map_err(|_| ROOT_INVALID)?;
    if canonical_scratch != scratch_root {
        return Err(ROOT_INVALID.into());
    }
    Ok(canonical_scratch)
}

fn validate_directory_chain(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(ROOT_INVALID.into());
    }
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    for ancestor in ancestors {
        let metadata = fs::symlink_metadata(ancestor).map_err(|_| ROOT_INVALID)?;
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return Err(ROOT_INVALID.into());
        }
    }
    Ok(())
}

/// Prepare the one ledger-derived session directory and reject pre-existing
/// content so a ChatOnly provider never inherits user files from its cwd.
pub(crate) fn prepare_scratch(
    ledger: &LocalRunLedger,
    managed_session_id: &str,
) -> Result<PathBuf, String> {
    let expected = ledger
        .personal_chat_runtime_cwd(managed_session_id)
        .map_err(|_| ROOT_INVALID)?;
    let name = expected.file_name().ok_or(ROOT_INVALID)?;
    let root = validate_scratch_root(ledger)?;
    let scratch = prepare_scratch_directory(&root, name)?;
    let resolved = fs::canonicalize(&expected).map_err(|_| ROOT_INVALID)?;
    if resolved != scratch {
        return Err(ROOT_INVALID.into());
    }
    Ok(resolved)
}

/// Read-only validation for an already-created ChatOnly scratch directory.
/// Unlike creation validation, this never recreates a missing path; it checks
/// the full ledger-root ancestor chain and rejects reparse-point substitution.
pub(crate) fn validate_existing_scratch(
    ledger: &LocalRunLedger,
    managed_session_id: &str,
) -> Result<PathBuf, String> {
    let ledger_root = ledger
        .path()
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or(ROOT_INVALID)?;
    validate_directory_chain(ledger_root)?;
    let canonical_ledger_root = fs::canonicalize(ledger_root).map_err(|_| ROOT_INVALID)?;
    let expected_root = canonical_ledger_root.join("conversation-scratch");
    let scratch_root_meta = fs::symlink_metadata(&expected_root).map_err(|_| ROOT_INVALID)?;
    if !scratch_root_meta.is_dir() || is_reparse_point(&scratch_root_meta) {
        return Err(ROOT_INVALID.into());
    }
    let canonical_scratch_root = fs::canonicalize(&expected_root).map_err(|_| ROOT_INVALID)?;
    if canonical_scratch_root != expected_root {
        return Err(ROOT_INVALID.into());
    }
    let expected_session = ledger
        .personal_chat_runtime_cwd(managed_session_id)
        .map_err(|_| ROOT_INVALID)?;
    let session_meta = fs::symlink_metadata(&expected_session).map_err(|_| ROOT_INVALID)?;
    if !session_meta.is_dir() || is_reparse_point(&session_meta) {
        return Err(ROOT_INVALID.into());
    }
    let canonical_session = fs::canonicalize(&expected_session).map_err(|_| ROOT_INVALID)?;
    let session_name = expected_session.file_name().ok_or(ROOT_INVALID)?;
    if canonical_session != canonical_scratch_root.join(session_name) {
        return Err(ROOT_INVALID.into());
    }
    Ok(canonical_session)
}

pub(crate) fn prepare_scratch_directory(
    root: &Path,
    name: impl AsRef<Path>,
) -> Result<PathBuf, String> {
    let name = name.as_ref();
    if !matches!(
        name.components().next(),
        Some(std::path::Component::Normal(_))
    ) || name.components().count() != 1
    {
        return Err(ROOT_INVALID.into());
    }
    let scratch = ensure_directory(root, name, ROOT_INVALID)?;
    let resolved = fs::canonicalize(&scratch).map_err(|_| ROOT_INVALID)?;
    if resolved != scratch {
        return Err(ROOT_INVALID.into());
    }
    let mut entries = fs::read_dir(&resolved).map_err(|_| ROOT_INVALID)?;
    if entries.next().is_some() {
        return Err(NOT_EMPTY.into());
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const SESSION: &str = "managed:30000000-0000-4000-8000-000000000003";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-personal-chat-scope-{:016x}",
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn ledger(&self) -> LocalRunLedger {
            LocalRunLedger::new(self.0.join("local-runs.sqlite3"))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scratch_is_ledger_derived_canonical_and_empty() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let scratch = prepare_scratch(&ledger, SESSION).unwrap();
        assert_eq!(
            scratch,
            fs::canonicalize(ledger.personal_chat_runtime_cwd(SESSION).unwrap()).unwrap()
        );
        assert!(scratch.is_dir());
        assert!(fs::read_dir(&scratch).unwrap().next().is_none());

        fs::write(scratch.join("unexpected.txt"), b"user data").unwrap();
        assert_eq!(prepare_scratch(&ledger, SESSION), Err(NOT_EMPTY.into()));
    }

    #[test]
    fn existing_scratch_validation_is_read_only_for_missing_session_directory() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let scratch = prepare_scratch(&ledger, SESSION).unwrap();
        assert_eq!(
            validate_existing_scratch(&ledger, SESSION).unwrap(),
            scratch
        );

        fs::remove_dir(&scratch).unwrap();
        assert_eq!(
            validate_existing_scratch(&ledger, SESSION),
            Err(ROOT_INVALID.into())
        );
        assert!(
            !scratch.exists(),
            "validation must not recreate a missing leaf"
        );
    }

    #[test]
    fn scratch_root_that_is_not_a_directory_is_rejected() {
        let fixture = Fixture::new();
        fs::write(fixture.0.join("conversation-scratch"), b"occupied").unwrap();
        assert_eq!(
            validate_scratch_root(&fixture.ledger()),
            Err(ROOT_INVALID.into())
        );
    }

    #[test]
    fn ledger_root_reparse_alias_is_rejected() {
        let fixture = Fixture::new();
        let target = fixture.0.join("ledger-target");
        let alias = fixture.0.join("ledger-alias");
        fs::create_dir(&target).unwrap();
        create_directory_link(&target, &alias);
        let result = validate_scratch_root_at(&alias);
        remove_directory_link(&alias);

        assert_eq!(result, Err(ROOT_INVALID.into()));
    }

    #[test]
    fn session_scratch_reparse_alias_is_rejected() {
        let fixture = Fixture::new();
        let root = fixture.0.join("conversation-scratch");
        let target = fixture.0.join("outside-session");
        let alias = root.join("session");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&target).unwrap();
        create_directory_link(&target, &alias);
        let result = prepare_scratch_directory(&root, "session");
        remove_directory_link(&alias);

        assert_eq!(result, Err(ROOT_INVALID.into()));
    }

    #[cfg(unix)]
    fn create_directory_link(target: &Path, alias: &Path) {
        std::os::unix::fs::symlink(target, alias).unwrap();
    }

    #[cfg(unix)]
    fn remove_directory_link(alias: &Path) {
        fs::remove_file(alias).unwrap();
    }

    #[cfg(windows)]
    fn create_directory_link(target: &Path, alias: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(alias)
            .arg(target)
            .output()
            .expect("create test junction");
        assert!(
            output.status.success(),
            "junction creation failed: {output:?}"
        );
    }

    #[cfg(windows)]
    fn remove_directory_link(alias: &Path) {
        fs::remove_dir(alias).unwrap();
    }
}
