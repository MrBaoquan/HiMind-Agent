//! Durable observations from one already-reserved Codex CLI invocation.
//!
//! This is an append-only event journal, not a launcher, retry authority or a
//! second run ledger. The existing usage reservation and Workflow attempt own
//! execution. Arbitrary model text, tool arguments and tool output never enter
//! this projection: retain fixed categories, native identifiers and digests.
use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    error::Error,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

const SCHEMA: &str = "codex_native_events.v1";
const ACP_SCHEMA: &str = "acp_native_events.v1";
const MAX_EVENTS: u64 = 20_000;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE: usize = 12 * 1024;
const MAX_PAGE: usize = 500;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum EventKind {
    #[serde(rename = "thread.started")]
    ThreadStarted,
    #[serde(rename = "turn.started")]
    TurnStarted,
    #[serde(rename = "item.started")]
    ItemStarted,
    #[serde(rename = "item.updated")]
    ItemUpdated,
    #[serde(rename = "item.completed")]
    ItemCompleted,
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    #[serde(rename = "turn.failed")]
    TurnFailed,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "other")]
    Other,
    #[serde(rename = "session.started")]
    SessionStarted,
    /// Local dispatch intent, durably recorded before writing the ACP request.
    /// It does not prove receipt by the agent or provide a native turn ID.
    #[serde(rename = "prompt.dispatch_started")]
    PromptRequested,
    #[serde(rename = "prompt.completed")]
    PromptCompleted,
    #[serde(rename = "prompt.failed")]
    PromptFailed,
}

impl EventKind {
    pub(crate) fn from_protocol(kind: &str) -> Self {
        match kind {
            "thread.started" => Self::ThreadStarted,
            "turn.started" => Self::TurnStarted,
            "item.started" => Self::ItemStarted,
            "item.updated" => Self::ItemUpdated,
            "item.completed" => Self::ItemCompleted,
            "turn.completed" => Self::TurnCompleted,
            "turn.failed" => Self::TurnFailed,
            "error" => Self::Error,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ItemKind {
    AgentMessage,
    Reasoning,
    CommandExecution,
    FileChange,
    McpToolCall,
    WebSearch,
    TodoList,
    Error,
    Other,
}

impl ItemKind {
    pub(crate) fn from_protocol(kind: &str) -> Self {
        match kind {
            "agent_message" => Self::AgentMessage,
            "reasoning" => Self::Reasoning,
            "command_execution" => Self::CommandExecution,
            "file_change" => Self::FileChange,
            "mcp_tool_call" => Self::McpToolCall,
            "web_search" => Self::WebSearch,
            "todo_list" => Self::TodoList,
            "error" => Self::Error,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ItemStatus {
    InProgress,
    Completed,
    Failed,
    Declined,
    Other,
}

impl ItemStatus {
    pub(crate) fn from_protocol(status: &str) -> Self {
        match status {
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "declined" => Self::Declined,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentDigest {
    pub sha256: String,
    pub bytes: u64,
}

impl ContentDigest {
    pub(crate) fn of(bytes: &[u8]) -> Self {
        Self {
            sha256: format!("{:x}", Sha256::digest(bytes)),
            bytes: bytes.len() as u64,
        }
    }
    fn valid(&self) -> bool {
        self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub event_kind: EventKind,
    pub item_kind: Option<ItemKind>,
    pub status: Option<ItemStatus>,
    pub native_thread_id: Option<String>,
    pub native_turn_id: Option<String>,
    pub native_item_id: Option<String>,
    pub exit_code: Option<i64>,
    /// Exact UTF-8 command bytes, not arbitrary command text or arguments.
    pub command: Option<ContentDigest>,
    /// Streaming digest of the complete observed protocol record. In particular,
    /// a multi-megabyte aggregated_output is not copied into a JSON Value.
    pub record: ContentDigest,
}

pub(crate) fn native_identifier(value: Option<&str>) -> Option<String> {
    value
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 512
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:./".contains(&b))
        })
        .map(str::to_owned)
}

impl Observation {
    fn valid(&self) -> bool {
        [
            &self.native_thread_id,
            &self.native_turn_id,
            &self.native_item_id,
        ]
        .iter()
        .all(|id| {
            id.as_deref()
                .is_none_or(|id| native_identifier(Some(id)).is_some())
        }) && self.record.valid()
            && self.record.bytes <= 64 * 1024 * 1024
            && self
                .command
                .as_ref()
                .is_none_or(|command| command.valid() && command.bytes <= 64 * 1024)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Header {
    schema_version: String,
    run_id: String,
    resumed_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_provider: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub sequence: u64,
    pub observed_at: String,
    pub observation: Observation,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventPage {
    pub schema_version: String,
    pub run_id: String,
    pub after_sequence: u64,
    pub next_sequence: u64,
    pub last_sequence: u64,
    pub has_more: bool,
    pub events: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_provider: Option<String>,
    /// Whole-journal observations from this same shared-lock snapshot, not
    /// merely the returned page. Older saved pages have no such evidence.
    #[serde(default)]
    pub evidence: Option<EvidenceSummary>,
}

/// Missing item completions describe retained history, never live processes.
/// Even a terminal protocol event does not prove business success, native
/// shutdown, a usage settlement, or permission to resend the original input.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EvidenceSummary {
    pub schema_version: String,
    pub observed_through_sequence: u64,
    pub native_thread_id: Option<String>,
    pub native_turn_id: Option<String>,
    pub turn_started_observed: bool,
    pub terminal_observation: String,
    pub terminal_event_count: u64,
    pub events_after_terminal: u64,
    pub unfinished_command_count: usize,
    pub unfinished_command_ids: Vec<String>,
    pub unfinished_command_ids_truncated: bool,
    pub unidentified_command_observations: u64,
    pub automatic_retry_allowed: bool,
    pub native_stop_proven: bool,
    pub business_completion_proven: bool,
}

#[derive(Default)]
struct EvidenceAccumulator {
    turn_started: bool,
    terminal_kind: Option<EventKind>,
    terminal_count: u64,
    events_after_terminal: u64,
    unfinished_commands: BTreeSet<String>,
    unidentified_commands: u64,
}

impl EvidenceAccumulator {
    fn observe(&mut self, observation: &Observation) {
        if self.terminal_count > 0 {
            self.events_after_terminal += 1;
        }
        if matches!(
            observation.event_kind,
            EventKind::TurnStarted | EventKind::PromptRequested
        ) {
            self.turn_started = true;
        }
        if matches!(
            observation.event_kind,
            EventKind::TurnCompleted
                | EventKind::TurnFailed
                | EventKind::PromptCompleted
                | EventKind::PromptFailed
        ) {
            self.terminal_count += 1;
            self.terminal_kind = Some(observation.event_kind.clone());
        }
        if observation.item_kind != Some(ItemKind::CommandExecution)
            || !matches!(
                observation.event_kind,
                EventKind::ItemStarted | EventKind::ItemUpdated | EventKind::ItemCompleted
            )
        {
            return;
        }
        let Some(id) = &observation.native_item_id else {
            self.unidentified_commands += 1;
            return;
        };
        if observation.event_kind == EventKind::ItemCompleted
            || matches!(
                observation.status,
                Some(ItemStatus::Completed | ItemStatus::Failed | ItemStatus::Declined)
            )
        {
            self.unfinished_commands.remove(id);
        } else {
            self.unfinished_commands.insert(id.clone());
        }
    }

    fn finish(
        self,
        observed_through_sequence: u64,
        native_thread_id: Option<String>,
        native_turn_id: Option<String>,
    ) -> EvidenceSummary {
        const MAX_COMMAND_IDS: usize = 20;
        let terminal = match (self.terminal_count, self.terminal_kind) {
            (0, _) => "not_observed",
            (1, Some(EventKind::TurnCompleted | EventKind::PromptCompleted)) => "completed",
            (1, Some(EventKind::TurnFailed | EventKind::PromptFailed)) => "failed",
            _ => "multiple_observed",
        };
        EvidenceSummary {
            schema_version: "codex_native_evidence.v1".into(),
            observed_through_sequence,
            native_thread_id,
            native_turn_id,
            turn_started_observed: self.turn_started,
            terminal_observation: terminal.into(),
            terminal_event_count: self.terminal_count,
            events_after_terminal: self.events_after_terminal,
            unfinished_command_count: self.unfinished_commands.len(),
            unfinished_command_ids: self
                .unfinished_commands
                .iter()
                .take(MAX_COMMAND_IDS)
                .cloned()
                .collect(),
            unfinished_command_ids_truncated: self.unfinished_commands.len() > MAX_COMMAND_IDS,
            unidentified_command_observations: self.unidentified_commands,
            automatic_retry_allowed: false,
            native_stop_proven: false,
            business_completion_proven: false,
        }
    }
}

pub(crate) struct Journal {
    path: PathBuf,
    file: File,
    run_id: String,
    last_sequence: u64,
    bytes: u64,
    digest: Sha256,
    failed: bool,
    thread_id: Option<String>,
    turn_id: Option<String>,
    runtime_provider: Option<String>,
}

fn journal_path(root: &Path, run_id: &str) -> Result<PathBuf, Box<dyn Error>> {
    journal_path_for(root, run_id, None)
}

fn acp_provider(provider: &str) -> Result<(), Box<dyn Error>> {
    if !matches!(
        provider,
        "acp.opencode" | "acp.claude" | "acp.deepseek-harness"
    ) {
        return Err("ACP native event provider is unsupported".into());
    }
    Ok(())
}

fn journal_path_for(
    root: &Path,
    run_id: &str,
    provider: Option<&str>,
) -> Result<PathBuf, Box<dyn Error>> {
    if run_id.is_empty() || run_id.len() > 2048 || run_id.chars().any(char::is_control) {
        return Err("native Codex events require a bounded durable run identity".into());
    }
    let (directory, identity) = match provider {
        Some(provider) => {
            acp_provider(provider)?;
            ("acp-native-events", format!("{provider}\0{run_id}"))
        }
        None => ("native-events", run_id.to_owned()),
    };
    Ok(root
        .join(directory)
        .join(format!("{:x}.jsonl", Sha256::digest(identity.as_bytes()))))
}

impl Journal {
    #[cfg(test)]
    pub(crate) fn force_write_failure(&mut self) {
        self.file = File::open(&self.path).expect("existing journal fixture");
    }
    /// Only the already-reserved first invocation may create a journal. Never
    /// append a replacement invocation to an existing identity or truncate it.
    pub(crate) fn begin(root: &Path, run_id: &str, resume: &str) -> Result<Self, Box<dyn Error>> {
        Self::begin_for(root, run_id, resume, None)
    }

    /// Shares the existing bounded append-only storage, but never a Codex file,
    /// schema or invocation. This is observation, not execution authority.
    pub(crate) fn begin_acp(
        root: &Path,
        run_id: &str,
        provider: &str,
    ) -> Result<Self, Box<dyn Error>> {
        Self::begin_for(root, run_id, "", Some(provider))
    }

    fn begin_for(
        root: &Path,
        run_id: &str,
        resume: &str,
        provider: Option<&str>,
    ) -> Result<Self, Box<dyn Error>> {
        let path = journal_path_for(root, run_id, provider)?;
        if !resume.is_empty() && native_identifier(Some(resume)).is_none() {
            return Err("native Codex event resume identity is invalid".into());
        }
        let directory = path.parent().ok_or("native event directory missing")?;
        std::fs::create_dir_all(directory)?;
        if is_reparse(&std::fs::symlink_metadata(directory)?) {
            return Err("native event directory cannot be a symlink".into());
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow readers while denying replacement/deletion of the live log.
            options.share_mode(1);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let header = Header {
            schema_version: if provider.is_some() {
                ACP_SCHEMA
            } else {
                SCHEMA
            }
            .into(),
            run_id: run_id.into(),
            resumed_session_id: native_identifier((!resume.is_empty()).then_some(resume)),
            runtime_provider: provider.map(str::to_owned),
        };
        let mut bytes = serde_json::to_vec(&header)?;
        bytes.push(b'\n');
        FileExt::lock_exclusive(&file)?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        let unlocked = FileExt::unlock(&file);
        written?;
        unlocked?;
        let mut digest = Sha256::new();
        digest.update(&bytes);
        Ok(Self {
            path,
            file,
            run_id: run_id.into(),
            last_sequence: 0,
            bytes: bytes.len() as u64,
            digest,
            failed: false,
            thread_id: header.resumed_session_id,
            turn_id: None,
            runtime_provider: provider.map(str::to_owned),
        })
    }

    pub(crate) fn append(&mut self, mut observation: Observation) -> Result<(), Box<dyn Error>> {
        if self.failed {
            return Err("native Codex event journal is failed".into());
        }
        self.failed = true;
        if self.last_sequence >= MAX_EVENTS || !observation.valid() {
            return Err(
                "native Codex event journal refused invalid or excessive observations".into(),
            );
        }
        if let Some(thread) = &observation.native_thread_id {
            if self
                .thread_id
                .as_ref()
                .is_some_and(|previous| previous != thread)
            {
                return Err(
                    "native Codex event thread changed within the reserved invocation".into(),
                );
            }
            self.thread_id = Some(thread.clone());
        } else {
            observation.native_thread_id = self.thread_id.clone();
        }
        if let Some(turn) = &observation.native_turn_id {
            if self
                .turn_id
                .as_ref()
                .is_some_and(|previous| previous != turn)
            {
                return Err(
                    "native Codex event turn changed within the reserved invocation".into(),
                );
            }
            self.turn_id = Some(turn.clone());
        } else {
            observation.native_turn_id = self.turn_id.clone();
        }
        let event = Event {
            sequence: self.last_sequence + 1,
            observed_at: chrono::Utc::now().to_rfc3339(),
            observation,
        };
        let mut bytes = serde_json::to_vec(&event)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_LINE || self.bytes.saturating_add(bytes.len() as u64) > MAX_BYTES {
            return Err("native Codex event journal size limit exceeded".into());
        }
        FileExt::lock_exclusive(&self.file)?;
        let written = self
            .file
            .write_all(&bytes)
            .and_then(|_| self.file.sync_all());
        let unlocked = FileExt::unlock(&self.file);
        written?;
        unlocked?;
        self.digest.update(&bytes);
        self.bytes += bytes.len() as u64;
        self.last_sequence = event.sequence;
        self.failed = false;
        Ok(())
    }

    pub(crate) fn summary(&self) -> serde_json::Value {
        let mut summary = serde_json::json!({
            "schema_version":if self.runtime_provider.is_some() { ACP_SCHEMA } else { SCHEMA }, "run_id":self.run_id,
            "journal_path":self.path.to_string_lossy(),
            "last_sequence":self.last_sequence,"bytes":self.bytes,
            "sha256":format!("{:x}",self.digest.clone().finalize()),
            "sha256_scope":"complete_successful_appends",
            "durability":"sync_all_per_event","projection":"typed_metadata_and_digests_only",
            "observation_only":true,"write_failed":self.failed,
        });
        if let Some(provider) = &self.runtime_provider {
            summary["runtime_provider"] = serde_json::json!(provider);
        }
        summary
    }
}

/// Read only the existing identity, without creating directories, recovering a
/// turn or opening a provider. Shared file locks exclude a partially appended
/// last record; the caller can safely resume from next_sequence after reconnect.
pub(crate) fn read_after(
    root: &Path,
    run_id: &str,
    after_sequence: u64,
    limit: usize,
) -> Result<EventPage, Box<dyn Error>> {
    read_after_for(root, run_id, after_sequence, limit, None)
}

pub(crate) fn read_after_acp(
    root: &Path,
    run_id: &str,
    provider: &str,
    after_sequence: u64,
    limit: usize,
) -> Result<EventPage, Box<dyn Error>> {
    read_after_for(root, run_id, after_sequence, limit, Some(provider))
}

fn read_after_for(
    root: &Path,
    run_id: &str,
    after_sequence: u64,
    limit: usize,
    provider: Option<&str>,
) -> Result<EventPage, Box<dyn Error>> {
    if limit == 0 || limit > MAX_PAGE {
        return Err("native event page limit must be between 1 and 500".into());
    }
    let path = journal_path_for(root, run_id, provider)?;
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.is_file() || is_reparse(&metadata) || metadata.len() > MAX_BYTES {
        return Err("native Codex event journal is not an ordinary bounded file".into());
    }
    let file = File::open(&path)?;
    FileExt::lock_shared(&file)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    if !read_line(&mut reader, &mut line)? {
        return Err("native Codex event journal header missing".into());
    }
    let header: Header = serde_json::from_slice(&line)?;
    if header.schema_version
        != if provider.is_some() {
            ACP_SCHEMA
        } else {
            SCHEMA
        }
        || header.run_id != run_id
        || header.runtime_provider.as_deref() != provider
        || header
            .resumed_session_id
            .as_deref()
            .is_some_and(|id| native_identifier(Some(id)).is_none())
    {
        return Err("native Codex event journal identity mismatch".into());
    }
    let mut page = EventPage {
        schema_version: if provider.is_some() {
            ACP_SCHEMA
        } else {
            SCHEMA
        }
        .into(),
        run_id: run_id.into(),
        after_sequence,
        next_sequence: after_sequence,
        last_sequence: 0,
        has_more: false,
        events: Vec::new(),
        runtime_provider: provider.map(str::to_owned),
        evidence: None,
    };
    let mut bytes_read = line.len() as u64;
    let mut thread_id = header.resumed_session_id;
    let mut turn_id: Option<String> = None;
    let mut evidence = EvidenceAccumulator::default();
    while read_line(&mut reader, &mut line)? {
        bytes_read = bytes_read.saturating_add(line.len() as u64);
        let event: Event = serde_json::from_slice(&line)?;
        if event.sequence != page.last_sequence + 1
            || event.sequence > MAX_EVENTS
            || bytes_read > MAX_BYTES
            || !event.observation.valid()
            || chrono::DateTime::parse_from_rfc3339(&event.observed_at).is_err()
        {
            return Err("native Codex event journal sequence or projection invalid".into());
        }
        for (bound, observed) in [
            (&mut thread_id, &event.observation.native_thread_id),
            (&mut turn_id, &event.observation.native_turn_id),
        ] {
            if let Some(observed) = observed {
                if bound.as_ref().is_some_and(|prior| prior != observed) {
                    return Err("native Codex event journal native identity changed".into());
                }
                *bound = Some(observed.clone());
            }
        }
        page.last_sequence = event.sequence;
        evidence.observe(&event.observation);
        if event.sequence > after_sequence {
            if page.events.len() < limit {
                page.next_sequence = event.sequence;
                page.events.push(event);
            } else {
                page.has_more = true;
            }
        }
    }
    if after_sequence > page.last_sequence {
        return Err("native Codex event cursor exceeds its journal".into());
    }
    page.evidence = Some(evidence.finish(page.last_sequence, thread_id, turn_id));
    if provider.is_some() {
        if let Some(evidence) = &mut page.evidence {
            evidence.schema_version = "acp_native_evidence.v1".into();
        }
    }
    Ok(page)
}

fn is_reparse(metadata: &std::fs::Metadata) -> bool {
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

fn read_line(reader: &mut BufReader<File>, line: &mut Vec<u8>) -> Result<bool, Box<dyn Error>> {
    line.clear();
    let count = (&mut *reader)
        .take((MAX_LINE + 1) as u64)
        .read_until(b'\n', line)?;
    if count == 0 {
        return Ok(false);
    }
    if count > MAX_LINE || line.last() != Some(&b'\n') {
        return Err("native Codex event journal contains an incomplete or excessive record".into());
    }
    Ok(true)
}

/// Hash the already-bounded protocol stream as serde consumes it, including
/// skipped large output fields. No second JSON tree or raw transcript is kept.
pub(crate) struct DigestReader<'a> {
    inner: &'a mut dyn Read,
    digest: Sha256,
    bytes: u64,
}

impl<'a> DigestReader<'a> {
    pub(crate) fn new(inner: &'a mut dyn Read) -> Self {
        Self {
            inner,
            digest: Sha256::new(),
            bytes: 0,
        }
    }
    pub(crate) fn finish(self) -> ContentDigest {
        ContentDigest {
            sha256: format!("{:x}", self.digest.finalize()),
            bytes: self.bytes,
        }
    }
}

impl Read for DigestReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.digest.update(&buffer[..count]);
        self.bytes = self.bytes.saturating_add(count as u64);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codex-native-events-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }
    fn observation() -> Observation {
        Observation {
            event_kind: EventKind::ItemCompleted,
            item_kind: Some(ItemKind::CommandExecution),
            status: Some(ItemStatus::Completed),
            native_thread_id: Some("thread-1".into()),
            native_turn_id: None,
            native_item_id: Some("item_0".into()),
            exit_code: Some(0),
            command: Some(ContentDigest::of(b"node --test")),
            record: ContentDigest::of(b"synthetic-native-record"),
        }
    }

    fn protocol_observation(kind: EventKind) -> Observation {
        Observation {
            event_kind: kind,
            item_kind: None,
            status: None,
            native_thread_id: Some("thread-1".into()),
            native_turn_id: Some("turn-1".into()),
            native_item_id: None,
            exit_code: None,
            command: None,
            record: ContentDigest::of(b"private protocol text must not escape"),
        }
    }

    #[test]
    fn evidence_empty_journal_is_not_proof_of_non_delivery_or_safe_retry() {
        let root = root();
        let journal = Journal::begin(&root, "run:step:1", "thread-1").unwrap();
        let evidence = read_after(&root, "run:step:1", 0, 1)
            .unwrap()
            .evidence
            .unwrap();
        assert_eq!(evidence.observed_through_sequence, 0);
        assert_eq!(evidence.native_thread_id.as_deref(), Some("thread-1"));
        assert_eq!(evidence.terminal_observation, "not_observed");
        assert!(!evidence.turn_started_observed);
        assert!(!evidence.automatic_retry_allowed);
        assert!(!evidence.native_stop_proven);
        assert!(!evidence.business_completion_proven);
        assert_eq!(journal.last_sequence, 0);
    }

    #[test]
    fn evidence_covers_the_entire_locked_journal_independent_of_page_cursor() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        journal
            .append(protocol_observation(EventKind::TurnStarted))
            .unwrap();
        for index in 0..25 {
            let mut command = observation();
            command.event_kind = EventKind::ItemStarted;
            command.status = Some(ItemStatus::InProgress);
            command.native_item_id = Some(format!("command_{index:02}"));
            journal.append(command).unwrap();
        }
        let mut completed = observation();
        completed.native_item_id = Some("command_00".into());
        journal.append(completed).unwrap();
        journal
            .append(protocol_observation(EventKind::TurnCompleted))
            .unwrap();
        let bytes_before = std::fs::read(&journal.path).unwrap();
        let first = read_after(&root, "run:step:1", 0, 1).unwrap();
        let empty_tail = read_after(&root, "run:step:1", 28, 1).unwrap();
        assert!(first.has_more);
        assert_eq!(first.next_sequence, 1);
        assert!(empty_tail.events.is_empty());
        assert_eq!(first.evidence, empty_tail.evidence);
        let evidence = first.evidence.unwrap();
        assert_eq!(evidence.observed_through_sequence, 28);
        assert_eq!(evidence.terminal_observation, "completed");
        assert_eq!(evidence.native_turn_id.as_deref(), Some("turn-1"));
        assert_eq!(evidence.unfinished_command_count, 24);
        assert_eq!(evidence.unfinished_command_ids.len(), 20);
        assert!(evidence.unfinished_command_ids_truncated);
        assert!(!evidence
            .unfinished_command_ids
            .contains(&"command_00".into()));
        assert!(!evidence.native_stop_proven);
        assert!(!evidence.business_completion_proven);
        assert!(!evidence.automatic_retry_allowed);
        let exported = serde_json::to_string(&evidence).unwrap();
        assert!(!exported.contains("private protocol text"));
        assert!(!exported.contains("node --test"));
        assert!(!exported.contains("journal_path"));
        assert_eq!(std::fs::read(&journal.path).unwrap(), bytes_before);
    }

    #[test]
    fn evidence_retains_failed_and_multiple_terminals_without_claiming_shutdown() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        journal
            .append(protocol_observation(EventKind::TurnFailed))
            .unwrap();
        let failed = read_after(&root, "run:step:1", 0, 1)
            .unwrap()
            .evidence
            .unwrap();
        assert_eq!(failed.terminal_observation, "failed");
        assert_eq!(failed.terminal_event_count, 1);
        assert!(!failed.native_stop_proven);
        journal.append(observation()).unwrap();
        journal
            .append(protocol_observation(EventKind::TurnCompleted))
            .unwrap();
        let multiple = read_after(&root, "run:step:1", 0, 1)
            .unwrap()
            .evidence
            .unwrap();
        assert_eq!(multiple.terminal_observation, "multiple_observed");
        assert_eq!(multiple.terminal_event_count, 2);
        assert_eq!(multiple.events_after_terminal, 2);
        assert!(!multiple.business_completion_proven);
        assert!(!multiple.automatic_retry_allowed);
    }

    #[test]
    fn evidence_pairs_command_updates_and_reports_unidentified_observations() {
        let mut evidence = EvidenceAccumulator::default();
        let mut command = observation();
        command.event_kind = EventKind::ItemStarted;
        command.status = Some(ItemStatus::InProgress);
        evidence.observe(&command);
        command.event_kind = EventKind::ItemUpdated;
        evidence.observe(&command);
        assert_eq!(evidence.unfinished_commands.len(), 1);
        for status in [
            ItemStatus::Failed,
            ItemStatus::Declined,
            ItemStatus::Completed,
        ] {
            command.event_kind = EventKind::ItemStarted;
            command.status = Some(ItemStatus::InProgress);
            evidence.observe(&command);
            command.event_kind = EventKind::ItemUpdated;
            command.status = Some(status);
            evidence.observe(&command);
            assert!(evidence.unfinished_commands.is_empty());
        }
        command.native_item_id = None;
        evidence.observe(&command);
        evidence.observe(&protocol_observation(EventKind::Error));
        let summary = evidence.finish(10, None, None);
        assert_eq!(summary.unidentified_command_observations, 1);
        assert_eq!(summary.terminal_observation, "not_observed");
        assert!(!summary.native_stop_proven);
    }

    #[test]
    fn historical_pages_do_not_invent_an_evidence_summary_when_deserialized() {
        let page: EventPage = serde_json::from_value(serde_json::json!({
            "schema_version":SCHEMA,"run_id":"run:step:1","after_sequence":0,
            "next_sequence":0,"last_sequence":0,"has_more":false,"events":[]
        }))
        .unwrap();
        assert!(page.evidence.is_none());
    }

    #[test]
    fn native_event_journal_persists_ordered_pages_and_command_exit_facts() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        journal.append(observation()).unwrap();
        let mut second = observation();
        second.exit_code = Some(7);
        second.native_item_id = Some("item_1".into());
        journal.append(second).unwrap();
        let summary = journal.summary();
        assert_eq!(summary["last_sequence"], 2);
        let first = read_after(&root, "run:step:1", 0, 1).unwrap();
        assert_eq!(first.next_sequence, 1);
        assert!(first.has_more);
        assert_eq!(first.events[0].observation.exit_code, Some(0));
        drop(journal);
        let next = read_after(&root, "run:step:1", first.next_sequence, 500).unwrap();
        assert_eq!(next.last_sequence, 2);
        assert_eq!(next.events[0].observation.exit_code, Some(7));
        assert!(!next.has_more);
        assert_eq!(
            next.events[0].observation.command,
            Some(ContentDigest::of(b"node --test"))
        );
    }
    #[test]
    fn native_event_journal_never_recreates_or_truncates_an_existing_identity() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        journal.append(observation()).unwrap();
        let path = journal.path.clone();
        drop(journal);
        let before = std::fs::read(&path).unwrap();
        assert!(Journal::begin(&root, "run:step:1", "").is_err());
        assert!(Journal::begin(&root, "run:step:1", "different-session").is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
    #[test]
    fn native_event_journal_rejects_truncation_corruption_and_foreign_identity() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        journal.append(observation()).unwrap();
        let path = journal.path.clone();
        drop(journal);
        let original = std::fs::read_to_string(&path).unwrap();
        for corrupt in [
            original.replace("\"sequence\":1", "\"sequence\":3"),
            original.trim_end().into(),
            original.replace("run:step:1", "run:step:2"),
        ] {
            std::fs::write(&path, corrupt).unwrap();
            assert!(read_after(&root, "run:step:1", 0, 1).is_err());
        }
    }
    #[test]
    fn native_event_journal_enforces_bounds_and_readers_have_no_creation_side_effect() {
        let root = root();
        assert!(read_after(&root, "absent", 0, 1).is_err());
        assert!(!root.join("native-events").exists());
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        for limit in [0, MAX_PAGE + 1] {
            assert!(read_after(&root, "run:step:1", 0, limit).is_err());
        }
        assert!(read_after(&root, "run:step:1", 1, 1).is_err());
        journal.last_sequence = MAX_EVENTS;
        assert!(journal.append(observation()).is_err());
        journal.last_sequence = 0;
        journal.failed = false;
        journal.bytes = MAX_BYTES;
        assert!(journal.append(observation()).is_err());
        assert_eq!(
            read_after(&root, "run:step:1", 0, 1).unwrap().last_sequence,
            0
        );
    }
    #[test]
    fn native_event_journal_refuses_thread_switch_and_invalid_projection() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "thread-1").unwrap();
        let mut foreign = observation();
        foreign.native_thread_id = Some("thread-2".into());
        assert!(journal.append(foreign).is_err());
        assert!(journal.append(observation()).is_err());
        let mut journal = Journal::begin(&root, "other:step:1", "").unwrap();
        let mut invalid = observation();
        invalid.record.sha256 = "not-a-digest".into();
        assert!(journal.append(invalid).is_err());
        assert!(journal.summary()["write_failed"].as_bool().unwrap());
        let mut journal = Journal::begin(&root, "third:step:1", "").unwrap();
        journal.append(observation()).unwrap();
        assert_eq!(journal.last_sequence, 1);
    }

    #[test]
    fn native_event_journal_write_failure_is_visible_and_cannot_resume_appending() {
        let root = root();
        let mut journal = Journal::begin(&root, "run:step:1", "").unwrap();
        let read_only = File::open(&journal.path).unwrap();
        journal.file = read_only;
        assert!(journal.append(observation()).is_err());
        assert_eq!(journal.summary()["write_failed"], true);
        assert_eq!(journal.last_sequence, 0);
        assert!(journal.append(observation()).is_err());
        assert_eq!(
            read_after(&root, "run:step:1", 0, 1).unwrap().last_sequence,
            0
        );
    }
    #[test]
    fn native_event_digest_reader_hashes_skipped_large_output_without_persisting_text() {
        let bytes = vec![b'x'; 2 * 1024 * 1024];
        let mut input = bytes.as_slice();
        let mut digest = DigestReader::new(&mut input);
        std::io::copy(&mut digest, &mut std::io::sink()).unwrap();
        assert_eq!(digest.finish(), ContentDigest::of(&bytes));
    }
}
