//! Read-only physical pins for candidate files used by Mission review paths.

use super::sparse_edits::{self, WorkspaceBytes};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::OpenOptionsExt,
    io::AsRawHandle,
};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Storage::FileSystem::{
    FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
};

const PATH: &str = "CODEX_SPARSE_CANDIDATE_PATH_REJECTED";
const IDENTITY: &str = "CODEX_SPARSE_CANDIDATE_IDENTITY_CHANGED";
const BYTES: &str = "CODEX_SPARSE_CANDIDATE_BYTES_INVALID";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct FileIdentity {
    volume: u64,
    id: [u8; 16],
    created: [u32; 2],
}

struct Pin {
    handle: File,
    identity: FileIdentity,
    path: PathBuf,
}

pub(super) struct PinnedCandidate {
    directories: BTreeMap<PathBuf, Pin>,
    files: BTreeMap<String, Pin>,
    sha256: String,
}

impl PinnedCandidate {
    pub(super) fn open<'a>(
        candidate: &Path,
        source: &Path,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, Box<dyn Error>> {
        let (mut pinned, names) = candidate_layout(candidate, source, paths)?;
        let candidate_id = pinned.directories.get(candidate).ok_or(PATH)?.identity;
        let mut unique = BTreeSet::new();
        for path in names {
            let selected = candidate.join(path.replace('/', "\\"));
            let pin = open_pin(&selected, false)?;
            if pin.identity.volume != candidate_id.volume || !unique.insert(pin.identity) {
                return Err(PATH.into());
            }
            pinned.files.insert(path, pin);
        }
        pinned.sha256 = scope_digest(&pinned.directories, &pinned.files)?;
        Ok(pinned)
    }

    pub(super) fn digest(&self) -> &str {
        &self.sha256
    }

    pub(super) fn current_bytes(&mut self) -> Result<WorkspaceBytes, Box<dyn Error>> {
        self.verify_pins()?;
        let mut result = WorkspaceBytes::new();
        let mut total = 0usize;
        for (name, pin) in &mut self.files {
            pin.handle.seek(SeekFrom::Start(0))?;
            let mut bytes = Vec::new();
            (&mut pin.handle)
                .take((sparse_edits::MAX_FILE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            total += bytes.len();
            if bytes.len() > sparse_edits::MAX_FILE_BYTES || total > sparse_edits::MAX_SOURCE_BYTES
            {
                return Err(BYTES.into());
            }
            result.insert(name.clone(), bytes);
        }
        self.verify_pins()?;
        Ok(result)
    }

    fn verify_pins(&self) -> Result<(), Box<dyn Error>> {
        for pin in self.directories.values() {
            if inspect(&pin.handle, true)? != pin.identity {
                return Err(IDENTITY.into());
            }
        }
        for pin in self.files.values() {
            if inspect(&pin.handle, false)? != pin.identity {
                return Err(IDENTITY.into());
            }
        }
        Ok(())
    }
}

fn candidate_layout<'a>(
    candidate: &Path,
    source: &Path,
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<(PinnedCandidate, Vec<String>), Box<dyn Error>> {
    let mut names = BTreeMap::new();
    for path in paths {
        if names.len() == sparse_edits::MAX_FILES
            || !sparse_edits::valid_path(path)
            || names
                .insert(path.to_ascii_lowercase(), path.to_owned())
                .is_some()
        {
            return Err(PATH.into());
        }
    }
    if names.is_empty() || !literal_disk_path(candidate) || !literal_disk_path(source) {
        return Err(PATH.into());
    }
    let mut directories = BTreeMap::new();
    pin_chain(&mut directories, candidate)?;
    pin_chain(&mut directories, source)?;
    let candidate_id = directories.get(candidate).ok_or(PATH)?.identity;
    let source_id = directories.get(source).ok_or(PATH)?.identity;
    if candidate
        .ancestors()
        .any(|path| directories[path].identity == source_id)
        || source
            .ancestors()
            .any(|path| directories[path].identity == candidate_id)
    {
        return Err(PATH.into());
    }
    super::validate_roots(candidate, source)?;
    let staging = candidate.join(".git");
    pin_chain(&mut directories, &staging)?;
    let names = names.into_values().collect::<Vec<_>>();
    for path in &names {
        let selected = candidate.join(path.replace('/', "\\"));
        pin_chain(&mut directories, selected.parent().ok_or(PATH)?)?;
    }
    Ok((
        PinnedCandidate {
            directories,
            files: BTreeMap::new(),
            sha256: String::new(),
        },
        names,
    ))
}

fn scope_digest(
    directories: &BTreeMap<PathBuf, Pin>,
    files: &BTreeMap<String, Pin>,
) -> Result<String, Box<dyn Error>> {
    let canonical = directories
        .values()
        .map(|pin| (&pin.path, pin.identity))
        .collect::<BTreeMap<_, _>>();
    let files = files
        .iter()
        .map(|(name, pin)| (name, pin.identity))
        .collect::<Vec<_>>();
    let buffer = serde_json::to_vec(&("himind.mission.pinned_scope.v2", canonical, files))?;
    Ok(format!("{:x}", Sha256::digest(buffer)))
}

fn disk_component(path: &Path) -> Option<u8> {
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(letter.to_ascii_uppercase())
            }
            _ => None,
        },
        _ => None,
    }
}

fn literal_disk_path(path: &Path) -> bool {
    path.is_absolute()
        && disk_component(path).is_some()
        && path.components().all(|piece| match piece {
            Component::Normal(name) => name.to_str().is_some_and(|name| {
                !name.ends_with(['.', ' '])
                    && !name.contains([':', '<', '>', '"', '|', '?', '*'])
                    && !name.chars().any(char::is_control)
            }),
            Component::Prefix(_) | Component::RootDir => true,
            _ => false,
        })
}

fn same_spelling(left: &Path, right: &Path) -> bool {
    disk_component(left) == disk_component(right)
        && left.components().skip(1).eq(right.components().skip(1))
}

fn pin_chain(pins: &mut BTreeMap<PathBuf, Pin>, leaf: &Path) -> Result<(), Box<dyn Error>> {
    let ancestors = leaf.ancestors().collect::<Vec<_>>();
    for &path in ancestors.iter().rev() {
        if !pins.contains_key(path) {
            let pin = open_pin(path, true)?;
            pins.insert(path.to_owned(), pin);
        }
    }
    Ok(())
}

fn open_pin(path: &Path, directory: bool) -> Result<Pin, Box<dyn Error>> {
    let mut open = OpenOptions::new();
    open.share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    if directory {
        open.access_mode(FILE_READ_ATTRIBUTES);
    } else {
        open.access_mode(FILE_GENERIC_READ);
    }
    checked_pin(open.open(path)?, path, directory)
}

fn checked_pin(handle: File, path: &Path, directory: bool) -> Result<Pin, Box<dyn Error>> {
    let identity = inspect(&handle, directory)?;
    let mut name = vec![0u16; 32768];
    // SAFETY: the owned handle is live and the buffer is sized in UTF-16 units.
    let count = unsafe {
        GetFinalPathNameByHandleW(
            handle.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            0,
        )
    } as usize;
    if count == 0 || count >= name.len() {
        return Err(PATH.into());
    }
    let actual = PathBuf::from(OsString::from_wide(&name[..count]));
    if !same_spelling(path, &actual) {
        return Err(PATH.into());
    }
    Ok(Pin {
        handle,
        identity,
        path: actual,
    })
}

fn inspect(handle: &File, directory: bool) -> Result<FileIdentity, Box<dyn Error>> {
    let mut basic: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let mut physical: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: both output buffers have the extent and layout requested here.
    let (basic_ok, id_ok) = unsafe {
        (
            GetFileInformationByHandle(handle.as_raw_handle(), &mut basic),
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FileIdInfo,
                (&mut physical as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            ),
        )
    };
    if basic_ok == 0
        || id_ok == 0
        || basic.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (basic.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && basic.nNumberOfLinks != 1)
        || physical.FileId.Identifier == [0; 16]
    {
        return Err(PATH.into());
    }
    Ok(FileIdentity {
        volume: physical.VolumeSerialNumber,
        id: physical.FileId.Identifier,
        created: [
            basic.ftCreationTime.dwHighDateTime,
            basic.ftCreationTime.dwLowDateTime,
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir(self.0.join("junction"));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn readonly_pins_reject_links_aliases_and_concurrent_writers() {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "readonly-candidate-pins-{:016x}",
            rand::random::<u64>()
        )));
        let candidate = fixture.0.join("candidate");
        let source = fixture.0.join("original source");
        fs::create_dir_all(candidate.join(".git/objects")).unwrap();
        fs::write(candidate.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(candidate.join("a.rs"), b"original\n").unwrap();
        fs::write(source.join("a.rs"), b"original\n").unwrap();

        let mut pinned = PinnedCandidate::open(&candidate, &source, ["a.rs"]).unwrap();
        let second_reader = PinnedCandidate::open(&candidate, &source, ["a.rs"]).unwrap();
        assert_eq!(pinned.digest(), second_reader.digest());
        assert_eq!(pinned.current_bytes().unwrap()["a.rs"], b"original\n");
        assert!(fs::write(candidate.join("a.rs"), b"external write").is_err());
        assert!(fs::rename(candidate.join("a.rs"), candidate.join("original.rs")).is_err());
        drop(second_reader);
        drop(pinned);

        assert!(PinnedCandidate::open(&candidate, &candidate, ["a.rs"]).is_err());
        assert!(PinnedCandidate::open(&candidate, &source, ["A.rs"]).is_err());
        assert!(PinnedCandidate::open(&candidate, &source, ["a.rs:stream"]).is_err());
        fs::hard_link(source.join("a.rs"), candidate.join("alias.rs")).unwrap();
        assert!(PinnedCandidate::open(&candidate, &source, ["alias.rs"]).is_err());
        let junction = fixture.0.join("junction");
        let result = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&candidate)
            .output()
            .unwrap();
        assert!(result.status.success(), "junction fixture: {result:?}");
        assert!(PinnedCandidate::open(&junction, &source, ["a.rs"]).is_err());
        assert_eq!(fs::read(candidate.join("a.rs")).unwrap(), b"original\n");
        assert_eq!(fs::read(source.join("a.rs")).unwrap(), b"original\n");
    }
}
