//! Host-only Windows file application for approved sparse candidate edits.
//! The model supplies a recipe; the host pins paths and owns the write lease.

use super::sparse_edits::{self, DiskState, FrozenBatch, WorkspaceBytes};
use crate::store::local_runs::{
    mission_proposals::{
        FrozenSparseApplyPermit, MissionProposalBinding, MissionProposalObservation,
        MissionProposalReadback, RecoverySparseApplyPermit, SparseApplicationState,
    },
    LocalRunLedger,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::OpenOptionsExt,
    io::AsRawHandle,
};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileIdInfo, FileRenameInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SetFileInformationByHandle,
    SetFileTime, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES,
};

const PATH: &str = "CODEX_SPARSE_CANDIDATE_PATH_REJECTED";
const IDENTITY: &str = "CODEX_SPARSE_CANDIDATE_IDENTITY_CHANGED";
const BYTES: &str = "CODEX_SPARSE_CANDIDATE_BYTES_INVALID";
const JOURNAL: &str = "CODEX_SPARSE_APPLICATION_JOURNAL_INVALID";
const JOURNAL_CONTRACT: &str = "himind.mission.sparse_application_journal.v1";
const MAX_JOURNAL_BYTES: usize = 32 * 1024;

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
    staging: PathBuf,
    sha256: String,
    write_pins: bool,
}

/// Only a matching durable application and a live readback can construct this
/// value. It owns the handles so the checked files stay pinned through commit.
pub(crate) struct VerifiedSparseApplication {
    pins: PinnedCandidate,
    binding: MissionProposalBinding,
    observation: MissionProposalObservation,
    batch: FrozenBatch,
}

impl VerifiedSparseApplication {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }

    pub(crate) fn observation(&self) -> &MissionProposalObservation {
        &self.observation
    }

    pub(crate) fn batch(&self) -> &FrozenBatch {
        &self.batch
    }

    pub(crate) fn verify_pinned_target(&mut self, digest: &str) -> Result<(), Box<dyn Error>> {
        if self.pins.digest() != digest
            || self.batch.classify(&self.pins.current_bytes()?) != DiskState::Target
        {
            return Err(IDENTITY.into());
        }
        Ok(())
    }
}

/// A read-only decision. Acquiring a separate fresh recovery permit is required
/// before a held journal can make further physical progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ApplicationReadback {
    FrozenBeforeIntent,
    Applied,
    Hold,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Boundary {
    BeforeIntent,
    IntentCommitted,
    OriginalParked(usize),
    FileFlushed(usize),
    VerifiedBeforeCommit,
    Completed,
}

enum FreshApplyPermit<'a> {
    Live(FrozenSparseApplyPermit<'a>),
    Recovery(RecoverySparseApplyPermit<'a>),
}

impl FreshApplyPermit<'_> {
    fn binding(&self) -> &MissionProposalBinding {
        match self {
            Self::Live(permit) => permit.binding(),
            Self::Recovery(permit) => permit.binding(),
        }
    }

    fn write_once_journaled(
        self,
        base: &str,
        target: &str,
        batch: &FrozenBatch,
        journal: &str,
        apply: impl FnOnce(&dyn Fn() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        match self {
            Self::Live(permit) => permit.write_once_journaled(base, target, batch, journal, apply),
            Self::Recovery(permit) => {
                permit.write_once_journaled(base, target, batch, journal, apply)
            }
        }
    }
}

/// The complete plan is durable before the first rename. File positions are
/// recovered from exact physical identities, never from matching bytes alone.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ApplicationJournal {
    schema: String,
    binding_sha256: String,
    recipe_sha256: String,
    base_scope_sha256: String,
    target_scope_sha256: String,
    directories: BTreeMap<PathBuf, FileIdentity>,
    files: BTreeMap<String, JournalFile>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalFile {
    original: FileIdentity,
    target: FileIdentity,
    stage: Option<String>,
    backup: Option<String>,
}

impl ApplicationJournal {
    fn encode(&self) -> Result<String, Box<dyn Error>> {
        let encoded = serde_json::to_string(self)?;
        if encoded.len() > MAX_JOURNAL_BYTES {
            return Err(JOURNAL.into());
        }
        Ok(encoded)
    }

    fn decode(
        encoded: &str,
        binding: &MissionProposalBinding,
        batch: &FrozenBatch,
    ) -> Result<Self, Box<dyn Error>> {
        if encoded.len() > MAX_JOURNAL_BYTES {
            return Err(JOURNAL.into());
        }
        let saved: Self = serde_json::from_str(encoded).map_err(|_| JOURNAL)?;
        let recipe = batch.encode_receipt().ok_or(JOURNAL)?;
        if saved.encode()? != encoded
            || saved.schema != JOURNAL_CONTRACT
            || saved.binding_sha256 != digest(&serde_json::to_vec(binding)?)
            || saved.recipe_sha256 != digest(recipe.as_bytes())
            || binding.pinned_scope_sha256.as_deref() != Some(saved.base_scope_sha256.as_str())
            || saved.files.is_empty()
            || saved.files.len() > sparse_edits::MAX_FILES
        {
            return Err(JOURNAL.into());
        }
        let mut leaves = BTreeSet::new();
        for (name, file) in &saved.files {
            if !sparse_edits::valid_path(name) {
                return Err(JOURNAL.into());
            }
            match (&file.stage, &file.backup) {
                (None, None) if file.original == file.target => {}
                (Some(stage), Some(backup)) if file.original != file.target => {
                    let stem = stage.strip_suffix(".stage").ok_or(JOURNAL)?;
                    let hex = stem.strip_prefix("himind-sparse-").ok_or(JOURNAL)?;
                    if hex.len() != 64
                        || !hex
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                        || backup.strip_suffix(".backup") != Some(stem)
                        || !leaves.insert(stage)
                        || !leaves.insert(backup)
                    {
                        return Err(JOURNAL.into());
                    }
                }
                _ => return Err(JOURNAL.into()),
            }
        }
        Ok(saved)
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl PinnedCandidate {
    pub(super) fn open<'a>(
        candidate: &Path,
        source: &Path,
        paths: impl IntoIterator<Item = &'a str>,
        writable: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let (mut pinned, names) = candidate_layout(candidate, source, paths)?;
        let candidate_id = pinned.directories.get(candidate).ok_or(PATH)?.identity;
        let mut unique = BTreeSet::new();
        for path in names {
            let selected = candidate.join(path.replace('/', "\\"));
            let pin = open_pin(&selected, false, writable)?;
            if pin.identity.volume != candidate_id.volume || !unique.insert(pin.identity) {
                return Err(PATH.into());
            }
            pinned.files.insert(path, pin);
        }
        pinned.sha256 = scope_digest(&pinned.directories, &pinned.files, &BTreeMap::new())?;
        pinned.write_pins = writable;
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

    /// The host must supply a fresh Mission/candidate claim and workspace
    /// write-lease check. It must not derive that authority from model output.
    pub(super) fn apply(
        &mut self,
        permit: FrozenSparseApplyPermit<'_>,
        batch: &FrozenBatch,
        check_workspace_authority: impl FnMut(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        self.apply_observed(permit, batch, check_workspace_authority, |_| {})
    }

    fn apply_observed(
        &mut self,
        permit: FrozenSparseApplyPermit<'_>,
        batch: &FrozenBatch,
        check_workspace_authority: impl FnMut(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
        observe: impl FnMut(Boundary),
    ) -> Result<(), Box<dyn Error>> {
        self.apply_fresh(
            FreshApplyPermit::Live(permit),
            batch,
            check_workspace_authority,
            observe,
        )
    }

    fn apply_fresh(
        &mut self,
        permit: FreshApplyPermit<'_>,
        batch: &FrozenBatch,
        mut check_workspace_authority: impl FnMut(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
        mut observe: impl FnMut(Boundary),
    ) -> Result<(), Box<dyn Error>> {
        let binding = permit.binding().clone();
        if !self.write_pins || binding.pinned_scope_sha256.as_deref() != Some(self.digest()) {
            return Err(IDENTITY.into());
        }
        check_workspace_authority(&binding)?;
        let targets = batch
            .prepare_targets(&self.current_bytes()?)
            .map_err(|_| BYTES)?;
        let mut staged = targets
            .into_iter()
            .map(|(name, bytes)| {
                let key = serde_json::to_vec(&(
                    &binding.run_id,
                    &binding.step_id,
                    binding.attempt,
                    &name,
                    self.digest(),
                    rand::random::<u128>(),
                ))?;
                let stem = format!("himind-sparse-{:x}", Sha256::digest(key));
                let destination = self.files.get(&name).ok_or(PATH)?.path.clone();
                StagedFile::create(&self.staging, name, destination, &stem, &bytes)
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let replacements = staged
            .iter()
            .map(|file| Ok((file.name.as_str(), file.pin.as_ref().ok_or(PATH)?.identity)))
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
        let target_digest = scope_digest(&self.directories, &self.files, &replacements)?;
        let base_digest = self.sha256.clone();
        let journal = self
            .journal(&binding, batch, &staged, &target_digest)?
            .encode()?;
        // From this point errors may follow a durable intent. Keep every
        // target inode for the saved plan; pre-intent orphans have unique
        // create_new names and can never overwrite an older attempt's backup.
        for file in &mut staged {
            file.preserve = true;
        }
        let mut plan = FileApplication {
            staged,
            retained: Vec::new(),
            creation_restores: BTreeMap::new(),
        };
        observe(Boundary::BeforeIntent);
        permit.write_once_journaled(
            &base_digest,
            &target_digest,
            batch,
            &journal,
            |check_run_authority| {
                observe(Boundary::IntentCommitted);
                self.finish_plan(
                    batch,
                    &target_digest,
                    &mut plan,
                    || {
                        check_workspace_authority(&binding)?;
                        check_run_authority()
                    },
                    &mut observe,
                )
            },
        )?;
        self.sha256 = target_digest;
        // Retain the exact original inode as a stable preimage. Completion or
        // a retry must never replace/delete the saved backup implicitly.
        observe(Boundary::Completed);
        Ok(())
    }

    fn journal(
        &self,
        binding: &MissionProposalBinding,
        batch: &FrozenBatch,
        staged: &[StagedFile],
        target: &str,
    ) -> Result<ApplicationJournal, Box<dyn Error>> {
        let files = self
            .files
            .iter()
            .map(|(name, original)| {
                let selected = staged.iter().find(|file| file.name == *name);
                Ok((
                    name.clone(),
                    match selected {
                        Some(file) => JournalFile {
                            original: original.identity,
                            target: file.pin.as_ref().ok_or(PATH)?.identity,
                            stage: Some(leaf_name(&file.pin.as_ref().ok_or(PATH)?.path)?),
                            backup: Some(leaf_name(&file.backup)?),
                        },
                        None => JournalFile {
                            original: original.identity,
                            target: original.identity,
                            stage: None,
                            backup: None,
                        },
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
        Ok(ApplicationJournal {
            schema: JOURNAL_CONTRACT.into(),
            binding_sha256: digest(&serde_json::to_vec(binding)?),
            recipe_sha256: digest(batch.encode_receipt().ok_or(JOURNAL)?.as_bytes()),
            base_scope_sha256: self.sha256.clone(),
            target_scope_sha256: target.into(),
            directories: directory_identities(&self.directories),
            files,
        })
    }

    fn finish_plan(
        &mut self,
        batch: &FrozenBatch,
        target_digest: &str,
        plan: &mut FileApplication,
        mut active: impl FnMut() -> Result<(), Box<dyn Error>>,
        mut observe: impl FnMut(Boundary),
    ) -> Result<(), Box<dyn Error>> {
        self.restore_target_creations(plan, &mut active)?;
        for (index, staged) in plan.staged.iter_mut().enumerate() {
            if staged.pin.is_none() {
                continue; // Already installed, with exact target and backup pins.
            }
            self.verify_pins()?;
            active()?;
            let old = self.files.get_mut(&staged.name).ok_or(PATH)?;
            let new = staged.pin.as_mut().ok_or(PATH)?;
            if inspect(&new.handle, false)? != new.identity {
                return Err(IDENTITY.into());
            }
            if !staged.parked {
                rename_no_clobber(&old.handle, &staged.backup)?;
                old.path = staged.backup.clone();
                staged.parked = true;
                observe(Boundary::OriginalParked(index + 1));
            }
            // A stop or lost lease in the rename gap leaves both saved inodes
            // intact. The next fresh observer can resume this exact plan.
            active()?;
            if inspect(&new.handle, false)? != new.identity {
                return Err(IDENTITY.into());
            }
            rename_no_clobber(&new.handle, &staged.destination)?;
            new.path = staged.destination.clone();
            active()?;
            let expected = new.identity;
            restore_creation(new, expected, old.identity)?;
            plan.retained
                .push(std::mem::replace(old, staged.pin.take().ok_or(PATH)?));
            observe(Boundary::FileFlushed(index + 1));
        }
        if batch.classify(&self.current_bytes()?) != DiskState::Target
            || scope_digest(&self.directories, &self.files, &BTreeMap::new())? != target_digest
        {
            return Err(BYTES.into());
        }
        observe(Boundary::VerifiedBeforeCommit);
        active()?;
        Ok(())
    }

    fn restore_target_creations(
        &mut self,
        plan: &mut FileApplication,
        mut active: impl FnMut() -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        self.verify_pins()?;
        for (name, (expected, original)) in &plan.creation_restores {
            active()?;
            restore_creation(self.files.get_mut(name).ok_or(PATH)?, *expected, *original)?;
        }
        self.verify_pins()
    }

    /// Resume only the saved host plan under a new typed LocalRun permit and
    /// the current Mission/workspace claim. Never constructs a sender.
    pub(super) fn recover<'a>(
        ledger: &LocalRunLedger,
        candidate: &Path,
        source: &Path,
        paths: impl IntoIterator<Item = &'a str>,
        permit: RecoverySparseApplyPermit<'_>,
        batch: &FrozenBatch,
        check_workspace_authority: impl FnMut(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::recover_observed(
            ledger,
            candidate,
            source,
            paths,
            permit,
            batch,
            check_workspace_authority,
            |_| {},
        )
    }

    fn recover_observed<'a>(
        ledger: &LocalRunLedger,
        candidate: &Path,
        source: &Path,
        paths: impl IntoIterator<Item = &'a str>,
        permit: RecoverySparseApplyPermit<'_>,
        batch: &FrozenBatch,
        mut check_workspace_authority: impl FnMut(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
        mut observe: impl FnMut(Boundary),
    ) -> Result<Self, Box<dyn Error>> {
        let binding = permit.binding().clone();
        check_workspace_authority(&binding)?;
        let state = ledger.sparse_application_state(&binding, batch)?;
        let Some(encoded) = permit.journal()? else {
            if state != SparseApplicationState::Frozen {
                return Err(JOURNAL.into()); // Legacy partial intents cannot be guessed.
            }
            let mut pinned = Self::open(candidate, source, paths, true)?;
            pinned.apply_fresh(
                FreshApplyPermit::Recovery(permit),
                batch,
                check_workspace_authority,
                observe,
            )?;
            return Ok(pinned);
        };
        let saved = ApplicationJournal::decode(&encoded, &binding, batch)?;
        let target = saved.target_scope_sha256.clone();
        match &state {
            SparseApplicationState::Intent(digest) | SparseApplicationState::Completed(digest)
                if digest == &target => {}
            _ => return Err(JOURNAL.into()),
        }
        let (mut pinned, mut plan) = Self::reopen_journal(candidate, source, paths, &saved, batch)?;
        // A completed receipt is read-only. Only an outstanding intent may
        // restore the creation time committed before the rename.
        if matches!(state, SparseApplicationState::Completed(_))
            && !plan.creation_restores.is_empty()
        {
            return Err(IDENTITY.into());
        }
        if plan.staged.iter().all(|file| file.pin.is_none()) && plan.creation_restores.is_empty() {
            permit.reconcile_complete(
                &saved.base_scope_sha256,
                &target,
                batch,
                &encoded,
                |check_run| {
                    check_workspace_authority(&binding)?;
                    check_run()?;
                    if batch.classify(&pinned.current_bytes()?) != DiskState::Target
                        || scope_digest(&pinned.directories, &pinned.files, &BTreeMap::new())?
                            != target
                    {
                        return Err(BYTES.into());
                    }
                    observe(Boundary::VerifiedBeforeCommit);
                    check_workspace_authority(&binding)?;
                    check_run()
                },
            )?;
        } else {
            if !matches!(state, SparseApplicationState::Intent(_)) {
                return Err(JOURNAL.into());
            }
            permit.resume_journaled(
                &saved.base_scope_sha256,
                &target,
                batch,
                &encoded,
                |check_run| {
                    observe(Boundary::IntentCommitted);
                    pinned.finish_plan(
                        batch,
                        &target,
                        &mut plan,
                        || {
                            check_workspace_authority(&binding)?;
                            check_run()
                        },
                        &mut observe,
                    )
                },
            )?;
        }
        pinned.sha256 = target;
        observe(Boundary::Completed);
        Ok(pinned)
    }

    fn reopen_journal<'a>(
        candidate: &Path,
        source: &Path,
        paths: impl IntoIterator<Item = &'a str>,
        saved: &ApplicationJournal,
        batch: &FrozenBatch,
    ) -> Result<(Self, FileApplication), Box<dyn Error>> {
        let (mut pinned, names) = candidate_layout(candidate, source, paths)?;
        if names.iter().collect::<BTreeSet<_>>() != saved.files.keys().collect::<BTreeSet<_>>()
            || directory_identities(&pinned.directories) != saved.directories
        {
            return Err(IDENTITY.into());
        }
        let volume = pinned
            .directories
            .get(candidate)
            .ok_or(PATH)?
            .identity
            .volume;
        let mut base = WorkspaceBytes::new();
        let mut target_bytes = WorkspaceBytes::new();
        let mut plan = FileApplication {
            staged: Vec::new(),
            retained: Vec::new(),
            creation_restores: BTreeMap::new(),
        };
        for (name, file) in &saved.files {
            if file.original.volume != volume || file.target.volume != volume {
                return Err(IDENTITY.into());
            }
            let destination = candidate.join(name.replace('/', "\\"));
            let current = optional_pin(&destination, true)?;
            let (Some(stage), Some(backup)) = (&file.stage, &file.backup) else {
                let mut original = current.ok_or(IDENTITY)?;
                if file.original != file.target || original.identity != file.original {
                    return Err(IDENTITY.into());
                }
                base.insert(name.clone(), read_pin(&mut original)?);
                pinned.files.insert(name.clone(), original);
                continue;
            };
            let stage_path = pinned.staging.join(stage);
            let backup_path = pinned.staging.join(backup);
            let stage_pin = optional_pin(&stage_path, true)?;
            let backup_pin = optional_pin(&backup_path, true)?;
            let (mut original, mut target, installed, parked) =
                match (current, stage_pin, backup_pin) {
                    (Some(original), Some(target), None)
                        if original.identity == file.original && target.identity == file.target =>
                    {
                        (original, target, false, false)
                    }
                    (None, Some(target), Some(original))
                        if original.identity == file.original && target.identity == file.target =>
                    {
                        (original, target, false, true)
                    }
                    (Some(target), None, Some(original))
                        if original.identity == file.original
                            && (target.identity == file.target
                                || tunneled_creation(
                                    target.identity,
                                    file.target,
                                    file.original,
                                )) =>
                    {
                        (original, target, true, true)
                    }
                    _ => return Err(IDENTITY.into()),
                };
            if !installed || target.identity != file.target {
                // Reopen only this attested target/stage for attribute writes. The
                // originals, backups and unrelated files retain read/delete
                // pins. No metadata is changed while decoding the journal.
                let actual = target.identity;
                let path = target.path.clone();
                drop(target);
                target = open_target_for_creation_restore(&path)?;
                if target.identity != actual {
                    return Err(IDENTITY.into());
                }
                if installed {
                    plan.creation_restores
                        .insert(name.clone(), (file.target, file.original));
                }
            }
            base.insert(name.clone(), read_pin(&mut original)?);
            target_bytes.insert(name.clone(), read_pin(&mut target)?);
            let target_pin = if installed {
                pinned.files.insert(name.clone(), target);
                plan.retained.push(original);
                None
            } else {
                pinned.files.insert(name.clone(), original);
                Some(target)
            };
            plan.staged.push(StagedFile {
                name: name.clone(),
                destination,
                backup: backup_path,
                pin: target_pin,
                parked,
                preserve: true,
            });
        }
        if base.values().map(Vec::len).sum::<usize>() > sparse_edits::MAX_SOURCE_BYTES
            || batch.prepare_targets(&base).map_err(|_| BYTES)? != target_bytes
        {
            return Err(BYTES.into());
        }
        let original_ids = saved
            .files
            .iter()
            .map(|(name, file)| (name.as_str(), file.original))
            .collect();
        let target_ids = saved
            .files
            .iter()
            .map(|(name, file)| (name.as_str(), file.target))
            .collect();
        if scope_digest(&pinned.directories, &pinned.files, &original_ids)?
            != saved.base_scope_sha256
            || scope_digest(&pinned.directories, &pinned.files, &target_ids)?
                != saved.target_scope_sha256
        {
            return Err(IDENTITY.into());
        }
        pinned.sha256 = scope_digest(&pinned.directories, &pinned.files, &BTreeMap::new())?;
        pinned.write_pins = true;
        Ok((pinned, plan))
    }

    pub(super) fn readback(
        &mut self,
        ledger: &LocalRunLedger,
        binding: &MissionProposalBinding,
        batch: &FrozenBatch,
    ) -> Result<ApplicationReadback, Box<dyn Error>> {
        let state = ledger.sparse_application_state(binding, batch)?;
        let current = scope_digest(&self.directories, &self.files, &BTreeMap::new())?;
        Ok(match (state, batch.classify(&self.current_bytes()?)) {
            (SparseApplicationState::Completed(target), DiskState::Target) if target == current => {
                ApplicationReadback::Applied
            }
            (SparseApplicationState::Frozen, DiskState::Preimage)
                if binding.pinned_scope_sha256.as_deref() == Some(current.as_str()) =>
            {
                ApplicationReadback::FrozenBeforeIntent
            }
            _ => ApplicationReadback::Hold,
        })
    }

    pub(super) fn into_completion(
        mut self,
        ledger: &LocalRunLedger,
        readback: MissionProposalReadback,
    ) -> Result<Option<VerifiedSparseApplication>, Box<dyn Error>> {
        let Some(batch) = readback.frozen_sparse else {
            return Ok(None);
        };
        if self.readback(ledger, &readback.binding, &batch)? != ApplicationReadback::Applied {
            return Ok(None);
        }
        Ok(Some(VerifiedSparseApplication {
            pins: self,
            binding: readback.binding,
            observation: readback.observation,
            batch,
        }))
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
        .any(|p| directories[p].identity == source_id)
        || source
            .ancestors()
            .any(|p| directories[p].identity == candidate_id)
    {
        return Err(PATH.into());
    }
    super::validate_roots(candidate, source)?;
    let staging = candidate.join(".git");
    pin_chain(&mut directories, &staging)?;
    let staging = directories.get(&staging).ok_or(PATH)?.path.clone();
    let names = names.into_values().collect::<Vec<_>>();
    for path in &names {
        let selected = candidate.join(path.replace('/', "\\"));
        pin_chain(&mut directories, selected.parent().ok_or(PATH)?)?;
    }
    Ok((
        PinnedCandidate {
            directories,
            files: BTreeMap::new(),
            staging,
            sha256: String::new(),
            write_pins: false,
        },
        names,
    ))
}

fn scope_digest(
    directories: &BTreeMap<PathBuf, Pin>,
    files: &BTreeMap<String, Pin>,
    replacements: &BTreeMap<&str, FileIdentity>,
) -> Result<String, Box<dyn Error>> {
    let canonical = directories
        .values()
        .map(|pin| (&pin.path, pin.identity))
        .collect::<BTreeMap<_, _>>();
    let files = files
        .iter()
        .map(|(name, pin)| {
            (
                name,
                replacements
                    .get(name.as_str())
                    .copied()
                    .unwrap_or(pin.identity),
            )
        })
        .collect::<Vec<_>>();
    let buffer = serde_json::to_vec(&("himind.mission.pinned_scope.v2", canonical, files))?;
    Ok(format!("{:x}", Sha256::digest(buffer)))
}

struct StagedFile {
    name: String,
    destination: PathBuf,
    backup: PathBuf,
    pin: Option<Pin>,
    parked: bool,
    preserve: bool,
}

struct FileApplication {
    staged: Vec<StagedFile>,
    retained: Vec<Pin>,
    creation_restores: BTreeMap<String, (FileIdentity, FileIdentity)>,
}

fn tunneled_creation(actual: FileIdentity, expected: FileIdentity, original: FileIdentity) -> bool {
    expected.volume == original.volume
        && expected.id != original.id
        && actual.volume == expected.volume
        && actual.id == expected.id
        && actual.created == original.created
        && actual.created != expected.created
}

/// NTFS may copy the old destination's creation time onto the renamed target.
/// Restore only the journaled time on that exact inode; never relax identity
/// equality, accept an arbitrary timestamp, or touch the saved original.
fn restore_creation(
    pin: &mut Pin,
    expected: FileIdentity,
    original: FileIdentity,
) -> Result<(), Box<dyn Error>> {
    let actual = inspect(&pin.handle, false)?;
    if actual != expected {
        if (pin.identity != expected && pin.identity != actual)
            || !tunneled_creation(actual, expected, original)
        {
            return Err(IDENTITY.into());
        }
        let created = windows_sys::Win32::Foundation::FILETIME {
            dwHighDateTime: expected.created[0],
            dwLowDateTime: expected.created[1],
        };
        // SAFETY: the creation time is durable in the exact application
        // journal, and this handle is the pinned target, never its original.
        if unsafe {
            SetFileTime(
                pin.handle.as_raw_handle(),
                &created,
                std::ptr::null(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    if inspect(&pin.handle, false)? != expected {
        return Err(IDENTITY.into());
    }
    pin.identity = expected;
    Ok(())
}

fn open_target_for_creation_restore(path: &Path) -> Result<Pin, Box<dyn Error>> {
    let handle = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE | FILE_WRITE_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    checked_pin(handle, path, false)
}

impl StagedFile {
    fn create(
        root: &Path,
        name: String,
        destination: PathBuf,
        stem: &str,
        bytes: &[u8],
    ) -> Result<Self, Box<dyn Error>> {
        let path = root.join(format!("{stem}.stage"));
        let backup = root.join(format!("{stem}.backup"));
        if optional_pin(&backup, true)?.is_some() {
            return Err(IDENTITY.into());
        }
        let handle = OpenOptions::new()
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let pin = checked_pin(handle, &path, false)?;
        let mut staged = Self {
            name,
            destination,
            backup,
            pin: Some(pin),
            parked: false,
            preserve: false,
        };
        let pin = staged.pin.as_mut().ok_or(PATH)?;
        pin.handle.write_all(bytes)?;
        pin.handle.sync_all()?;
        if inspect(&pin.handle, false)? != pin.identity {
            return Err(IDENTITY.into());
        }
        Ok(staged)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.preserve {
            if let Some(pin) = &self.pin {
                mark_staging_file_for_deletion(&pin.handle);
            }
        }
    }
}

fn leaf_name(path: &Path) -> Result<String, Box<dyn Error>> {
    Ok(path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(PATH)?
        .into())
}

fn directory_identities(pins: &BTreeMap<PathBuf, Pin>) -> BTreeMap<PathBuf, FileIdentity> {
    pins.values()
        .map(|pin| (pin.path.clone(), pin.identity))
        .collect()
}

fn optional_pin(path: &Path, writable: bool) -> Result<Option<Pin>, Box<dyn Error>> {
    match open_pin(path, false, writable) {
        Ok(pin) => Ok(Some(pin)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn read_pin(pin: &mut Pin) -> Result<Vec<u8>, Box<dyn Error>> {
    if inspect(&pin.handle, false)? != pin.identity {
        return Err(IDENTITY.into());
    }
    pin.handle.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    (&mut pin.handle)
        .take((sparse_edits::MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > sparse_edits::MAX_FILE_BYTES || inspect(&pin.handle, false)? != pin.identity {
        return Err(BYTES.into());
    }
    Ok(bytes)
}

fn mark_staging_file_for_deletion(handle: &File) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the buffer describes the disposition of this exact held handle.
    unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        );
    }
}

fn rename_no_clobber(handle: &File, target: &Path) -> Result<(), Box<dyn Error>> {
    if !literal_disk_path(target) {
        return Err(PATH.into());
    }
    let mut name = target.as_os_str().encode_wide().collect::<Vec<_>>();
    if name.len() > 32760 || name.contains(&0) {
        return Err(PATH.into());
    }
    let name_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let length_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileNameLength);
    let filename_bytes = (name.len() * 2) as u32;
    name.push(0); // Win32 DOS path translation expects a terminated name.
    let size = (name_offset + name.len() * 2).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let data = buffer.as_mut_ptr().cast::<u8>();
    // SAFETY: buffer has FILE_RENAME_INFO alignment and size. Zero leaves
    // ReplaceIfExists false and RootDirectory null; the wide name fits.
    let ok = unsafe {
        data.add(length_offset).cast::<u32>().write(filename_bytes);
        std::ptr::copy_nonoverlapping(name.as_ptr(), data.add(name_offset).cast(), name.len());
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileRenameInfo,
            data.cast(),
            size as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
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
    // Allow the normal form Windows adds (e.g. \\?\C:\), but refuse short
    // names, device aliases, changed casing, and redirected directories.
    disk_component(left) == disk_component(right)
        && left.components().skip(1).eq(right.components().skip(1))
}

fn pin_chain(pins: &mut BTreeMap<PathBuf, Pin>, leaf: &Path) -> Result<(), Box<dyn Error>> {
    let ancestors = leaf.ancestors().collect::<Vec<_>>();
    for &path in ancestors.iter().rev() {
        if !pins.contains_key(path) {
            let pin = open_pin(path, true, false)?;
            pins.insert(path.to_owned(), pin);
        }
    }
    Ok(())
}

fn open_pin(path: &Path, directory: bool, writable: bool) -> Result<Pin, Box<dyn Error>> {
    let mut open = OpenOptions::new();
    open.share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    if directory {
        open.access_mode(FILE_READ_ATTRIBUTES);
    } else {
        // The host may rename an original by its exact handle. It has no
        // data-write rights on any of the approved originals.
        open.access_mode(FILE_GENERIC_READ | if writable { DELETE } else { 0 });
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
mod tests;
