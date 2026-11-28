//! Effective filesystem revisions for immutable, bounded route snapshots.
//! Policy and health are deliberately applied after this static cache.
use super::GatewayBinding;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const CAPACITY: usize = 4;
const RETENTION: Duration = Duration::from_secs(300);
const MAX_ROUTES: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_BINDING_REVISION_BYTES: u64 = 4 * 1024 * 1024;
const UNAVAILABLE: &str = "AI 路由配置不可读，请检查后重试。";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision([u8; 32]);

impl std::fmt::Debug for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("route-revision:<opaque>")
    }
}

fn frame(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

struct Proof {
    revision: Option<Revision>,
    // Keep native handles only while sampling/checking a cache hit. Release
    // before the authoritative reader: Windows atomic recovery needs to write.
    _files: Vec<File>,
}

impl Proof {
    fn capture(
        namespace: &[u8],
        paths: &[PathBuf],
        binding_paths: &[PathBuf],
    ) -> Result<Self, String> {
        let mut hash = Sha256::new();
        frame(&mut hash, b"route-snapshot-v1");
        frame(&mut hash, namespace);
        let mut files = Vec::new();
        let mut supported = true;
        for (path, binding) in paths
            .iter()
            .map(|path| (path, false))
            .chain(binding_paths.iter().map(|path| (path, true)))
        {
            let path = std::path::absolute(path).map_err(|_| UNAVAILABLE)?;
            frame(&mut hash, path.as_os_str().as_encoded_bytes());
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
                options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
            }
            let file = match options.open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    match fs::symlink_metadata(&path) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            frame(&mut hash, b"missing");
                            continue;
                        }
                        _ => return Err(UNAVAILABLE.into()),
                    }
                }
                Err(_) => return Err(UNAVAILABLE.into()),
            };
            let metadata = file.metadata().map_err(|_| UNAVAILABLE)?;
            if !metadata.is_file() {
                return Err(UNAVAILABLE.into());
            }
            frame(&mut hash, b"present");
            frame(&mut hash, &metadata.len().to_le_bytes());
            supported &= native_revision(&file, &metadata, &mut hash);
            if binding {
                // A same-size in-place binding rewrite can reuse a filesystem
                // stamp. Include the sealed file bytes in the cache identity.
                if metadata.len() > MAX_BINDING_REVISION_BYTES {
                    return Err(UNAVAILABLE.into());
                }
                let mut bytes = Vec::new();
                (&file)
                    .take(MAX_BINDING_REVISION_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| UNAVAILABLE)?;
                if bytes.len() as u64 != metadata.len() {
                    return Err(UNAVAILABLE.into());
                }
                frame(&mut hash, &bytes);
            }
            files.push(file);
        }
        Ok(Self {
            revision: supported.then(|| Revision(hash.finalize().into())),
            _files: files,
        })
    }
}

#[cfg(windows)]
fn native_revision(file: &File, _metadata: &fs::Metadata, hash: &mut Sha256) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
    };
    let mut basic = std::mem::MaybeUninit::<FILE_BASIC_INFO>::uninit();
    let mut identity = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: File owns the live handle; both output buffers have exact API sizes.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileBasicInfo,
            basic.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle() as _,
                FileIdInfo,
                identity.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            ) != 0
    };
    if !ok {
        return false;
    }
    // SAFETY: both calls succeeded and initialized their complete outputs.
    let (basic, identity) = unsafe { (basic.assume_init(), identity.assume_init()) };
    frame(hash, &identity.VolumeSerialNumber.to_le_bytes());
    frame(hash, &identity.FileId.Identifier);
    for value in [basic.CreationTime, basic.LastWriteTime, basic.ChangeTime] {
        frame(hash, &value.to_le_bytes());
    }
    frame(hash, &basic.FileAttributes.to_le_bytes());
    true
}

#[cfg(unix)]
fn native_revision(_file: &File, metadata: &fs::Metadata, hash: &mut Sha256) -> bool {
    use std::os::unix::fs::MetadataExt;
    for value in [
        metadata.dev(),
        metadata.ino(),
        metadata.mode() as u64,
        metadata.uid() as u64,
        metadata.gid() as u64,
    ] {
        frame(hash, &value.to_le_bytes());
    }
    for value in [
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ] {
        frame(hash, &value.to_le_bytes());
    }
    true
}

#[cfg(not(any(windows, unix)))]
fn native_revision(_file: &File, _metadata: &fs::Metadata, _hash: &mut Sha256) -> bool {
    false
}

struct Entry {
    revision: Revision,
    routes: Arc<Vec<GatewayBinding>>,
    last_used: Instant,
}

struct Cache {
    entries: Vec<Entry>,
}

impl Cache {
    fn get_at(&mut self, revision: Revision, now: Instant) -> Option<Arc<Vec<GatewayBinding>>> {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.last_used) < RETENTION);
        self.entries
            .iter_mut()
            .find(|entry| entry.revision == revision)
            .map(|entry| {
                entry.last_used = now;
                Arc::clone(&entry.routes)
            })
    }

    fn publish_at(&mut self, revision: Revision, routes: Arc<Vec<GatewayBinding>>, now: Instant) {
        if self.get_at(revision, now).is_some() {
            return;
        }
        if self.entries.len() >= CAPACITY {
            let index = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| index)
                .expect("full cache");
            self.entries.swap_remove(index);
        }
        self.entries.push(Entry {
            revision,
            routes,
            last_used: now,
        });
    }
}

struct Snapshots {
    cache: Mutex<Cache>,
}

fn retained_bytes(routes: &Vec<GatewayBinding>) -> usize {
    routes.iter().fold(
        routes
            .capacity()
            .saturating_mul(std::mem::size_of::<GatewayBinding>()),
        |size, b| {
            let strings = [
                &b.id,
                &b.client,
                &b.service,
                &b.profile_id,
                &b.entry_protocol,
                &b.exposed_model,
                &b.default_model,
                &b.upstream_model,
                &b.protocol,
                &b.base_url,
                &b.api_key,
                &b.token,
            ];
            strings.into_iter().chain(b.models.iter()).fold(
                size.saturating_add(
                    b.models
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>()),
                ),
                |size, s| size.saturating_add(s.capacity()),
            )
        },
    )
}

impl Snapshots {
    fn new() -> Self {
        Self {
            cache: Mutex::new(Cache {
                entries: Vec::new(),
            }),
        }
    }

    #[cfg(test)]
    fn resolve(
        &self,
        namespace: &[u8],
        paths: &[PathBuf],
        mut build: impl FnMut() -> Result<Vec<GatewayBinding>, String>,
    ) -> Result<Vec<GatewayBinding>, String> {
        self.resolve_checked(namespace, paths, &[], || {
            build().map(|routes| (routes, true))
        })
    }

    fn resolve_checked(
        &self,
        namespace: &[u8],
        paths: &[PathBuf],
        binding_paths: &[PathBuf],
        mut build: impl FnMut() -> Result<(Vec<GatewayBinding>, bool), String>,
    ) -> Result<Vec<GatewayBinding>, String> {
        // One lease covers proof -> build -> publication. Reentrant when the
        // caller also applies policy under the same control-plane lease.
        let _registry = crate::store::ai_registry::lock().map_err(|_| UNAVAILABLE)?;
        for _ in 0..2 {
            // Uncertain auxiliary metadata must not reject an otherwise valid
            // primary. Re-enter the authoritative readers, never the old cache.
            let before = match Proof::capture(namespace, paths, binding_paths) {
                Ok(proof) => proof,
                Err(_) => return build().map(|(routes, _)| routes),
            };
            let before_revision = before.revision;
            if let Some(revision) = before_revision {
                let cached = match self.cache.lock() {
                    Ok(mut cache) => cache.get_at(revision, Instant::now()),
                    Err(poisoned) => {
                        drop(poisoned);
                        None
                    }
                };
                if let Some(routes) = cached {
                    return Ok(routes.as_ref().clone());
                }
            }
            // The registry lease still serializes cooperating writers. Native
            // before/after stamps detect out-of-band changes across the build.
            drop(before);
            let (routes, complete) = build()?;
            let after = match Proof::capture(namespace, paths, binding_paths) {
                Ok(proof) => proof,
                Err(_) => return Ok(routes),
            };
            if before_revision != after.revision {
                continue;
            }
            if let Some(revision) = after.revision.filter(|_| {
                complete && routes.len() <= MAX_ROUTES && retained_bytes(&routes) <= MAX_BYTES
            }) {
                let routes = Arc::new(routes);
                if let Ok(mut cache) = self.cache.lock() {
                    cache.publish_at(revision, Arc::clone(&routes), Instant::now());
                }
                return Ok(routes.as_ref().clone());
            }
            return Ok(routes);
        }
        Err("AI 路由配置正在变化，请重试。".into())
    }
}

static SNAPSHOTS: OnceLock<Snapshots> = OnceLock::new();

/// Include backup and recovery inputs: a missing primary must re-enter the
/// existing recovery/error rules, never look like an unchanged empty store.
pub(crate) fn source_paths(primary: PathBuf) -> Vec<PathBuf> {
    vec![
        primary.clone(),
        crate::store::atomic_file::backup_path(&primary),
        primary.with_extension("recovery.json"),
    ]
}

pub(crate) fn resolve(
    namespace: &[u8],
    paths: &[PathBuf],
    build: impl FnMut() -> Result<(Vec<GatewayBinding>, bool), String>,
) -> Result<Vec<GatewayBinding>, String> {
    resolve_with_bindings(namespace, paths, &[], build)
}

pub(crate) fn resolve_with_bindings(
    namespace: &[u8],
    paths: &[PathBuf],
    binding_paths: &[PathBuf],
    build: impl FnMut() -> Result<(Vec<GatewayBinding>, bool), String>,
) -> Result<Vec<GatewayBinding>, String> {
    SNAPSHOTS
        .get_or_init(Snapshots::new)
        .resolve_checked(namespace, paths, binding_paths, build)
}

#[cfg(test)]
#[path = "route_snapshot_tests.rs"]
mod tests;
