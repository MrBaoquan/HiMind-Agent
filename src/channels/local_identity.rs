//! Local identity for personal channels. The desktop host supplies its resolved data root.

use crate::store::{atomic_file, credentials};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

// Top-level JSON files enter the portable configuration backup. The sealed
// installation identity stays in the local data root.
const RECORD_NAME: &str = "personal-channel-identity.sealed";
const RECORD_VERSION: u8 = 1;
const PURPOSE: &str = "himind.personal-channel.local-identity";
const MAX_RECORD_BYTES: usize = 16 * 1024;
const MAX_PLAINTEXT_BYTES: usize = 1024;
const INVALID: &str = "LOCAL_CHANNEL_IDENTITY_INVALID";
const UNAVAILABLE: &str = "LOCAL_CHANNEL_IDENTITY_UNAVAILABLE";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalChannelIdentity {
    pub installation_id: String,
    pub local_principal_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    protected_identity: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SealedIdentity {
    purpose: String,
    version: u8,
    installation_id: String,
    local_principal_id: String,
}

/// Read the existing identity for status and other read-only host operations.
pub(crate) fn load(agent_home: &Path) -> Result<Option<LocalChannelIdentity>, String> {
    match resolved_home(agent_home)? {
        Some(home) => read_identity(&home.join(RECORD_NAME)),
        None => Ok(None),
    }
}

/// Establish the identity during user-initiated setup and reuse it thereafter.
pub(crate) fn get_or_create(agent_home: &Path) -> Result<LocalChannelIdentity, String> {
    if !cfg!(windows) {
        return Err("LOCAL_CHANNEL_IDENTITY_UNSUPPORTED".into());
    }
    let home = match resolved_home(agent_home)? {
        Some(home) => home,
        None => {
            fs::create_dir_all(agent_home).map_err(|_| UNAVAILABLE)?;
            resolved_home(agent_home)?.ok_or(UNAVAILABLE)?
        }
    };
    let path = home.join(RECORD_NAME);
    if let Some(identity) = read_identity(&path)? {
        return Ok(identity);
    }

    regular_file_exists(&atomic_file::lock_path(&path))?;
    let _lock = atomic_file::lock(&path).map_err(|_| UNAVAILABLE)?;
    if let Some(identity) = read_identity(&path)? {
        return Ok(identity);
    }

    let (mut installation, mut principal) = ([0u8; 16], [0u8; 16]);
    let mut rng = OsRng;
    rng.try_fill_bytes(&mut installation)
        .map_err(|_| UNAVAILABLE)?;
    rng.try_fill_bytes(&mut principal)
        .map_err(|_| UNAVAILABLE)?;
    let identity = LocalChannelIdentity {
        installation_id: format!("installation-{:032x}", u128::from_be_bytes(installation)),
        local_principal_id: format!("local-principal-{:032x}", u128::from_be_bytes(principal)),
    };
    let plaintext = serde_json::to_string(&SealedIdentity {
        purpose: PURPOSE.into(),
        version: RECORD_VERSION,
        installation_id: identity.installation_id.clone(),
        local_principal_id: identity.local_principal_id.clone(),
    })
    .map_err(|_| UNAVAILABLE)?;
    let protected_identity =
        credentials::protect_secret_for_current_user(&plaintext).map_err(|_| UNAVAILABLE)?;
    let sealed = serde_json::to_vec(&Record {
        version: RECORD_VERSION,
        protected_identity,
    })
    .map_err(|_| UNAVAILABLE)?;
    atomic_file::write_without_backup(&path, &sealed).map_err(|_| UNAVAILABLE)?;
    Ok(identity)
}

fn resolved_home(path: &Path) -> Result<Option<PathBuf>, String> {
    if !path.is_absolute() || path.components().any(|entry| entry == Component::ParentDir) {
        return Err(INVALID.into());
    }
    match fs::canonicalize(path) {
        Ok(home) => {
            if fs::metadata(&home).map_err(|_| UNAVAILABLE)?.is_dir() {
                Ok(Some(home))
            } else {
                Err(INVALID.into())
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

fn regular_file_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => Ok(true),
        Ok(_) => Err(INVALID.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn read_identity(path: &Path) -> Result<Option<LocalChannelIdentity>, String> {
    if !regular_file_exists(path)? {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| UNAVAILABLE)?
        .take((MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(INVALID.into());
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if record.version != RECORD_VERSION
        || !credentials::protected_secret_is_current(&record.protected_identity)
        || !record
            .protected_identity
            .bytes()
            .all(|byte| byte.is_ascii_graphic())
    {
        return Err(INVALID.into());
    }
    let plaintext = credentials::unprotect_secret_for_current_user(&record.protected_identity)
        .map_err(|_| INVALID)?;
    if plaintext.len() > MAX_PLAINTEXT_BYTES {
        return Err(INVALID.into());
    }
    let identity: SealedIdentity = serde_json::from_str(&plaintext).map_err(|_| INVALID)?;
    if identity.purpose != PURPOSE
        || identity.version != RECORD_VERSION
        || !valid_id(&identity.installation_id, "installation-")
        || !valid_id(&identity.local_principal_id, "local-principal-")
    {
        return Err(INVALID.into());
    }
    Ok(Some(LocalChannelIdentity {
        installation_id: identity.installation_id,
        local_principal_id: identity.local_principal_id,
    }))
}

fn valid_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "himind-local-channel-identity-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn record(&self) -> PathBuf {
            self.0.join(RECORD_NAME)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let path = self.record();
            let _ = fs::remove_file(atomic_file::lock_path(&path));
            let _ = fs::remove_file(path);
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn status_is_read_only_and_setup_persists_one_sealed_pair() {
        let fixture = Fixture::new();
        let absent = fixture.0.join("absent-data-root");
        assert_eq!(load(&absent).unwrap(), None);
        assert!(!absent.exists());
        assert_eq!(load(&fixture.0).unwrap(), None);
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);

        let first = get_or_create(&fixture.0).unwrap();
        let sealed = fs::read_to_string(fixture.record()).unwrap();
        assert!(sealed.contains(credentials::DPAPI_PREFIX));
        assert!(!sealed.contains(&first.installation_id));
        assert!(!sealed.contains(&first.local_principal_id));
        assert_eq!(load(&fixture.0).unwrap(), Some(first.clone()));
        assert_eq!(get_or_create(&fixture.0).unwrap(), first);
        assert_eq!(fs::read_to_string(fixture.record()).unwrap(), sealed);
    }

    #[test]
    fn concurrent_begin_calls_get_the_same_pair() {
        let fixture = Fixture::new();
        let other = Fixture::new();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| get_or_create(&fixture.0).unwrap());
            let second = scope.spawn(|| get_or_create(&fixture.0).unwrap());
            let first = first.join().unwrap();
            assert_eq!(first, second.join().unwrap());
            assert_ne!(
                first.installation_id,
                get_or_create(&other.0).unwrap().installation_id
            );
        });
    }

    #[test]
    fn corrupt_oversized_or_undecryptable_records_do_not_rotate_identity() {
        let fixture = Fixture::new();
        let cases = [
            b"{partial".to_vec(),
            br#"{"version":1,"protected_identity":"dpapi:v1:YWJj"}"#.to_vec(),
            vec![b' '; MAX_RECORD_BYTES + 1],
        ];
        for bytes in cases {
            fs::write(fixture.record(), &bytes).unwrap();
            assert_eq!(load(&fixture.0), Err(INVALID.into()));
            assert_eq!(get_or_create(&fixture.0), Err(INVALID.into()));
            assert_eq!(fs::read(fixture.record()).unwrap(), bytes);
            assert!(!atomic_file::lock_path(&fixture.record()).exists());
        }
    }

    #[test]
    fn a_valid_dpapi_blob_for_another_purpose_is_not_an_identity() {
        let fixture = Fixture::new();
        let first = get_or_create(&fixture.0).unwrap();
        let plaintext = serde_json::to_string(&SealedIdentity {
            purpose: "himind.other-purpose".into(),
            version: RECORD_VERSION,
            installation_id: first.installation_id,
            local_principal_id: first.local_principal_id,
        })
        .unwrap();
        let wrong_record = serde_json::to_vec(&Record {
            version: RECORD_VERSION,
            protected_identity: credentials::protect_secret_for_current_user(&plaintext).unwrap(),
        })
        .unwrap();
        fs::write(fixture.record(), &wrong_record).unwrap();
        assert_eq!(get_or_create(&fixture.0), Err(INVALID.into()));
        assert_eq!(fs::read(fixture.record()).unwrap(), wrong_record);
    }
}
