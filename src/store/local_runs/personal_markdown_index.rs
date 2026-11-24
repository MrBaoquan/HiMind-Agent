//! Fixed A05 host executor. Paths, filenames and output roots are host selected.
#![cfg(windows)]

use rusqlite::{Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use super::channel_workspace_grants::{
    pin_directory, pin_read_only_channel_workspace_grant_on, PinnedDirectory, WorkspaceGrantRef,
};
use super::{
    personal_mission_request_store::{
        personal_endpoint_for_admission, read_personal_mission_by_id_on,
        revalidate_personal_mission_request_on, PersonalMissionRequest, SOURCE_CLIENT,
    },
    LocalRunLedger,
};
use crate::channels::{
    contracts::{require_identifier, AdmittedRequest, EndpointBinding},
    local_identity::LocalChannelIdentity,
};
use crate::workspace_registry::{is_under, normalize_path, Registry};
use crate::{
    agent_core_contracts::{LocalRun, LocalRunStatus},
    channels::contracts::InboundEvent,
    mission::{entry, MissionStatus, MissionStore, MissionView, TaskStatus},
};

pub(super) mod verification;
#[allow(unused_imports)]
pub(crate) use verification::export::{PersonalIndexArtifactKind, VerifiedPersonalIndexArtifact};

type Outcome<T> = Result<T, Box<dyn Error>>;
const MAX_FILE_BYTES: usize = 32 * 1024;
const ARTIFACT_DIRECTORY: &str = "personal-im-markdown-index";
pub(crate) const INPUT_PATHS: [&str; 6] = [
    "01-reading.md",
    "02-trip.md",
    "03-budget.md",
    "04-learning.md",
    "05-health.md",
    "06-review.md",
];

#[derive(Clone, Serialize)]
pub(crate) struct FileFact {
    pub(crate) relative_path: String,
    pub(crate) sha256: String,
    pub(crate) size_bytes: usize,
}

#[derive(Serialize)]
pub(crate) struct IndexReceipt {
    pub(crate) inputs: Vec<FileFact>,
    pub(crate) artifacts: [FileFact; 2],
}

pub(crate) struct PreparedIndex {
    grant: WorkspaceGrantRef,
    source_root: PathBuf,
    inputs: Vec<FileFact>,
    csv: String,
    summary: String,
}

/// The caller holds the active task authorization fence and checks the confirmed
/// Mission explicitly selects the six paths, operation and this host method.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_a05_index(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    grant: &WorkspaceGrantRef,
    admitted_endpoint: &EndpointBinding,
    generation: u64,
    registry: &Registry,
    now: i64,
) -> Outcome<PreparedIndex> {
    let source = pin_read_only_channel_workspace_grant_on(
        ledger,
        tx,
        owner,
        grant,
        admitted_endpoint,
        generation,
        registry,
        now,
    )?;
    read_index(grant, &source)
}

/// The caller revalidates the same live request and grant in the publication fence.
/// `run_id` comes from the bound LocalRun, and artifact root comes from Agent state.
#[allow(clippy::too_many_arguments)]
pub(super) fn publish_a05_index(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    grant: &WorkspaceGrantRef,
    admitted_endpoint: &EndpointBinding,
    generation: u64,
    registry: &Registry,
    now: i64,
    run_id: &str,
    prepared: &PreparedIndex,
) -> Outcome<(PathBuf, IndexReceipt)> {
    let source = pin_read_only_channel_workspace_grant_on(
        ledger,
        tx,
        owner,
        grant,
        admitted_endpoint,
        generation,
        registry,
        now,
    )?;
    if prepared.grant != *grant || prepared.source_root != source.path() {
        return Err("PERSONAL_INDEX_SCOPE_CHANGED".into());
    }
    let output = pin_directory(&crate::store::paths::agent_home())?;
    publish_index(&output, run_id, prepared)
}

// The fixed task and step are created by the host from the reviewed file set.
pub(crate) const WORKFLOW_ID: &str = "com.himind.workflow.personal-markdown-index";
pub(crate) const TASK_ID: &str = "index-markdown";
pub(crate) const STEP_ID: &str = "build-index";
const TASK_DENIED: &str = "PERSONAL_INDEX_TASK_SCOPE_CHANGED";

impl LocalRunLedger {
    /// Run only from the fixed host Workflow executor. The caller supplies
    /// the host-resolved mission and run identities, never remote paths.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_personal_markdown_index(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        mission_id: &str,
        reviewed_plan: &str,
        run_id: &str,
        mut now: impl FnMut() -> i64,
    ) -> Outcome<(PathBuf, IndexReceipt)> {
        require_identifier("MISSION_ID", mission_id)?;
        require_identifier("RUN_ID", run_id)?;
        let mut connection = self.connection()?;
        // Serialize the short, bounded file operation against grant changes.
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mission = missions.get(mission_id)?;
        let (record, source) = index_source(self, &tx, owner, registry, &mission, now())?;
        validate_index_confirmation(
            &mission,
            reviewed_plan,
            run_id,
            TaskStatus::Running,
            MissionStatus::Active,
        )?;
        let run_json: String = tx.query_row(
            "SELECT payload_json FROM local_runs WHERE run_id=?1",
            [run_id],
            |row| row.get(0),
        )?;
        let run = LocalRun::decode_persisted(&run_json)?;
        if run.run_id != run_id
            || run.status != LocalRunStatus::Running
            || run.current_step_id != STEP_ID
            || run.execution_plan.as_ref().is_none_or(|plan| {
                plan.workflow_id != WORKFLOW_ID
                    || !plan
                        .active_step_ids
                        .iter()
                        .map(String::as_str)
                        .eq([STEP_ID])
            })
        {
            return Err(TASK_DENIED.into());
        }
        let endpoint = personal_endpoint_for_admission(&source);
        let prepared = prepare_a05_index(
            self,
            &tx,
            owner,
            &record.grant,
            &endpoint,
            source.instance_generation,
            registry,
            now(),
        )?;
        // Mission and LocalRun use separate stores. Check the confirm/cancel
        // state again before publication and keep the output scoped to this run.
        validate_index_confirmation(
            &missions.get(mission_id)?,
            reviewed_plan,
            run_id,
            TaskStatus::Running,
            MissionStatus::Active,
        )?;
        let published = publish_a05_index(
            self,
            &tx,
            owner,
            &record.grant,
            &endpoint,
            source.instance_generation,
            registry,
            now(),
            run_id,
            &prepared,
        )?;
        tx.commit()?;
        Ok(published)
    }
}

fn index_source(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    registry: &Registry,
    mission: &MissionView,
    now: i64,
) -> Outcome<(PersonalMissionRequest, AdmittedRequest)> {
    let record = read_personal_mission_by_id_on(tx, &mission.mission_id)?.ok_or(TASK_DENIED)?;
    let (record, source) = revalidate_personal_mission_request_on(
        ledger,
        tx,
        owner,
        registry,
        &record.request_id,
        now,
    )?;
    if record.mission_id.as_deref() != Some(mission.mission_id.as_str())
        || record.operation != super::channel_workspace_grants::WorkspaceOperationClass::ReadOnly
    {
        return Err(TASK_DENIED.into());
    }
    let raw: String = tx.query_row(
        "SELECT event_json FROM channel_inbox WHERE request_id=?1",
        [&record.request_id],
        |row| row.get(0),
    )?;
    let event = serde_json::from_str::<InboundEvent>(&raw)?;
    let mut command = event.text.split_whitespace();
    if command.next() != Some("/index")
        || command.next() != Some(record.grant.grant_id.as_str())
        || command.next().is_some()
    {
        return Err(TASK_DENIED.into());
    }
    let intent = record.frozen_intent()?.ok_or(TASK_DENIED)?;
    let handoff = mission.handoff.as_ref().ok_or(TASK_DENIED)?;
    if handoff.source_client != SOURCE_CLIENT
        || handoff.source_reference != record.request_id
        || handoff.idempotency_key != record.managed_ref
        || handoff.request_sha256 != entry::fingerprint(&intent)?
        || mission.workspace != intent.workspace
    {
        return Err(TASK_DENIED.into());
    }
    Ok((record, source))
}

fn validate_index_confirmation(
    mission: &MissionView,
    reviewed_plan: &str,
    run_id: &str,
    expected_status: TaskStatus,
    expected_mission_status: MissionStatus,
) -> Outcome<()> {
    let confirmation = mission.confirmation.as_ref().ok_or(TASK_DENIED)?;
    let [task] = mission.tasks.as_slice() else {
        return Err(TASK_DENIED.into());
    };
    if mission.status != expected_mission_status
        || mission.scheduling.is_some()
        || mission.plan_sha256 != reviewed_plan
        || confirmation.plan_sha256 != reviewed_plan
        || !confirmation
            .selected_task_ids
            .iter()
            .map(String::as_str)
            .eq([TASK_ID])
        || !exact_index_paths(&confirmation.approved_read_paths)
        || !exact_index_paths(&mission.workspace.read_scope)
        || !exact_index_paths(&task.spec.read_paths)
        || !mission.workspace.write_scope.is_empty()
        || !confirmation.approved_paths.is_empty()
        || !confirmation.approved_absolute_read_paths.is_empty()
        || !confirmation.approved_absolute_write_paths.is_empty()
        || !task.spec.write_paths.is_empty()
        || !task.spec.depends_on.is_empty()
        || !task.spec.required_checks.is_empty()
        || !task.spec.repair_of.is_empty()
        || task.spec.id != TASK_ID
        || task.status != expected_status
        || task.attempt_run_id != run_id
        || mission
            .workflow
            .as_ref()
            .is_none_or(|pin| pin.workflow_id != WORKFLOW_ID)
    {
        return Err(TASK_DENIED.into());
    }
    Ok(())
}

fn exact_index_paths(paths: &[String]) -> bool {
    paths.len() == INPUT_PATHS.len()
        && INPUT_PATHS
            .iter()
            .all(|expected| paths.iter().any(|path| path == expected))
}

struct IndexRow {
    path: &'static str,
    date: String,
    title: String,
    marker: String,
}

fn read_index(grant: &WorkspaceGrantRef, source: &PinnedDirectory) -> Outcome<PreparedIndex> {
    read_index_with(grant, source, read_scoped)
}

fn read_index_with(
    grant: &WorkspaceGrantRef,
    source: &PinnedDirectory,
    mut read: impl FnMut(&Path, &str, usize) -> Outcome<Vec<u8>>,
) -> Outcome<PreparedIndex> {
    let mut rows = Vec::with_capacity(INPUT_PATHS.len());
    let mut inputs = Vec::with_capacity(INPUT_PATHS.len());
    for filename in INPUT_PATHS {
        let bytes = read(source.path(), filename, MAX_FILE_BYTES)?;
        rows.push(parse_document(filename, &bytes)?);
        inputs.push(fact(filename, &bytes));
    }
    rows.sort_unstable_by(|left, right| (&left.date, left.path).cmp(&(&right.date, right.path)));
    let mut csv = String::from("date,title,path,marker\n");
    let mut summary = String::from("# 资料摘要\n\n按日期排序，共 6 份。\n\n");
    for row in rows {
        csv.push_str(&format!(
            "{},{},{},{}\n",
            row.date,
            csv_field(&row.title),
            row.path,
            row.marker
        ));
        summary.push_str(&format!(
            "- {} {} ({})\n",
            row.date,
            markdown_text(&row.title),
            row.marker
        ));
    }
    Ok(PreparedIndex {
        grant: grant.clone(),
        source_root: source.path().into(),
        inputs,
        csv,
        summary,
    })
}

fn read_scoped(root: &Path, filename: &str, max_bytes: usize) -> Outcome<Vec<u8>> {
    crate::session_service::runtime::read_selected_workspace_bytes(
        root,
        &root.join(filename),
        max_bytes,
    )
    .map_err(|_| "PERSONAL_INDEX_SCOPED_READ_FAILED".into())
}

fn parse_document(path: &'static str, bytes: &[u8]) -> Outcome<IndexRow> {
    let malformed = "PERSONAL_INDEX_FRONT_MATTER_INVALID";
    let text = std::str::from_utf8(bytes).map_err(|_| malformed)?;
    let mut lines = text.strip_prefix('\u{feff}').unwrap_or(text).lines();
    if lines.next() != Some("---") {
        return Err(malformed.into());
    }
    let [mut title, mut date, mut marker] = [None, None, None];
    for _ in 0..3 {
        let (field, value) = lines
            .next()
            .and_then(|line| line.split_once(": "))
            .ok_or(malformed)?;
        let target = match field {
            "title" => &mut title,
            "date" => &mut date,
            "marker" => &mut marker,
            _ => return Err(malformed.into()),
        };
        if target.replace(value).is_some() {
            return Err(malformed.into());
        }
    }
    if lines.next() != Some("---") {
        return Err(malformed.into());
    }
    let (Some(title), Some(date), Some(marker)) = (title, date, marker) else {
        return Err(malformed.into());
    };
    if title.is_empty()
        || title.chars().count() > 120
        || title.trim() != title
        || title.chars().any(char::is_control)
        || title.starts_with(['=', '+', '-', '@'])
        || !valid_date(date)
        || marker.is_empty()
        || marker.len() > 32
        || !marker.as_bytes()[0].is_ascii_alphanumeric()
        || !marker
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(malformed.into());
    }
    Ok(IndexRow {
        path,
        date: date.into(),
        title: title.into(),
        marker: marker.into(),
    })
}

fn valid_date(value: &str) -> bool {
    let mut parts = value.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || ![year, month, day]
            .into_iter()
            .all(|part| part.bytes().all(|digit| digit.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) =
        (year.parse::<u16>(), month.parse::<u8>(), day.parse::<u8>())
    else {
        return false;
    };
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    year > 0 && day > 0 && day <= days
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.into()
    }
}

fn markdown_text(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        if matches!(
            character,
            '\\' | '`'
                | '*'
                | '_'
                | '{'
                | '}'
                | '['
                | ']'
                | '<'
                | '>'
                | '('
                | ')'
                | '&'
                | '!'
                | '~'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn fact(path: &str, bytes: &[u8]) -> FileFact {
    FileFact {
        relative_path: path.into(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
        size_bytes: bytes.len(),
    }
}

fn index_output_parent(host: &PinnedDirectory, source_root: &Path) -> Outcome<PathBuf> {
    let parent = host.path().join(ARTIFACT_DIRECTORY);
    let parent_text = normalize_path(parent.to_str().ok_or("PERSONAL_INDEX_OUTPUT_INVALID")?)?;
    let source_text = source_root
        .to_str()
        .ok_or("PERSONAL_INDEX_OUTPUT_INVALID")?;
    if is_under(&parent_text, source_text) || is_under(source_text, &parent_text) {
        return Err("PERSONAL_INDEX_OUTPUT_OVERLAPS_SOURCE".into());
    }
    Ok(parent)
}

fn index_output_id(run_id: &str, grant: &WorkspaceGrantRef) -> Outcome<String> {
    require_identifier("RUN_ID", run_id)?;
    let key = serde_json::to_vec(&("personal-index.v1", run_id, &grant.grant_id, grant.revision))?;
    Ok(format!("{:x}", Sha256::digest(&key)))
}

fn index_receipt(prepared: &PreparedIndex) -> IndexReceipt {
    IndexReceipt {
        inputs: prepared.inputs.clone(),
        artifacts: [
            fact("index.csv", prepared.csv.as_bytes()),
            fact("summary.md", prepared.summary.as_bytes()),
        ],
    }
}

fn publish_index(
    host: &PinnedDirectory,
    run_id: &str,
    prepared: &PreparedIndex,
) -> Outcome<(PathBuf, IndexReceipt)> {
    let parent = create_and_pin(&index_output_parent(host, &prepared.source_root)?)?;
    let output = create_and_pin(
        &parent
            .path()
            .join(index_output_id(run_id, &prepared.grant)?),
    )?;
    let receipt = index_receipt(prepared);
    // Persist the immutable input and output digests before writing any artifact.
    // A retry matches the receipt before touching any output, even after a crash.
    publish_equal(
        output.path(),
        "receipt.json",
        &serde_json::to_vec(&receipt)?,
    )?;
    publish_equal(output.path(), "index.csv", prepared.csv.as_bytes())?;
    publish_equal(output.path(), "summary.md", prepared.summary.as_bytes())?;
    Ok((output.path().into(), receipt))
}

fn create_and_pin(path: &Path) -> Outcome<PinnedDirectory> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    pin_directory(path)
}

fn publish_equal(root: &Path, filename: &str, content: &[u8]) -> Outcome<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    let output = root.join(filename);
    let check = || -> Outcome<()> {
        if read_scoped(root, filename, content.len())? != content {
            return Err("PERSONAL_INDEX_OUTPUT_CONFLICT".into());
        }
        Ok(())
    };
    match fs::symlink_metadata(&output) {
        Ok(_) => return check(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let verbatim_root = root.canonicalize()?;
    let temporary = verbatim_root.join(format!(".writing-{:032x}", rand::random::<u128>()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result = (|| -> Outcome<()> {
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        let windows_path = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let from = windows_path(&temporary);
        let to = windows_path(&verbatim_root.join(filename));
        // SAFETY: both paths are live, null-terminated UTF-16. The flag does not allow replacement.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
        check()
    })();
    let _ = fs::remove_file(temporary);
    result
}
