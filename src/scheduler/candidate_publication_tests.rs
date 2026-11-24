use super::*;

#[test]
fn publication_retries_only_transient_sqlite_busy_or_locked() {
    for code in [rusqlite::ffi::SQLITE_BUSY, rusqlite::ffi::SQLITE_LOCKED] {
        let error = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        assert!(retry_publication(Box::new(error)).is::<RetryCandidatePublication>());
    }
    for code in [
        rusqlite::ffi::SQLITE_CONSTRAINT,
        rusqlite::ffi::SQLITE_CORRUPT,
        rusqlite::ffi::SQLITE_READONLY,
    ] {
        let error = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        let mapped = retry_publication(Box::new(error));
        assert!(!mapped.is::<RetryCandidatePublication>());
        assert!(mapped.is::<rusqlite::Error>());
    }
}

#[test]
fn publication_preserves_permanent_conflict_and_io_failure() {
    let conflict: Box<dyn Error> = "scheduled candidate result conflict".into();
    let mapped = retry_publication(conflict);
    assert!(!mapped.is::<RetryCandidatePublication>());
    assert_eq!(mapped.to_string(), "scheduled candidate result conflict");
    let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "fixture denied");
    let mapped = retry_publication(Box::new(io));
    assert!(!mapped.is::<RetryCandidatePublication>());
    assert!(mapped.is::<std::io::Error>());
}
