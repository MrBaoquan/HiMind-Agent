//! Qualify readback from an isolated, single-purpose Codex App Server thread.
//! This adapter does not confer workspace authority or produce a send permit.
use crate::session_service::runtime::codex_rpc::CodexProcess;
use crate::store::local_runs::mission_proposals::{
    MissionProposalReadback, MissionProposalSentPermit, MissionProposalTokenTotals,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_ITEMS: usize = 128;
const MAX_PROPOSAL_BYTES: usize = 64 * 1024;

pub(super) mod recovered_usage;
pub(super) mod sender;

pub(super) struct Binding<'a> {
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub accepted_turn_id: Option<&'a str>,
    pub workspace: &'a str,
    pub input_sha256: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Observation<'a> {
    /// Native history contains no qualifying evidence. A prepared request
    /// must remain on hold; a missing row is never a reason to send again.
    NoEvidence,
    InProgress {
        turn_id: &'a str,
    },
    Failed {
        turn_id: &'a str,
    },
    Interrupted {
        turn_id: &'a str,
    },
    /// Bytes are untrusted. The host still validates the proposal contract,
    /// attempt fence and file preimage before freezing or applying anything.
    Completed {
        turn_id: &'a str,
        proposal: &'a str,
    },
}

/// Only history responses are retained here. They confer neither a permit
/// to send nor permission to freeze or apply a proposal.
pub(super) struct History<'a> {
    receipt: &'a MissionProposalReadback,
    metadata: Value,
    turns: Value,
}

impl History<'_> {
    pub(super) fn observe(&self) -> Result<Observation<'_>, &'static str> {
        let binding = &self.receipt.binding;
        observe(
            &Binding {
                thread_id: &binding.native_session_id,
                request_id: &binding.native_input_id,
                accepted_turn_id: self.receipt.observation.accepted_turn_id.as_deref(),
                workspace: &binding.workspace_ref,
                input_sha256: &binding.input_sha256,
            },
            &self.metadata,
            &self.turns,
        )
    }

    /// Expose the original user bytes only after all history identity, input
    /// digest, item and terminal checks have succeeded. The result is data,
    /// never a permit to send, freeze or apply a proposal.
    pub(super) fn bound_input(&self) -> Result<Option<&str>, &'static str> {
        if matches!(self.observe()?, Observation::NoEvidence) {
            return Ok(None);
        }
        let input = self
            .turns
            .pointer("/data/0/items")
            .and_then(Value::as_array)
            .and_then(|items| {
                items.iter().find_map(|item| {
                    (item.get("type").and_then(Value::as_str) == Some("userMessage"))
                        .then(|| item.pointer("/content/0/text").and_then(Value::as_str))
                        .flatten()
                })
            })
            .ok_or("CODEX_PROPOSAL_UNEXPECTED_ITEMS")?;
        Ok(Some(input))
    }

    /// Public history never proves budget on its own. Return the already
    /// sealed live counters only for the exact recovered successful answer.
    pub(super) fn qualified_usage(
        &self,
    ) -> Result<Option<MissionProposalTokenTotals>, &'static str> {
        let observation = self.observe()?;
        match (observation, &self.receipt.usage) {
            (Observation::Completed { turn_id, proposal }, Some(usage))
                if usage.native_turn_id == turn_id
                    && usage.proposal_sha256 == proposal_digest(proposal) =>
            {
                Ok(Some(usage.totals))
            }
            (_, Some(_)) => Err("CODEX_PROPOSAL_USAGE_READBACK_MISMATCH"),
            (_, None) => Ok(None),
        }
    }
}

/// Handle only the authenticated App Server notification for this fresh
/// single-turn thread. Use cumulative total; last is one inference segment.
pub(super) fn persist_live_usage(
    permit: &MissionProposalSentPermit<'_>,
    notification: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let (thread, turn, totals) = decode_live_usage(notification)?;
    permit.record_live_usage(thread, turn, totals)
}

fn decode_live_usage(
    notification: &Value,
) -> Result<(&str, &str, MissionProposalTokenTotals), &'static str> {
    const INVALID: &str = "CODEX_PROPOSAL_INVALID_USAGE";
    if notification.get("method").and_then(Value::as_str) != Some("thread/tokenUsage/updated")
        || notification.get("id").is_some()
    {
        return Err(INVALID);
    }
    let params = notification.get("params").ok_or(INVALID)?;
    let id = |key| {
        params
            .get(key)
            .and_then(Value::as_str)
            .filter(|id| bounded_id(id))
            .ok_or(INVALID)
    };
    let totals = params.pointer("/tokenUsage/total").ok_or(INVALID)?;
    let count = |key| totals.get(key).and_then(Value::as_u64).ok_or(INVALID);
    let totals = MissionProposalTokenTotals {
        input_tokens: count("inputTokens")?,
        output_tokens: count("outputTokens")?,
        cached_input_tokens: count("cachedInputTokens")?,
        reasoning_output_tokens: count("reasoningOutputTokens")?,
        total_tokens: count("totalTokens")?,
    };
    if !totals.is_valid() {
        return Err(INVALID);
    }
    Ok((id("threadId")?, id("turnId")?, totals))
}

/// Call in stream order only after the adapter validated all final items and
/// selected the one final answer for this turn. History lookup cannot seal.
pub(super) fn seal_live_usage(
    permit: &MissionProposalSentPermit<'_>,
    notification: &Value,
    final_answer: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    const INVALID: &str = "CODEX_PROPOSAL_INVALID_USAGE_TERMINAL";
    if notification.get("method").and_then(Value::as_str) != Some("turn/completed")
        || notification.get("id").is_some()
        || final_answer.len() > MAX_PROPOSAL_BYTES
        || !serde_json::from_str::<Value>(final_answer).is_ok_and(|value| value.is_object())
    {
        return Err(INVALID.into());
    }
    let params = notification.get("params").ok_or(INVALID)?;
    let terminal = params.get("turn").ok_or(INVALID)?;
    if terminal.get("status").and_then(Value::as_str) != Some("completed")
        || !terminal.get("error").is_none_or(Value::is_null)
    {
        return Err(INVALID.into());
    }
    let thread = params
        .get("threadId")
        .and_then(Value::as_str)
        .ok_or(INVALID)?;
    let turn = terminal.get("id").and_then(Value::as_str).ok_or(INVALID)?;
    permit.seal_live_usage(thread, turn, &proposal_digest(final_answer))
}

fn proposal_digest(proposal: &str) -> String {
    format!("{:x}", Sha256::digest(proposal.as_bytes()))
}

/// The caller owns the process and attests its effective config and provider
/// instance. This helper can only read existing native state.
pub(super) fn read_history<'a>(
    receipt: &'a MissionProposalReadback,
    instance_id: &str,
    config_sha256: &str,
    mut call: impl FnMut(&'static str, Value) -> Result<Value, String>,
) -> Result<History<'a>, String> {
    const IDENTITY: &str = "CODEX_PROPOSAL_IDENTITY_MISMATCH";
    let binding = &receipt.binding;
    require_instance(receipt, instance_id, config_sha256)?;
    let thread_id = &binding.native_session_id;
    let metadata = call(
        "thread/read",
        json!({"threadId":thread_id,"includeTurns":false}),
    )?;
    if metadata
        .pointer("/thread/modelProvider")
        .and_then(Value::as_str)
        != Some(binding.native_provider_id.as_str())
        || !matches_thread(thread_id, &binding.workspace_ref, &metadata)
    {
        return Err(IDENTITY.into());
    }
    let turns = call(
        "thread/turns/list",
        json!({"threadId":thread_id,"limit":2,"itemsView":"full"}),
    )?;
    Ok(History {
        receipt,
        metadata,
        turns,
    })
}

/// Connect only to an independently attested private profile and command.
/// No inference, thread recreation, resume, or interruption is available here.
#[cfg(test)]
pub(super) fn read_owned_history<'a>(
    receipt: &'a MissionProposalReadback,
    instance_id: &str,
    config_sha256: &str,
    command: &mut Command,
    timeout: Duration,
) -> Result<History<'a>, String> {
    require_instance(receipt, instance_id, config_sha256)?;
    let started = Instant::now();
    let remaining = || {
        timeout
            .checked_sub(started.elapsed())
            .filter(|time| !time.is_zero())
            .ok_or_else(|| "CODEX_PROPOSAL_READBACK_DEADLINE".to_owned())
    };
    let mut process = CodexProcess::start_strict(
        command,
        Arc::new(
            |notification| match notification.get("method").and_then(Value::as_str) {
                Some("remoteControl/status/changed") => Ok(()),
                _ => Err("CODEX_PROPOSAL_UNEXPECTED_NOTIFICATION".into()),
            },
        ),
        remaining()?,
    )?;
    let history = read_history(receipt, instance_id, config_sha256, |method, params| {
        process.rpc.call_with_timeout(method, params, remaining()?)
    })?;
    if !process.is_alive() {
        return Err("CODEX_PROPOSAL_READBACK_DISCONNECTED".into());
    }
    Ok(history)
}

fn require_instance(
    receipt: &MissionProposalReadback,
    instance_id: &str,
    config_sha256: &str,
) -> Result<(), &'static str> {
    let binding = &receipt.binding;
    if binding.provider != "personal.codex"
        || binding.instance_id != instance_id
        || binding.native_config_sha256 != config_sha256
        || !bounded_id(&binding.native_session_id)
    {
        return Err("CODEX_PROPOSAL_IDENTITY_MISMATCH");
    }
    Ok(())
}

fn matches_thread(thread_id: &str, workspace: &str, metadata: &Value) -> bool {
    use crate::workspace_registry::{normalize_path, paths_equal};
    metadata.pointer("/thread/id").and_then(Value::as_str) == Some(thread_id)
        && normalize_path(workspace).is_ok_and(|workspace| {
            metadata
                .pointer("/thread/cwd")
                .and_then(Value::as_str)
                .and_then(|cwd| normalize_path(cwd).ok())
                .is_some_and(|cwd| paths_equal(&workspace, &cwd))
        })
}

fn bounded_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

/// The installed native stream may emit an unphased whitespace-only message
/// before its explicit final answer. This is padding, never proposal content.
fn is_unphased_padding(phase: Option<&Value>, text: Option<&str>) -> bool {
    phase.is_none_or(Value::is_null)
        && text.is_some_and(|text| {
            text.len() <= MAX_PROPOSAL_BYTES && text.chars().all(char::is_whitespace)
        })
}

/// Decode the responses to metadata-only thread/read and thread/turns/list
/// with itemsView=full. The caller owns the RPC and must use the same bound
/// thread for both calls. This dedicated thread never has a second turn.
pub(super) fn observe<'a>(
    binding: &Binding<'_>,
    metadata: &Value,
    page: &'a Value,
) -> Result<Observation<'a>, &'static str> {
    const IDENTITY: &str = "CODEX_PROPOSAL_IDENTITY_MISMATCH";
    const HISTORY: &str = "CODEX_PROPOSAL_HISTORY_INCOMPLETE";
    const ITEMS: &str = "CODEX_PROPOSAL_UNEXPECTED_ITEMS";
    const OUTPUT: &str = "CODEX_PROPOSAL_INVALID_OUTPUT";
    if !bounded_id(binding.thread_id)
        || !bounded_id(binding.request_id)
        || binding.accepted_turn_id.is_some_and(|id| !bounded_id(id))
        || binding.input_sha256.len() != 64
        || !binding
            .input_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !matches_thread(binding.thread_id, binding.workspace, metadata)
    {
        return Err(IDENTITY);
    }
    if page
        .get("nextCursor")
        .is_some_and(|cursor| !cursor.is_null())
    {
        return Err(HISTORY);
    }
    let turns = page.get("data").and_then(Value::as_array).ok_or(HISTORY)?;
    let turn = match turns.as_slice() {
        [] => return Ok(Observation::NoEvidence),
        [turn] => turn,
        _ => return Err(IDENTITY),
    };
    let turn_id = turn
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| bounded_id(id))
        .ok_or(IDENTITY)?;
    if binding.accepted_turn_id.is_some_and(|id| id != turn_id) {
        return Err(IDENTITY);
    }
    // App Server's schema defaults an omitted itemsView to full. A server
    // explicitly returning a summary or unloaded view cannot prove anything.
    if turn
        .get("itemsView")
        .is_some_and(|view| view.as_str() != Some("full"))
    {
        return Err(HISTORY);
    }
    let items = turn.get("items").and_then(Value::as_array).ok_or(HISTORY)?;
    if items.len() > MAX_ITEMS {
        return Err(HISTORY);
    }
    let mut ids = HashSet::with_capacity(items.len());
    let mut user = false;
    let mut final_answer = None;
    for item in items {
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| bounded_id(id))
            .ok_or(ITEMS)?;
        if !ids.insert(item_id) {
            return Err(ITEMS);
        }
        match item.get("type").and_then(Value::as_str) {
            Some("userMessage") if !user => {
                if item.get("clientId").and_then(Value::as_str) != Some(binding.request_id) {
                    return Err(IDENTITY);
                }
                let content = item.get("content").and_then(Value::as_array).ok_or(ITEMS)?;
                let [part] = content.as_slice() else {
                    return Err(ITEMS);
                };
                let input = part.get("text").and_then(Value::as_str).ok_or(ITEMS)?;
                if part.get("type").and_then(Value::as_str) != Some("text")
                    || part
                        .get("text_elements")
                        .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
                    || format!("{:x}", Sha256::digest(input.as_bytes())) != binding.input_sha256
                {
                    return Err(IDENTITY);
                }
                user = true;
            }
            Some("reasoning") if user && final_answer.is_none() => {}
            Some("agentMessage") if user && final_answer.is_none() => {
                match item.get("phase").and_then(Value::as_str) {
                    Some("commentary") => {}
                    Some("final_answer") => {
                        final_answer =
                            Some(item.get("text").and_then(Value::as_str).ok_or(OUTPUT)?);
                    }
                    None if is_unphased_padding(
                        item.get("phase"),
                        item.get("text").and_then(Value::as_str),
                    ) => {}
                    _ => return Err(ITEMS),
                }
            }
            // No command/patch/tool activity, second user or unknown item can
            // be treated as a harmless startup message within owned history.
            _ => return Err(ITEMS),
        }
    }
    match (user, turn.get("status").and_then(Value::as_str)) {
        (false, Some("inProgress")) => Ok(Observation::NoEvidence),
        (true, Some("inProgress")) => Ok(Observation::InProgress { turn_id }),
        (true, Some("failed")) => Ok(Observation::Failed { turn_id }),
        (true, Some("interrupted")) => Ok(Observation::Interrupted { turn_id }),
        (true, Some("completed")) => {
            let proposal = final_answer.ok_or(OUTPUT)?;
            if !turn.get("error").is_none_or(Value::is_null)
                || proposal.len() > MAX_PROPOSAL_BYTES
                || !serde_json::from_str::<Value>(proposal).is_ok_and(|v| v.is_object())
            {
                return Err(OUTPUT);
            }
            Ok(Observation::Completed { turn_id, proposal })
        }
        _ => Err(HISTORY),
    }
}

#[cfg(test)]
mod tests;
