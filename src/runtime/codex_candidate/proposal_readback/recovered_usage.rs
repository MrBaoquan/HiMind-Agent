//! Read-only recovery from the exact rollout returned by attested thread/read.
//! Resume's replay notification is deliberately not a usage authority: upstream
//! can assign its last cached count to a fallback turn. No send/store/apply API
//! is imported here, and this evidence cannot construct any execution permit.
use super::{proposal_digest, History, Observation};
use crate::store::local_runs::mission_proposals::MissionProposalTokenTotals;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

const INVALID: &str = "CODEX_PROPOSAL_RECOVERED_USAGE_INVALID";
const UNSUPPORTED: &str = "CODEX_PROPOSAL_RECOVERED_ROLLOUT_UNSUPPORTED";
const MAX_ROLLOUT: usize = 16 * 1024 * 1024;
const MAX_LINE: usize = 2 * 1024 * 1024;
const MAX_LINES: usize = 4096;

/// Private, non-serializable, non-cloneable evidence. This is not a live usage
/// seal and does not mutate the proposal receipt or make its owner send-capable.
struct RecoveredUsage {
    native_turn_id: String,
    proposal_sha256: String,
    totals: MissionProposalTokenTotals,
    _rollout_sha256: String,
}

pub(crate) struct RecoveredReadback<'a> {
    history: History<'a>,
    recovered: Option<RecoveredUsage>,
}

impl RecoveredReadback<'_> {
    pub(crate) fn binding(
        &self,
    ) -> &crate::store::local_runs::mission_proposals::MissionProposalBinding {
        &self.history.receipt.binding
    }

    /// Only a qualified completion exposes the original turn and answer digest.
    /// The ledger must accept this typed object, never these primitives alone.
    pub(crate) fn completed_identity(&self) -> Result<Option<(&str, &str)>, &'static str> {
        let Observation::Completed { turn_id, proposal } = self.history.observe()? else {
            return Ok(None);
        };
        if self.qualified_usage()?.is_none() {
            return Ok(None);
        }
        let digest = self
            .recovered
            .as_ref()
            .map(|usage| usage.proposal_sha256.as_str())
            .or_else(|| {
                self.history
                    .receipt
                    .usage
                    .as_ref()
                    .map(|usage| usage.proposal_sha256.as_str())
            })
            .ok_or(INVALID)?;
        if digest != proposal_digest(proposal) {
            return Err(INVALID);
        }
        Ok(Some((turn_id, digest)))
    }

    pub(in crate::runtime::codex_candidate) fn history(&self) -> &History<'_> {
        &self.history
    }

    pub(crate) fn qualified_usage(
        &self,
    ) -> Result<Option<MissionProposalTokenTotals>, &'static str> {
        let live = self.history.qualified_usage()?;
        let Some(recovered) = &self.recovered else {
            return Ok(live);
        };
        match self.history.observe()? {
            Observation::Completed { turn_id, proposal }
                if recovered.native_turn_id == turn_id
                    && recovered.proposal_sha256 == proposal_digest(proposal)
                    && live.is_none_or(|totals| totals == recovered.totals) =>
            {
                Ok(Some(recovered.totals))
            }
            _ => Err(INVALID),
        }
    }
}

pub(in crate::runtime::codex_candidate) fn recover<'a>(
    history: History<'a>,
) -> Result<RecoveredReadback<'a>, String> {
    // Existing sealed live evidence still uses its exact-answer check. Failed,
    // missing and in-progress history cannot become recovery-eligible here.
    let recovered = if history.qualified_usage().map_err(str::to_owned)?.is_some()
        || !matches!(
            history.observe().map_err(str::to_owned)?,
            Observation::Completed { .. }
        ) {
        None
    } else {
        // c40729e v2 Thread calls this field `path`, not `rolloutPath`.
        // It comes only from the same attested process's thread/read response.
        let path = history
            .metadata
            .pointer("/thread/path")
            .and_then(Value::as_str)
            .filter(|value| value.len() <= 32768)
            .ok_or(UNSUPPORTED)?;
        let bytes = pinned_bytes(Path::new(path))?;
        decode(&history, &bytes).map_err(str::to_owned)?
    };
    Ok(RecoveredReadback { history, recovered })
}

#[cfg(windows)]
fn pinned_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    };
    if !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || path.extension().and_then(|value| value.to_str()) != Some("jsonl")
    {
        return Err(UNSUPPORTED.into());
    }
    let parent = path.parent().ok_or(UNSUPPORTED)?;
    let mut guards = Vec::new();
    for directory in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let guard = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(directory)
            .map_err(|_| INVALID)?;
        let metadata = guard.metadata().map_err(|_| INVALID)?;
        if !metadata.is_dir() || crate::runtime::codex_candidate::is_link(&metadata) {
            return Err(INVALID.into());
        }
        guards.push(guard);
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| INVALID)?;
    let metadata = file.metadata().map_err(|_| INVALID)?;
    if !metadata.is_file()
        || crate::runtime::codex_candidate::is_link(&metadata)
        || metadata.len() > MAX_ROLLOUT as u64
    {
        return Err(INVALID.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_ROLLOUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)?;
    if bytes.len() > MAX_ROLLOUT {
        return Err(INVALID.into());
    }
    // All ancestor handles deny replacement, deletion and mutation through the
    // read. No HOME walk, session search, decompression or native resume occurs.
    drop(guards);
    Ok(bytes)
}

#[cfg(not(windows))]
fn pinned_bytes(_path: &Path) -> Result<Vec<u8>, String> {
    Err(UNSUPPORTED.into())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters([u64; 6]);

impl Counters {
    fn read(value: &Value) -> Result<Self, &'static str> {
        let keys = [
            "input_tokens",
            "output_tokens",
            "cached_input_tokens",
            "reasoning_output_tokens",
            "total_tokens",
            "cache_write_input_tokens",
        ];
        let mut counts = [0; 6];
        for (index, key) in keys.iter().enumerate() {
            counts[index] = match value.get(key) {
                // Official TokenUsage gives only this counter #[serde(default)].
                // Current Serialize emits it even at zero; older records may omit it.
                None if *key == "cache_write_input_tokens" => 0,
                Some(value) => value.as_u64().ok_or(INVALID)?,
                None => return Err(INVALID),
            };
        }
        let result = Self(counts);
        if !result.totals().is_valid() || counts[5] > counts[0] {
            return Err(INVALID);
        }
        Ok(result)
    }

    fn add(self, other: Self) -> Result<Self, &'static str> {
        let mut counts = [0; 6];
        for (index, value) in counts.iter_mut().enumerate() {
            *value = self.0[index].checked_add(other.0[index]).ok_or(INVALID)?;
        }
        let result = Self(counts);
        if !result.totals().is_valid() {
            return Err(INVALID);
        }
        Ok(result)
    }

    fn totals(self) -> MissionProposalTokenTotals {
        MissionProposalTokenTotals {
            input_tokens: self.0[0],
            output_tokens: self.0[1],
            cached_input_tokens: self.0[2],
            reasoning_output_tokens: self.0[3],
            total_tokens: self.0[4],
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, &'static str> {
    value.get(key).and_then(Value::as_str).ok_or(INVALID)
}

fn same_path(a: &str, b: &str) -> bool {
    use crate::workspace_registry::{normalize_path, paths_equal};
    normalize_path(a)
        .ok()
        .zip(normalize_path(b).ok())
        .is_some_and(|(a, b)| paths_equal(&a, &b))
}

fn absent(value: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .all(|key| value.get(key).is_none_or(Value::is_null))
}

// These fields are Option<String> in the fixed official schema. A missing
// diagnostic root is not authority; exact usage records still require an
// explicit original root-turn ID, and every explicit diagnostic must agree.
fn optional_id(value: &Value, key: &str, expected: &str) -> bool {
    value
        .get(key)
        .is_none_or(|value| value.is_null() || value.as_str() == Some(expected))
}

fn content(value: &Value, tag: &str) -> Result<String, &'static str> {
    let parts = value
        .get("content")
        .and_then(Value::as_array)
        .ok_or(INVALID)?;
    let mut output = String::new();
    for part in parts {
        if text(part, "type")? != tag {
            return Err(INVALID);
        }
        output.push_str(text(part, "text")?);
        if output.len() > MAX_LINE {
            return Err(INVALID);
        }
    }
    Ok(output)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RolloutMode {
    Legacy,
    Paginated,
}

impl RolloutMode {
    fn read(meta: &Value) -> Result<Self, &'static str> {
        // The official SessionMeta serde default is Legacy, not Paginated.
        match meta.get("history_mode") {
            None => Ok(Self::Legacy),
            Some(Value::String(value)) if value == "legacy" => Ok(Self::Legacy),
            Some(Value::String(value)) if value == "paginated" => Ok(Self::Paginated),
            _ => Err(UNSUPPORTED),
        }
    }
}

fn empty_optional_arrays(value: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| {
        value
            .get(key)
            .is_none_or(|value| value.is_null() || value.as_array().is_some_and(Vec::is_empty))
    })
}

fn decode(history: &History<'_>, bytes: &[u8]) -> Result<Option<RecoveredUsage>, &'static str> {
    let Observation::Completed { turn_id, proposal } = history.observe()? else {
        return Err(INVALID);
    };
    let input = history.bound_input()?.ok_or(INVALID)?;
    let binding = &history.receipt.binding;
    if bytes.is_empty() || bytes.len() > MAX_ROLLOUT || !bytes.ends_with(b"\n") {
        return Err(INVALID);
    }
    let mut meta = false;
    let mut mode = RolloutMode::Legacy;
    let (mut started, mut context, mut user, mut final_item, mut raw_final, mut complete) =
        (false, false, false, false, false, false);
    let mut responses = HashSet::new();
    let mut counters = Counters::default();
    for (index, line) in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        if index >= MAX_LINES || line.len() > MAX_LINE || complete {
            return Err(INVALID);
        }
        let row: Value = serde_json::from_slice(line).map_err(|_| INVALID)?;
        let payload = row.get("payload").ok_or(INVALID)?;
        match text(&row, "type")? {
            "session_meta" if index == 0 && !meta => {
                if text(payload, "id")? != binding.native_session_id
                    || text(payload, "session_id")? != binding.native_session_id
                    || text(payload, "model_provider")? != binding.native_provider_id
                    || !same_path(text(payload, "cwd")?, &binding.workspace_ref)
                    || !absent(
                        payload,
                        &[
                            "forked_from_id",
                            "parent_thread_id",
                            "history_base",
                            "subagent_history_start_ordinal",
                        ],
                    )
                    || payload
                        .get("attached_thread")
                        .is_some_and(|value| value.as_bool() != Some(false))
                    || payload.get("dynamic_tools").is_some_and(|value| {
                        !value.is_null() && !value.as_array().is_some_and(Vec::is_empty)
                    })
                {
                    return Err(INVALID);
                }
                mode = RolloutMode::read(payload)?;
                meta = true;
            }
            "turn_context" if meta && started && !context => {
                if !optional_id(payload, "turn_id", turn_id)
                    || !optional_id(payload, "root_turn_id", turn_id)
                    || text(payload, "model")? != binding.model
                    || !same_path(text(payload, "cwd")?, &binding.workspace_ref)
                    || text(payload, "approval_policy")? != "never"
                    || payload
                        .pointer("/sandbox_policy/type")
                        .and_then(Value::as_str)
                        != Some("read-only")
                {
                    return Err(INVALID);
                }
                context = true;
            }
            "token_usage_record" if meta && context && user => {
                for (key, expected) in [
                    ("thread_id", binding.native_session_id.as_str()),
                    ("session_id", binding.native_session_id.as_str()),
                    ("turn_id", turn_id),
                    ("root_turn_id", turn_id),
                ] {
                    if text(payload, key)? != expected {
                        return Err(INVALID);
                    }
                }
                let response = text(payload, "response_id")?;
                if !super::bounded_id(response) || !responses.insert(response.to_owned()) {
                    return Err(INVALID);
                }
                counters = counters.add(Counters::read(payload.get("usage").ok_or(INVALID)?)?)?;
                // First cumulative prefix must equal the first exact response;
                // every following prefix must equal our own checked sum. This
                // excludes stale/unobserved earlier usage and double counting.
                if Counters::read(payload.get("turn_token_usage").ok_or(INVALID)?)? != counters
                    || Counters::read(payload.get("thread_token_usage").ok_or(INVALID)?)?
                        != counters
                {
                    return Err(INVALID);
                }
            }
            "event_msg" if meta => match text(payload, "type")? {
                "task_started" if !started => {
                    if text(payload, "turn_id")? != turn_id
                        || !optional_id(payload, "root_turn_id", turn_id)
                    {
                        return Err(INVALID);
                    }
                    started = true;
                }
                "thread_settings_applied" if started => {
                    let settings = payload.get("thread_settings").ok_or(INVALID)?;
                    if text(payload, "thread_id")? != binding.native_session_id
                        || text(settings, "model")? != binding.model
                        || text(settings, "model_provider_id")? != binding.native_provider_id
                        || text(settings, "approval_policy")? != "never"
                        || !same_path(text(settings, "cwd")?, &binding.workspace_ref)
                    {
                        return Err(INVALID);
                    }
                }
                // rollout::policy persists only these legacy presentation
                // events in Legacy mode; their matching ItemCompleted is not
                // durable. Exact client ID/text plus the sole original turn
                // and raw assistant answer remain mandatory.
                "user_message" if mode == RolloutMode::Legacy && context && !user => {
                    if text(payload, "client_id")? != binding.native_input_id
                        || text(payload, "message")? != input
                        || !empty_optional_arrays(
                            payload,
                            &[
                                "images",
                                "image_details",
                                "file_ids",
                                "file_id_details",
                                "image_order",
                                "local_images",
                                "local_image_details",
                                "audio",
                                "audio_references",
                                "audio_order",
                                "local_audio",
                                "text_elements",
                            ],
                        )
                    {
                        return Err(INVALID);
                    }
                    user = true;
                }
                "agent_message" if mode == RolloutMode::Legacy && user && !final_item => {
                    match payload.get("phase").and_then(Value::as_str) {
                        Some("commentary") => {
                            text(payload, "message")?;
                        }
                        Some("final_answer") if text(payload, "message")? == proposal => {
                            final_item = true
                        }
                        None if super::is_unphased_padding(
                            payload.get("phase"),
                            payload.get("message").and_then(Value::as_str),
                        ) => {}
                        _ => return Err(INVALID),
                    }
                }
                "agent_reasoning" | "agent_reasoning_raw_content"
                    if mode == RolloutMode::Legacy && user && !final_item =>
                {
                    text(payload, "text")?;
                }
                // Paginated history suppresses the legacy events and persists
                // completed TurnItems. ItemStarted is transient in both modes.
                "item_completed" if mode == RolloutMode::Paginated && context => {
                    if text(payload, "thread_id")? != binding.native_session_id
                        || text(payload, "turn_id")? != turn_id
                    {
                        return Err(INVALID);
                    }
                    let item = payload.get("item").ok_or(INVALID)?;
                    match text(item, "type")? {
                        "UserMessage" if !user => {
                            if text(item, "client_id")? != binding.native_input_id
                                || content(item, "text")? != input
                            {
                                return Err(INVALID);
                            }
                            user = true;
                        }
                        "AgentMessage" if user && !final_item => {
                            match item.get("phase").and_then(Value::as_str) {
                                Some("commentary") => {}
                                Some("final_answer") if content(item, "Text")? == proposal => {
                                    final_item = true
                                }
                                None if super::is_unphased_padding(
                                    item.get("phase"),
                                    content(item, "Text").ok().as_deref(),
                                ) => {}
                                _ => return Err(INVALID),
                            }
                        }
                        "Reasoning" if user && !final_item => {}
                        _ => return Err(UNSUPPORTED),
                    }
                }
                "token_count" if user => {
                    // This event is never the authority. When present its total
                    // must agree with the exact response records already seen.
                    if let Some(info) = payload.get("info").filter(|value| !value.is_null()) {
                        if Counters::read(info.get("total_token_usage").ok_or(INVALID)?)?
                            != counters
                            || responses.is_empty()
                        {
                            return Err(INVALID);
                        }
                    }
                }
                "task_complete" if user && final_item && raw_final => {
                    if text(payload, "turn_id")? != turn_id
                        || !optional_id(payload, "root_turn_id", turn_id)
                        || !absent(payload, &["error"])
                        || text(payload, "last_agent_message")? != proposal
                    {
                        return Err(INVALID);
                    }
                    complete = true;
                }
                _ => return Err(UNSUPPORTED),
            },
            "response_item" if meta && started => match text(payload, "type")? {
                "message" => match text(payload, "role")? {
                    "system" | "developer" | "user" if !raw_final => {}
                    "assistant" if user && !raw_final => match payload
                        .get("phase")
                        .and_then(Value::as_str)
                    {
                        Some("commentary") => {}
                        Some("final_answer") if content(payload, "output_text")? == proposal => {
                            raw_final = true
                        }
                        None if !final_item
                            && super::is_unphased_padding(
                                payload.get("phase"),
                                content(payload, "output_text").ok().as_deref(),
                            ) => {}
                        _ => return Err(INVALID),
                    },
                    _ => return Err(UNSUPPORTED),
                },
                "reasoning" if user && !raw_final => {}
                "additional_tools"
                    if !user
                        && payload
                            .get("tools")
                            .and_then(Value::as_array)
                            .is_some_and(Vec::is_empty) => {}
                _ => return Err(UNSUPPORTED),
            },
            "world_state" if meta && started && !user => {}
            "dynamic_tools_updated"
                if meta
                    && !user
                    && text(payload, "thread_id")? == binding.native_session_id
                    && payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .is_some_and(Vec::is_empty) => {}
            _ => return Err(UNSUPPORTED),
        }
    }
    if !complete {
        return Err(INVALID);
    }
    if responses.is_empty() {
        return Ok(None);
    }
    Ok(Some(RecoveredUsage {
        native_turn_id: turn_id.to_owned(),
        proposal_sha256: proposal_digest(proposal),
        totals: counters.totals(),
        _rollout_sha256: proposal_digest(std::str::from_utf8(bytes).map_err(|_| INVALID)?),
    }))
}

/// Store tests exercise the real strict decoder, without native/file authority.
/// This symbol is absent from production and cannot bypass qualification.
#[cfg(test)]
pub(crate) fn test_unsealed_readback<'a>(
    receipt: &'a crate::store::local_runs::mission_proposals::MissionProposalReadback,
    input: &str,
    state: &str,
) -> RecoveredReadback<'a> {
    let binding = &receipt.binding;
    let turn = receipt
        .observation
        .accepted_turn_id
        .as_deref()
        .unwrap_or("turn-1");
    RecoveredReadback {
        history: History {
            receipt,
            metadata: serde_json::json!({"thread":{"id":binding.native_session_id,"cwd":binding.workspace_ref}}),
            turns: serde_json::json!({"nextCursor":null,"data":[{"id":turn,"status":state,"itemsView":"full","items":[
                {"type":"userMessage","id":"fixture-user","clientId":binding.native_input_id,"content":[{"type":"text","text":input,"text_elements":[]}]}]}]}),
        },
        recovered: None,
    }
}

#[cfg(test)]
pub(crate) fn test_completed_readback<'a>(
    receipt: &'a crate::store::local_runs::mission_proposals::MissionProposalReadback,
    input: &str,
    proposal: &str,
    totals: MissionProposalTokenTotals,
) -> RecoveredReadback<'a> {
    use serde_json::json;
    let binding = &receipt.binding;
    let turn = receipt
        .observation
        .accepted_turn_id
        .as_deref()
        .unwrap_or("turn-1");
    let thread = &binding.native_session_id;
    let workspace = &binding.workspace_ref;
    let history = History {
        receipt,
        metadata: json!({"thread":{"id":thread,"cwd":workspace}}),
        turns: json!({"nextCursor":null,"data":[{"id":turn,"status":"completed","itemsView":"full","items":[
            {"type":"userMessage","id":"fixture-user","clientId":binding.native_input_id,"content":[{"type":"text","text":input,"text_elements":[]}]},
            {"type":"agentMessage","id":"fixture-final","phase":"final_answer","text":proposal}]}]}),
    };
    let usage = json!({"input_tokens":totals.input_tokens,"output_tokens":totals.output_tokens,
        "cached_input_tokens":totals.cached_input_tokens,"reasoning_output_tokens":totals.reasoning_output_tokens,
        "total_tokens":totals.total_tokens,"cache_write_input_tokens":0});
    let rows = [
        json!({"type":"session_meta","payload":{"id":thread,"session_id":thread,"cwd":workspace,"model_provider":binding.native_provider_id,"history_mode":"paginated"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
        json!({"type":"turn_context","payload":{"turn_id":turn,"cwd":workspace,"model":binding.model,"approval_policy":"never","sandbox_policy":{"type":"read-only"}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":turn,"item":{"type":"UserMessage","client_id":binding.native_input_id,"content":[{"type":"text","text":input}]}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":turn,"item":{"type":"AgentMessage","phase":"final_answer","content":[{"type":"Text","text":proposal}]}}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":proposal}]}}),
        json!({"type":"token_usage_record","payload":{"thread_id":thread,"session_id":thread,"turn_id":turn,"root_turn_id":turn,"response_id":"test-exact-response","usage":usage,"turn_token_usage":usage,"thread_token_usage":usage}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,"last_agent_message":proposal}}),
    ];
    let bytes = rows
        .iter()
        .map(|row| format!("{}\n", serde_json::to_string(row).expect("test JSON")))
        .collect::<String>()
        .into_bytes();
    let recovered = decode(&history, &bytes).expect("strict recovered test evidence");
    assert!(recovered.is_some(), "fixture must contain exact counters");
    RecoveredReadback { history, recovered }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::local_runs::mission_proposals::{
        MissionProposalBinding, MissionProposalObservation, MissionProposalReadback,
    };
    use serde_json::json;

    const THREAD: &str = "owned-thread";
    const TURN: &str = "owned-turn";
    const REQUEST: &str = "owned-request";
    const WORKSPACE: &str = "C:/HiMind fixture/candidate";
    const INPUT: &str = "Return the original proposal.\n";
    const ANSWER: &str = "{\"edits\":[]}";

    fn receipt() -> MissionProposalReadback {
        let hash = "a".repeat(64);
        MissionProposalReadback {
            binding: MissionProposalBinding {
                run_id: "run".into(),
                step_id: "implement".into(),
                attempt: 1,
                mission_id: "mission".into(),
                occurrence_id: "occurrence".into(),
                mission_plan_sha256: hash.clone(),
                workflow_plan_digest: format!("sha256:{hash}"),
                workspace_ref: WORKSPACE.into(),
                workspace_claim_sha256: hash.clone(),
                relative_file: "src/file.rs".into(),
                base_sha256: hash.clone(),
                input_sha256: proposal_digest(INPUT),
                provider: "personal.codex".into(),
                instance_id: "instance".into(),
                native_provider_id: "provider".into(),
                native_config_sha256: hash.clone(),
                model: "gpt-6.1-sol".into(),
                native_session_id: THREAD.into(),
                native_input_id: REQUEST.into(),
                scope_sha256: None,
                pinned_scope_sha256: None,
                host_descriptor_sha256: None,
                purpose: None,
                readonly_review_packet_sha256: None,
            },
            observation: MissionProposalObservation {
                binding_sha256: hash,
                accepted_turn_id: Some(TURN.into()),
                terminal_sha256: None,
                target_sha256: None,
            },
            usage: None,
            frozen_sparse: None,
        }
    }

    fn history(receipt: &MissionProposalReadback) -> History<'_> {
        History {
            receipt,
            metadata: json!({"thread":{"id":THREAD,"cwd":WORKSPACE,"path":"C:/exact/rollout.jsonl"}}),
            turns: json!({"nextCursor":null,"data":[{"id":TURN,"status":"completed","itemsView":"full","items":[
                {"type":"userMessage","id":"user","clientId":REQUEST,"content":[{"type":"text","text":INPUT,"text_elements":[]}]},
                {"type":"agentMessage","id":"answer","phase":"final_answer","text":ANSWER}]}]}),
        }
    }

    fn counters(input: u64, output: u64) -> Value {
        json!({"input_tokens":input,"output_tokens":output,"cached_input_tokens":0,
            "reasoning_output_tokens":0,"total_tokens":input+output,"cache_write_input_tokens":0})
    }

    fn record(id: &str, usage: Value, cumulative: Value) -> Value {
        json!({"type":"token_usage_record","payload":{"thread_id":THREAD,"session_id":THREAD,
            "turn_id":TURN,"root_turn_id":TURN,"response_id":id,"usage":usage,
            "turn_token_usage":cumulative,"thread_token_usage":cumulative}})
    }

    fn rows() -> Vec<Value> {
        vec![
            json!({"type":"session_meta","payload":{"id":THREAD,"session_id":THREAD,"cwd":WORKSPACE,"model_provider":"provider","history_mode":"paginated"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":TURN,"root_turn_id":TURN}}),
            json!({"type":"turn_context","payload":{"turn_id":TURN,"root_turn_id":TURN,"cwd":WORKSPACE,
                "model":"gpt-6.1-sol","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD,"turn_id":TURN,
                "item":{"type":"UserMessage","id":"user","client_id":REQUEST,"content":[{"type":"text","text":INPUT}]}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD,"turn_id":TURN,
                "item":{"type":"AgentMessage","id":"answer","phase":"final_answer","content":[{"type":"Text","text":ANSWER}]}}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer",
                "content":[{"type":"output_text","text":ANSWER}]}}),
            record("response-1", counters(9, 4), counters(9, 4)),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":counters(9,4),
                "last_token_usage":counters(1,1)}}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":TURN,"root_turn_id":TURN,"last_agent_message":ANSWER}}),
        ]
    }

    fn encode(rows: &[Value]) -> Vec<u8> {
        rows.iter()
            .map(|row| format!("{}\n", serde_json::to_string(row).unwrap()))
            .collect::<String>()
            .into_bytes()
    }

    fn recovered(rows: &[Value]) -> Result<Option<MissionProposalTokenTotals>, &'static str> {
        let receipt = receipt();
        decode(&history(&receipt), &encode(rows)).map(|value| value.map(|evidence| evidence.totals))
    }

    fn legacy_rows() -> Vec<Value> {
        let mut rows = rows();
        rows[0]["payload"]["history_mode"] = json!("legacy");
        rows[3] = json!({"type":"event_msg","payload":{"type":"user_message",
            "client_id":REQUEST,"message":INPUT,"images":[],"local_images":[],
            "audio":[],"local_audio":[],"text_elements":[]}});
        rows[4] = json!({"type":"event_msg","payload":{"type":"agent_message",
            "phase":"final_answer","message":ANSWER}});
        rows
    }

    #[test]
    fn recovered_usage_ignores_only_bounded_unphased_padding_before_explicit_final() {
        for legacy in [false, true] {
            let original = if legacy { legacy_rows() } else { rows() };
            let item = if legacy {
                json!({"type":"event_msg","payload":{"type":"agent_message","phase":null,"message":" \n\t"}})
            } else {
                json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD,"turn_id":TURN,
                    "item":{"type":"AgentMessage","id":"padding","phase":null,"content":[{"type":"Text","text":" \n\t"}]}}})
            };
            let raw = json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":null,
                "content":[{"type":"output_text","text":" \n\t"}]}});
            for omitted in [false, true] {
                let mut item = item.clone();
                let mut raw = raw.clone();
                if omitted {
                    if legacy {
                        item["payload"].as_object_mut().unwrap().remove("phase");
                    } else {
                        item["payload"]["item"]
                            .as_object_mut()
                            .unwrap()
                            .remove("phase");
                    }
                    raw["payload"].as_object_mut().unwrap().remove("phase");
                }
                let mut padded = original.clone();
                padded.splice(4..4, [item.clone(), raw.clone()]);
                assert_eq!(recovered(&padded).unwrap().unwrap().total_tokens, 13);
                for row in [4, 5] {
                    let mut invalid = padded.clone();
                    if row == 4 && legacy {
                        invalid[row]["payload"]["message"] = json!("not padding");
                    } else if row == 4 {
                        invalid[row]["payload"]["item"]["content"][0]["text"] =
                            json!("not padding");
                    } else {
                        invalid[row]["payload"]["content"][0]["text"] = json!("not padding");
                    }
                    assert!(recovered(&invalid).is_err());
                }
                for index in [3, 6] {
                    let mut invalid = original.clone();
                    invalid.insert(index, item.clone());
                    assert!(recovered(&invalid).is_err());
                }
                // Padding cannot replace either required explicit final.
                for index in [4, 5] {
                    let mut invalid = original.clone();
                    invalid[index] = if index == 4 {
                        item.clone()
                    } else {
                        raw.clone()
                    };
                    assert!(recovered(&invalid).is_err());
                }
            }
        }
    }

    #[test]
    fn recovered_usage_supports_actual_legacy_recorder_events_and_serde_default() {
        let mut legacy = legacy_rows();
        assert_eq!(recovered(&legacy).unwrap().unwrap().total_tokens, 13);
        legacy[0]["payload"]
            .as_object_mut()
            .unwrap()
            .remove("history_mode");
        legacy.insert(
            4,
            json!({"type":"event_msg","payload":{
            "type":"agent_reasoning","text":"review reasoning"}}),
        );
        assert_eq!(recovered(&legacy).unwrap().unwrap().total_tokens, 13);
        legacy[3]["payload"]["client_id"] = json!("foreign-request");
        assert_eq!(recovered(&legacy), Err(INVALID));
    }

    #[test]
    fn recovered_usage_rejects_mixed_history_modes_transient_items_and_legacy_media() {
        for mode in [json!("unknown"), Value::Null] {
            let mut invalid = rows();
            invalid[0]["payload"]["history_mode"] = mode;
            assert_eq!(recovered(&invalid), Err(UNSUPPORTED));
        }
        let mut mixed = rows();
        mixed[0]["payload"]["history_mode"] = json!("legacy");
        assert_eq!(recovered(&mixed), Err(UNSUPPORTED));
        let mut mixed = legacy_rows();
        mixed[0]["payload"]["history_mode"] = json!("paginated");
        assert_eq!(recovered(&mixed), Err(UNSUPPORTED));
        let mut transient = rows();
        transient.insert(
            4,
            json!({"type":"event_msg","payload":{"type":"item_started"}}),
        );
        assert_eq!(recovered(&transient), Err(UNSUPPORTED));
        let mut media = legacy_rows();
        media[3]["payload"]["images"] = json!(["forbidden-image"]);
        assert_eq!(recovered(&media), Err(INVALID));
        let mut altered = legacy_rows();
        altered[4]["payload"]["message"] = json!("different");
        assert_eq!(recovered(&altered), Err(INVALID));
    }

    #[test]
    fn recovered_usage_requires_exact_response_records_and_uses_cumulative_not_last() {
        assert_eq!(recovered(&rows()).unwrap().unwrap().total_tokens, 13);
        let mut multiple = rows();
        multiple.insert(7, record("response-2", counters(20, 3), counters(29, 7)));
        multiple[8]["payload"]["info"]["total_token_usage"] = counters(29, 7);
        assert_eq!(recovered(&multiple).unwrap().unwrap().total_tokens, 36);
        let mut defaulted = rows();
        for key in ["usage", "turn_token_usage", "thread_token_usage"] {
            defaulted[6]["payload"][key]
                .as_object_mut()
                .unwrap()
                .remove("cache_write_input_tokens");
        }
        defaulted[7]["payload"]["info"]["total_token_usage"]
            .as_object_mut()
            .unwrap()
            .remove("cache_write_input_tokens");
        assert_eq!(recovered(&defaulted).unwrap().unwrap().total_tokens, 13);
        defaulted[6]["payload"]["usage"]["cache_write_input_tokens"] = Value::Null;
        assert_eq!(recovered(&defaulted), Err(INVALID));
        let mut optional_roots = rows();
        for index in [1, 2, 8] {
            optional_roots[index]["payload"]
                .as_object_mut()
                .unwrap()
                .remove("root_turn_id");
        }
        optional_roots[2]["payload"]
            .as_object_mut()
            .unwrap()
            .remove("turn_id");
        assert_eq!(
            recovered(&optional_roots).unwrap().unwrap().total_tokens,
            13
        );
        optional_roots[2]["payload"]["root_turn_id"] = json!("foreign");
        assert_eq!(recovered(&optional_roots), Err(INVALID));
        let receipt = receipt();
        let typed = test_completed_readback(
            &receipt,
            INPUT,
            ANSWER,
            Counters::read(&counters(9, 4)).unwrap().totals(),
        );
        assert!(typed.binding() == &receipt.binding);
        assert_eq!(
            typed.completed_identity().unwrap(),
            Some((TURN, proposal_digest(ANSWER).as_str()))
        );
    }

    #[test]
    fn recovered_usage_missing_records_never_promotes_token_count_or_completed_history() {
        let mut missing = rows();
        missing.retain(|row| {
            row["type"] != "token_usage_record" && row["payload"]["type"] != "token_count"
        });
        assert_eq!(recovered(&missing), Ok(None));
        missing.insert(6, rows()[7].clone());
        assert_eq!(recovered(&missing), Err(INVALID));
    }

    #[test]
    fn recovered_usage_rejects_wrong_turn_thread_session_root_and_duplicate_response() {
        for key in ["thread_id", "turn_id", "session_id", "root_turn_id"] {
            let mut invalid = rows();
            invalid[6]["payload"][key] = json!("foreign");
            assert_eq!(recovered(&invalid), Err(INVALID));
        }
        let mut duplicate = rows();
        duplicate.insert(7, duplicate[6].clone());
        assert_eq!(recovered(&duplicate), Err(INVALID));
    }

    #[test]
    fn recovered_usage_rejects_unobserved_prefix_stale_count_or_missing_middle_response() {
        for key in ["turn_token_usage", "thread_token_usage"] {
            let mut invalid = rows();
            invalid[6]["payload"][key] = counters(10, 4);
            assert_eq!(recovered(&invalid), Err(INVALID));
        }
        let mut skipped = rows();
        skipped[6] = record("response-2", counters(20, 3), counters(29, 7));
        assert_eq!(recovered(&skipped), Err(INVALID));
        let mut stale = rows();
        stale[7]["payload"]["info"]["total_token_usage"] = counters(1, 1);
        assert_eq!(recovered(&stale), Err(INVALID));
    }

    #[test]
    fn recovered_usage_rejects_second_turn_fork_and_configuration_drift() {
        let mut second = rows();
        second.insert(3, rows()[1].clone());
        assert!(recovered(&second).is_err());
        for (index, pointer, value) in [
            (0, "/payload/forked_from_id", json!("parent")),
            (0, "/payload/model_provider", json!("other")),
            (2, "/payload/model", json!("other")),
            (2, "/payload/cwd", json!("C:/other")),
            (2, "/payload/approval_policy", json!("untrusted")),
            (
                2,
                "/payload/sandbox_policy/type",
                json!("danger-full-access"),
            ),
        ] {
            let mut invalid = rows();
            if pointer.ends_with("forked_from_id") {
                invalid[index]["payload"]["forked_from_id"] = value;
            } else {
                *invalid[index].pointer_mut(pointer).unwrap() = value;
            }
            assert_eq!(recovered(&invalid), Err(INVALID));
        }
    }

    #[test]
    fn recovered_usage_rejects_input_answer_tools_and_unknown_rollout_events() {
        for (index, pointer) in [
            (3, "/payload/item/content/0/text"),
            (4, "/payload/item/content/0/text"),
            (5, "/payload/content/0/text"),
            (8, "/payload/last_agent_message"),
        ] {
            let mut invalid = rows();
            *invalid[index].pointer_mut(pointer).unwrap() = json!("different");
            assert_eq!(recovered(&invalid), Err(INVALID));
        }
        for unknown in [
            json!({"type":"event_msg","payload":{"type":"exec_command_begin"}}),
            json!({"type":"response_item","payload":{"type":"function_call"}}),
            json!({"type":"future_record","payload":{}}),
        ] {
            let mut invalid = rows();
            invalid.insert(4, unknown);
            assert_eq!(recovered(&invalid), Err(UNSUPPORTED));
        }
    }

    #[test]
    fn recovered_usage_rechecks_full_history_before_considering_rollout() {
        let receipt = receipt();
        let mut wrong = history(&receipt);
        let second = wrong.turns["data"][0].clone();
        wrong.turns["data"].as_array_mut().unwrap().push(second);
        assert!(decode(&wrong, &encode(&rows())).is_err());
        let mut failed = history(&receipt);
        failed.turns["data"][0]["status"] = json!("failed");
        assert!(decode(&failed, &encode(&rows())).is_err());
        assert!(super::super::require_instance(
            &receipt,
            "other",
            &receipt.binding.native_config_sha256
        )
        .is_err());
        assert!(super::super::require_instance(
            &receipt,
            &receipt.binding.instance_id,
            &"b".repeat(64)
        )
        .is_err());
    }

    #[test]
    fn recovered_usage_rejects_truncation_tail_activity_and_invalid_counters() {
        let receipt = receipt();
        let history = history(&receipt);
        let mut bytes = encode(&rows());
        bytes.pop();
        assert!(decode(&history, &bytes).is_err());
        let mut tail = rows();
        tail.push(rows()[6].clone());
        assert_eq!(recovered(&tail), Err(INVALID));
        for value in [json!(-1), json!(null), json!("13"), json!(u64::MAX)] {
            let mut invalid = rows();
            invalid[6]["payload"]["usage"]["total_tokens"] = value;
            assert_eq!(recovered(&invalid), Err(INVALID));
        }
    }
}
