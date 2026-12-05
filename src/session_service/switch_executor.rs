//! Queue and create binding reuse the managed session request ledger.
use super::{invoke_managed, managed_ledger};
use crate::store::local_runs::{
    session_segments::{SwitchApproval, SwitchIntent},
    LocalRunLedger,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

type ServiceResult<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    session_id: String,
    provider: Option<String>,
    handoff: Option<String>,
    execution_access: Option<String>,
    preview_token: Option<String>,
}

struct Preview {
    issued: Instant,
    token: String,
    access: String,
    approval: SwitchApproval,
}

static PREVIEWS: LazyLock<Mutex<HashMap<String, Preview>>> = LazyLock::new(Mutex::default);
const PREVIEW_TTL: Duration = Duration::from_secs(5 * 60);

fn target_accesses(provider: &str) -> &'static [&'static str] {
    match provider {
        crate::runtime::PROVIDER_CODEX => &["read_only", "workspace_write", "full_access"],
        crate::runtime::acp::managed::OPENCODE_PROVIDER => &["read_only", "full_access"],
        _ => &[],
    }
}

fn effective_access(ledger: &LocalRunLedger, id: &str, provider: &str) -> ServiceResult<String> {
    Ok(ledger.session_execution_access(id)?.unwrap_or_else(|| {
        if provider == crate::runtime::PROVIDER_CODEX {
            "text_suggestions".into()
        } else {
            "read_only".into()
        }
    }))
}

fn eligible_provider(provider: &str) -> bool {
    matches!(
        provider,
        crate::runtime::PROVIDER_CODEX | crate::runtime::acp::managed::OPENCODE_PROVIDER
    )
}

pub(super) fn lock(id: &str) -> ServiceResult<crate::store::atomic_file::AtomicFileLock> {
    let key = format!("{:x}", Sha256::digest(id));
    let path = crate::store::paths::agent_home()
        .join("data")
        .join("session-switches")
        .join(key);
    Ok(crate::store::atomic_file::lock(&path)?)
}

fn current(ledger: &LocalRunLedger, root: &str) -> ServiceResult<String> {
    if ledger.session_segment_root(root)?.is_some() {
        return Err("SESSION_SWITCH_ROOT_REQUIRED".into());
    }
    Ok(ledger
        .current_session_segment(root)?
        .unwrap_or_else(|| root.into()))
}

pub(crate) fn active_desktop_session(root: &str) -> Result<String, String> {
    current(&managed_ledger()?, root).map_err(|error| error.to_string())
}

pub(super) fn access(ledger: &LocalRunLedger, id: &str) -> ServiceResult<String> {
    ledger
        .session_execution_access(id)?
        .filter(|value| {
            matches!(
                value.as_str(),
                "read_only" | "workspace_write" | "full_access"
            )
        })
        .ok_or_else(|| "SESSION_SWITCH_ACCESS_UNSUPPORTED".into())
}

pub(super) fn handoff(ledger: &LocalRunLedger, root: &str) -> ServiceResult<String> {
    Ok(handoff_context(ledger, root, None)?["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

pub(crate) fn desktop_handoff(
    root: &str,
    boundary: Option<(u64, String)>,
) -> Result<Value, String> {
    let ledger = managed_ledger()?;
    let reference = ledger
        .get_public_session_binding(root)
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_NOT_FOUND")?;
    if reference.project_id.is_none()
        || ledger
            .session_segment_root(root)
            .map_err(|error| error.to_string())?
            .is_some()
        || ledger
            .session_is_deleted(root)
            .map_err(|error| error.to_string())?
        || ledger
            .is_plugin_proposal_session(root)
            .map_err(|error| error.to_string())?
    {
        return Err("SESSION_NOT_FOUND".into());
    }
    handoff_context(&ledger, root, boundary).map_err(|error| error.to_string())
}

fn handoff_context(
    ledger: &LocalRunLedger,
    root: &str,
    boundary: Option<(u64, String)>,
) -> ServiceResult<Value> {
    let latest = if let Some((sequence, turn)) = &boundary {
        let before = sequence
            .checked_add(1)
            .ok_or("SESSION_HANDOFF_BOUNDARY_INVALID")?;
        let page = ledger.session_event_window(root, before, "before", 50)?;
        let visible = page["events"].as_array().into_iter().flatten().any(|row| {
            row["sequence"] == *sequence
                && row["event"]["turn_id"] == turn.as_str()
                && row["event"]["event_type"] == "turn.completed"
        });
        if !visible {
            return Err("SESSION_HANDOFF_BOUNDARY_INVALID".into());
        }
        page
    } else {
        ledger.session_event_window(root, 0, "latest", 50)?
    };
    let head = boundary.map_or_else(
        || latest["head_sequence"].as_u64().unwrap_or_default(),
        |(sequence, _)| sequence,
    );
    let revision = latest["history_revision"]
        .as_u64()
        .ok_or("SESSION_SWITCH_HANDOFF_HISTORY_CHANGED")?;
    let recent = latest["events"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let recent_start = recent
        .first()
        .and_then(|row| row["sequence"].as_u64())
        .unwrap_or(0);
    let sources = ledger.handoff_sources(root, head, revision)?;
    let mut early = sources.opening.into_iter();
    let opening = early.next();
    let opening_sequence = opening.as_ref().map(|(sequence, _)| *sequence);
    let mut messages = Vec::new();
    if let Some((sequence, content)) = opening {
        messages.push(handoff_excerpt(
            &format!("#{sequence} · 用户最初的请求"),
            content.trim(),
            1_800,
        ));
    }
    for (sequence, content) in early.filter(|(sequence, _)| *sequence < recent_start) {
        messages.push(handoff_excerpt(
            &format!("#{sequence} · 用户早期补充"),
            content.trim(),
            450,
        ));
    }
    let recent_messages = recent
        .iter()
        .rev()
        .filter_map(|row| {
            let event = &row["event"];
            let sequence = row["sequence"].as_u64()?;
            if opening_sequence == Some(sequence) {
                return None;
            }
            let label = match event["event_type"].as_str()? {
                "message.user" => "用户",
                "message.assistant" => "执行器原话",
                _ => return None,
            };
            let content = event["payload"]["content"].as_str()?.trim();
            let completed = recent.iter().any(|end| {
                end["event"]["event_type"] == "turn.completed"
                    && end["event"]["turn_id"] == event["turn_id"]
            });
            (!content.is_empty()).then(|| {
                let reference = format!("#{sequence} · {label}");
                if label == "用户" || completed {
                    handoff_excerpt(&reference, content, 480)
                } else {
                    format!("{reference}（原文见源会话）")
                }
            })
        })
        .take(5)
        .collect::<Vec<_>>();
    messages.extend(recent_messages.into_iter().rev());
    let references = sources
        .evidence
        .iter()
        .rev()
        .filter_map(|(sequence, event)| {
            let payload = &event["payload"];
            let (label, item) = if event["event_type"] == super::workflow_artifacts::EVENT_TYPE {
                if !event["provider_event_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(super::workflow_artifacts::EVENT_ID_PREFIX))
                {
                    return None;
                }
                ("已关联产物", payload["artifact"]["name"].as_str()?)
            } else {
                ("文件回读", payload["review"]["path"].as_str()?)
            };
            Some(handoff_excerpt(&format!("#{sequence} · {label}"), item, 80))
        })
        .collect::<Vec<_>>();
    if !references.is_empty() {
        messages.push(format!("宿主记录的结果引用\n{}", references.join("\n")));
    }
    let text = if messages.is_empty() {
        String::new()
    } else {
        messages.insert(
            0,
            format!(
                "来源会话 {root} · 截至事件 #{head}\n以下为历史摘录。执行器原话与文件回读分别保留出处。"
            ),
        );
        messages.join("\n\n")
    };
    Ok(json!({
        "session_id": root,
        "history_revision": revision,
        "through": head,
        "text": text,
    }))
}

fn handoff_excerpt(reference: &str, content: &str, limit: usize) -> String {
    let mut private_key = false;
    let excerpts = content.lines().filter(|line| {
        let folded = line.to_lowercase();
        if folded.contains("-----begin") && folded.contains("private key-----") {
            private_key = true;
        }
        if private_key {
            if folded.contains("-----end") && folded.contains("private key-----") {
                private_key = false;
            }
            return false;
        }
        ![
            "api_key",
            "api key",
            "authorization:",
            "bearer ",
            "密码",
            "密钥",
            "private key",
            "x-api-key",
            "access_token",
            "refresh_token",
            "client_secret",
        ]
        .iter()
        .any(|marker| folded.contains(marker))
    });
    let text = excerpts.collect::<Vec<_>>().join("\n");
    let length = text.chars().count();
    if length <= limit {
        return format!("{reference}\n{text}");
    }
    let start_length = limit * 3 / 4;
    let end_length = limit - start_length;
    let start: String = text.chars().take(start_length).collect();
    let end: String = text.chars().skip(length - end_length).collect();
    format!("{reference}\n{start}\n…原文见来源…\n{end}")
}

pub(crate) fn selection(operation: &str, value: Value) -> Result<Value, String> {
    select(operation, value).map_err(|error| error.to_string())
}

fn select(operation: &str, value: Value) -> ServiceResult<Value> {
    let request: Selection = serde_json::from_value(value)?;
    let ledger = managed_ledger()?;
    let id = request.session_id;
    let _lock = lock(&id)?;
    let active = current(&ledger, &id)?;
    let reference = ledger
        .get_public_session_binding(&active)?
        .ok_or("SESSION_NOT_FOUND")?;
    if ledger.session_is_deleted(&id)? || ledger.is_plugin_proposal_session(&id)? {
        return Err("SESSION_SWITCH_UNAVAILABLE".into());
    }
    if operation == "execution-access.select" {
        if ledger.session_switch(&id)?.is_some() {
            return Err("SESSION_SWITCH_ALREADY_PENDING".into());
        }
        ready(&ledger, &active)?;
        let access = request
            .execution_access
            .as_deref()
            .ok_or("SESSION_EXECUTION_ACCESS_UNSUPPORTED")?;
        if !target_accesses(&reference.runtime_provider).contains(&access) {
            return Err("SESSION_EXECUTION_ACCESS_UNSUPPORTED".into());
        }
        if reference.runtime_provider == crate::runtime::PROVIDER_CODEX {
            ledger.update_codex_native_access(&active, access)?;
        } else {
            if super::provider::runtime_repair_required(&ledger, &reference) {
                super::provider::repair_executor(&reference)?;
            }
            super::provider::change_opencode_access(&reference, access)?;
        }
        super::changes::notify(&id);
        return Ok(json!({"execution_access":access}));
    }
    if operation == "executor.repair" {
        if ledger.session_switch(&id)?.is_some() {
            return Err("SESSION_SWITCH_ALREADY_PENDING".into());
        }
        return Ok(super::provider::repair_executor(&reference)?);
    }
    let pending = ledger.session_switch(&id)?;
    if let Some(intent) = &pending {
        if operation == "executor.cancel" || request.provider.as_deref() == Some(&intent.provider) {
            ensure_editable_intent(&ledger, &active, intent)?;
        } else {
            return Err("SESSION_SWITCH_ALREADY_PENDING".into());
        }
    }
    if operation == "executor.cancel" {
        if pending.is_some() {
            ledger.save_session_switch(&id, None)?;
        }
        super::changes::notify(&id);
        return Ok(json!({"pending":null}));
    }
    let provider = request
        .provider
        .as_deref()
        .filter(|value| eligible_provider(value))
        .ok_or("SESSION_SWITCH_UNAVAILABLE")?;
    if !eligible_provider(&reference.runtime_provider) || provider == reference.runtime_provider {
        return Err("SESSION_SWITCH_UNAVAILABLE".into());
    }
    ready(&ledger, &active)?;
    let source_access = effective_access(&ledger, &active, &reference.runtime_provider)?;
    let options = target_accesses(provider);
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    if operation == "executor.preview" {
        let revision = ledger.history_revision(&id)?;
        let reviewed = pending.as_ref().filter(|intent| {
            intent
                .approval
                .as_ref()
                .and_then(|approval| approval.history_revision)
                == Some(revision)
        });
        let mut result = json!({"handoff":match reviewed { Some(intent) => intent.handoff.clone(), None => handoff(&ledger, &id)? },"provider":provider,
                                "source_access":source_access,"access_options":options,
                                "access":null,"preview_token":null,"workspace":workspace});
        let chosen = request
            .execution_access
            .as_deref()
            .or_else(|| pending.as_ref().map(|intent| intent.access.as_str()))
            .or_else(|| {
                options
                    .contains(&source_access.as_str())
                    .then_some(source_access.as_str())
            });
        let Some(chosen) = chosen else {
            return Ok(result);
        };
        if !options.contains(&chosen) {
            return Err("SESSION_SWITCH_ACCESS_UNSUPPORTED".into());
        }
        let target = super::provider::switch_target(provider, workspace, chosen)?;
        let token = format!("{:032x}", rand::random::<u128>());
        result["access"] = json!(chosen);
        result["preview_token"] = json!(token);
        let mut previews = PREVIEWS.lock().map_err(|_| "SESSION_SWITCH_UNAVAILABLE")?;
        previews.retain(|_, preview| preview.issued.elapsed() < PREVIEW_TTL);
        if previews.len() >= 64 {
            if let Some(oldest) = previews
                .iter()
                .min_by_key(|(_, preview)| preview.issued)
                .map(|(session, _)| session.clone())
            {
                previews.remove(&oldest);
            }
        }
        previews.insert(
            id,
            Preview {
                issued: Instant::now(),
                token,
                access: chosen.into(),
                approval: SwitchApproval {
                    source_session: active,
                    source_access,
                    target,
                    history_revision: Some(revision),
                },
            },
        );
        return Ok(result);
    }
    let handoff = request.handoff.ok_or("SESSION_SWITCH_HANDOFF_REQUIRED")?;
    if handoff.chars().count() > 6_000 || handoff.contains('\0') {
        return Err("SESSION_SWITCH_HANDOFF_INVALID".into());
    }
    let history_revision = ledger.history_revision(&id)?;
    let mut previews = PREVIEWS.lock().map_err(|_| "SESSION_SWITCH_UNAVAILABLE")?;
    let preview = previews
        .get(&id)
        .filter(|preview| {
            preview.issued.elapsed() < PREVIEW_TTL
                && request.preview_token.as_deref() == Some(preview.token.as_str())
                && request.execution_access.as_deref() == Some(preview.access.as_str())
                && preview.approval.source_session == active
                && preview.approval.source_access == source_access
                && preview.approval.target.instance.provider_id == provider
                && preview.approval.history_revision == Some(history_revision)
        })
        .ok_or("SESSION_SWITCH_PREVIEW_EXPIRED")?;
    let intent = SwitchIntent {
        provider: provider.into(),
        access: preview.access.clone(),
        from: reference.runtime_provider,
        handoff,
        create_request: pending
            .map(|intent| intent.create_request)
            .unwrap_or_else(|| format!("switch-{:032x}", rand::random::<u128>())),
        first_request: None,
        approval: Some(preview.approval.clone()),
    };
    ledger.save_session_switch(&id, Some(&intent))?;
    previews.remove(&id);
    super::changes::notify(&id);
    Ok(json!({"pending":pending_selection(&intent, None)}))
}

fn pending_selection(intent: &SwitchIntent, reconcile_request: Option<String>) -> Value {
    json!({
        "provider": intent.provider,
        "access": intent.access,
        "runtime_instance_id": intent.approval.as_ref().map(|approval| &approval.target.instance.instance_id),
        "reconcile_request": reconcile_request,
    })
}

fn ensure_editable_intent(
    ledger: &LocalRunLedger,
    active: &str,
    intent: &SwitchIntent,
) -> ServiceResult<()> {
    ready(ledger, active)?;
    if intent.first_request.is_some()
        || ledger
            .session_request(&intent.create_request)?
            .is_some_and(|record| {
                !matches!(record.state.as_str(), "rejected" | "canceled")
                    || record.payload["provider_session_id"].is_string()
            })
    {
        return Err("SESSION_SWITCH_DELIVERY_PENDING".into());
    }
    Ok(())
}

fn ready(ledger: &LocalRunLedger, active: &str) -> ServiceResult<()> {
    let state = ledger.session_turn_state(active)?;
    let queue = ledger.managed_session_inbox_snapshot(active)?;
    if state["active_turn"] != ""
        || state["outcome_detail"] == "unknown"
        || !queue["active_turn_id"].is_null()
        || matches!(
            queue["paused_reason"].as_str(),
            Some("delivery_unknown" | "outcome_unknown")
        )
        || queue["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["state"] != "failed"))
    {
        return Err("SESSION_SWITCH_DRAIN_QUEUE".into());
    }
    Ok(())
}

fn first_send(
    ledger: &LocalRunLedger,
    id: &str,
    mut active: String,
    mut intent: SwitchIntent,
    value: &Value,
) -> ServiceResult<Value> {
    let request = value["request_id"]
        .as_str()
        .filter(|request| super::runtime::events::native_item_id(request).is_some())
        .ok_or("SESSION_REQUEST_INVALID")?;
    if let Some(first) = intent
        .first_request
        .as_deref()
        .filter(|first| *first != request)
    {
        if let Some(previous) = ledger.session_request(first)? {
            match previous.state.as_str() {
                "queued" | "accepted" => {
                    ledger.save_session_switch(id, None)?;
                    return routed("managed_send", id, &active, value);
                }
                "rejected" | "canceled" => {}
                _ => return Err("SESSION_SWITCH_DELIVERY_PENDING".into()),
            }
        }
    }
    if let Some(revision) = intent
        .approval
        .as_ref()
        .and_then(|approved| approved.history_revision)
    {
        if ledger.history_revision(id)? != revision {
            return Err("SESSION_SWITCH_HANDOFF_HISTORY_CHANGED".into());
        }
    }
    let mut input = value.clone();
    let message = input["content"]
        .as_str()
        .filter(|message| !message.trim().is_empty())
        .ok_or("SESSION_MESSAGE_INVALID")?;
    if [
        "file_grant_id",
        "image_grant_id",
        "image_grant_ids",
        "file_references",
    ]
    .iter()
    .any(|key| {
        input
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.as_array().is_some_and(Vec::is_empty))
    }) {
        return Err("SESSION_SWITCH_ATTACHMENTS_REQUIRE_RESELECT".into());
    }
    if intent.provider != crate::runtime::PROVIDER_CODEX
        && input["skill_references"]
            .as_array()
            .is_some_and(|refs| !refs.is_empty())
    {
        return Err("SESSION_SWITCH_SKILL_REVIEW_REQUIRED".into());
    }
    let message = if intent.handoff.is_empty() {
        message.into()
    } else {
        format!(
            "交接记录（供参考，请遵循下方的新消息）\n\n{}\n\n当前消息\n\n{message}",
            intent.handoff
        )
    };
    if message.chars().count() > 32_000 {
        return Err("SESSION_SWITCH_HANDOFF_TOO_LONG".into());
    }
    if active == id
        || ledger
            .get_public_session_binding(&active)?
            .is_some_and(|session| session.runtime_provider != intent.provider)
    {
        ready(ledger, &active)?;
        let source = ledger
            .get_public_session_binding(&active)?
            .ok_or("SESSION_NOT_FOUND")?;
        let current_access = effective_access(ledger, &active, &source.runtime_provider)?;
        let expected_source = intent
            .approval
            .as_ref()
            .map_or(intent.access.as_str(), |approved| {
                approved.source_access.as_str()
            });
        if source.runtime_provider != intent.from
            || current_access != expected_source
            || intent
                .approval
                .as_ref()
                .is_some_and(|approved| approved.source_session != active)
        {
            return Err("SESSION_SWITCH_BINDING_CHANGED".into());
        }
        let workspace = source
            .workspace_ref
            .as_deref()
            .ok_or("SESSION_WORKSPACE_REQUIRED")?;
        let route = if intent.provider == crate::runtime::PROVIDER_CODEX {
            ledger.session_service_selection(id)?
        } else {
            None
        };
        if intent.approval.is_none() && ledger.session_request(&intent.create_request)?.is_none() {
            return Err("SESSION_SWITCH_PREVIEW_EXPIRED".into());
        }
        let result = super::requests::create_with_pinned_executor(
            ledger,
            workspace,
            source.project_id,
            Some(&intent.create_request),
            &intent.provider,
            Some(&intent.access),
            None,
            route.as_ref(),
            intent.approval.as_ref().map(|approved| &approved.target),
        )
        .map_err(|error| format!("SESSION_SWITCH_CREATE_PENDING:{error}"))?;
        active = result["session"]["session_id"]
            .as_str()
            .ok_or("SESSION_SWITCH_BINDING_CHANGED")?
            .into();
        ledger.activate_session_segment(id, &active, &intent)?;
    }
    intent.first_request = Some(request.into());
    let input_fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(value)?));
    ledger.reserve_switch_prompt(id, request, &input_fingerprint)?;
    ledger.save_session_switch(id, Some(&intent))?;
    input["content"] = json!(message);
    // Legacy callers may still send a model from the source provider.
    if value["expected_provider"].is_null() {
        input.as_object_mut().unwrap().remove("model_id");
    }
    let result = routed("managed_send", id, &active, &input)?;
    ledger.save_session_switch(id, None)?;
    super::changes::notify(id);
    Ok(result)
}

fn routed(operation: &str, root: &str, active: &str, value: &Value) -> ServiceResult<Value> {
    if root == active
        && value.get("expected_provider").is_none()
        && value.get("expected_execution_access").is_none()
    {
        return invoke_managed(operation, value);
    }
    let mut input = value.clone();
    if operation == "managed_send" {
        input.as_object_mut().unwrap().remove("expected_provider");
        input
            .as_object_mut()
            .unwrap()
            .remove("expected_execution_access");
    }
    input["session_id"] = json!(active);
    let mut result = invoke_managed(operation, &input)?;
    project_id(&mut result, active, root);
    Ok(result)
}

fn project_id(value: &mut Value, active: &str, root: &str) {
    match value {
        Value::Object(fields) => {
            if fields.get("session_id").and_then(Value::as_str) == Some(active) {
                fields.insert("session_id".into(), json!(root));
            }
            for key in [
                "session",
                "request",
                "payload",
                "recovery_message",
                "admission",
                "inbox_item",
                "inbox",
                "items",
            ] {
                if let Some(child) = fields.get_mut(key) {
                    project_id(child, active, root);
                }
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| project_id(item, active, root)),
        _ => {}
    }
}

pub(super) fn invoke(operation: &str, value: &Value) -> ServiceResult<Value> {
    if matches!(
        operation,
        "managed_request_get" | "managed_request_reconcile"
    ) {
        let mut result = invoke_managed(operation, value)?;
        let active = result["session"]["session_id"]
            .as_str()
            .or_else(|| result["admission"]["session"]["session_id"].as_str())
            .or_else(|| result["request"]["payload"]["session_id"].as_str())
            .or_else(|| result["request"]["payload"]["session"]["session_id"].as_str())
            .map(str::to_owned);
        if let Some(active) = active {
            if let Some(root) = managed_ledger()?.session_segment_root(&active)? {
                project_id(&mut result, &active, &root);
            }
        }
        return Ok(result);
    }
    let Some(root) = value["session_id"]
        .as_str()
        .filter(|id| id.starts_with("managed:"))
    else {
        return invoke_managed(operation, value);
    };
    let send = operation == "managed_send";
    let route = send
        || matches!(
            operation,
            "managed_get"
                | "managed_settings"
                | "managed_model_update"
                | "managed_interrupt"
                | "managed_reconcile"
                | "managed_snapshot"
                | "managed_steer"
                | "managed_inbox_list"
                | "managed_inbox_update"
                | "managed_inbox_cancel"
                | "managed_inbox_resume"
        );
    if !route {
        return invoke_managed(operation, value);
    }
    let ledger = managed_ledger()?;
    if ledger.session_segment_root(root)?.is_some() {
        return Err("SESSION_SWITCH_ROOT_REQUIRED".into());
    }
    let writing = send
        || matches!(
            operation,
            "managed_steer"
                | "managed_model_update"
                | "managed_inbox_resume"
                | "managed_inbox_cancel"
                | "managed_inbox_update"
        );
    let _lock = if writing { Some(lock(root)?) } else { None };
    let active = ledger
        .current_session_segment(root)?
        .unwrap_or_else(|| root.into());
    if send && ledger.session_is_deleted(root)? {
        return Err("SESSION_DELETED".into());
    }
    if send {
        if let Some(request) = value["request_id"].as_str() {
            if let Some(record) = ledger.session_request(request)? {
                let recorded = record.payload["session_id"]
                    .as_str()
                    .or_else(|| record.payload["session"]["session_id"].as_str())
                    .ok_or("SESSION_REQUEST_ID_CONFLICT")?;
                if recorded != root
                    && ledger.session_segment_root(recorded)?.as_deref() != Some(root)
                {
                    return Err("SESSION_REQUEST_ID_CONFLICT".into());
                }
                let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(value)?));
                if ledger.switch_prompt_matches(root, request, &digest)? {
                    let mut receipt = super::requests::get(&ledger, request)?["admission"].clone();
                    if receipt.is_null() {
                        return Err("SESSION_SWITCH_DELIVERY_PENDING".into());
                    }
                    project_id(&mut receipt, recorded, root);
                    if ledger
                        .session_switch(root)?
                        .is_some_and(|intent| intent.first_request.as_deref() == Some(request))
                        && matches!(record.state.as_str(), "queued" | "accepted")
                    {
                        ledger.save_session_switch(root, None)?;
                    }
                    return Ok(receipt);
                }
                // The original segment owns the fingerprint even if a later
                // native thread now receives this conversation's new messages.
                return routed(
                    operation,
                    root,
                    record.payload["admission_session_id"]
                        .as_str()
                        .unwrap_or(recorded),
                    value,
                );
            }
        }
        let pending = ledger.session_switch(root)?;
        let reference = ledger.get_public_session_binding(&active)?;
        if let Some(expected) = value["expected_provider"].as_str() {
            let chosen = pending
                .as_ref()
                .map(|intent| intent.provider.as_str())
                .or_else(|| {
                    reference
                        .as_ref()
                        .map(|binding| binding.runtime_provider.as_str())
                });
            if chosen != Some(expected) {
                return Err("SESSION_SWITCH_SELECTION_CHANGED".into());
            }
        }
        if let Some(expected) = value["expected_execution_access"].as_str() {
            let reference = reference.as_ref().ok_or("SESSION_NOT_FOUND")?;
            if pending.is_some()
                || effective_access(&ledger, &active, &reference.runtime_provider)? != expected
            {
                return Err("SESSION_SWITCH_SELECTION_CHANGED".into());
            }
        }
        if let Some(intent) = pending {
            return first_send(&ledger, root, active, intent, value);
        }
        if let Some(reference) = reference {
            if super::provider::runtime_repair_required(&ledger, &reference) {
                super::provider::repair_executor(&reference)?;
            }
        }
    }
    if operation == "managed_get" {
        let mut result = routed(operation, root, &active, value)?;
        if let Some((created, activity)) = ledger.conversation_dates(root)? {
            result["dates"] = json!({"created_at":created,"last_activity_at":activity});
        }
        let pending = ledger.session_switch(root)?;
        result["service_accepted_request"] = json!(ledger.session_service_accepted_request(root)?);
        let provider = result["session"]["runtime_provider"]
            .as_str()
            .unwrap_or_default();
        let editable = match provider {
            crate::runtime::PROVIDER_CODEX => {
                access(&ledger, &active).is_ok()
                    && ledger.session_executor_binding(&active)?.is_some()
            }
            crate::runtime::acp::managed::OPENCODE_PROVIDER => result["executor"]["binding"]
                ["version"]["reported_version"]
                .as_str()
                .is_some_and(crate::runtime::acp::managed::supports_opencode_access_change),
            _ => false,
        };
        if editable
            && !ledger.is_plugin_proposal_session(root)?
            && !ledger.session_is_deleted(root)?
        {
            result["runtime_capabilities"]["editable_execution_access"] =
                json!(target_accesses(provider));
        }
        if eligible_provider(
            result["session"]["runtime_provider"]
                .as_str()
                .unwrap_or_default(),
        ) {
            result["executor_switch"] = json!({
                "available": !ledger.is_plugin_proposal_session(root)? && !ledger.session_is_deleted(root)?,
                "pending":pending.as_ref().map(|intent| {
                    let reconcile = ledger.session_request(&intent.create_request).ok().flatten()
                        .filter(|record| matches!(record.state.as_str(), "prepared" | "indeterminate"))
                        .map(|record| record.request_id);
                    pending_selection(intent, reconcile)
                }),
                "segments":ledger.conversation_segments(root)?,
            });
        }
        if active != root {
            // Events from each native segment also live in the root history.
            // Use the same sequence as the desktop's event window so an
            // executor change can't make a fresh status look older.
            result["turn_state"] = ledger.session_turn_state(root)?;
            result["runtime_capabilities"]["supports_native_fork"] = json!(false);
            result["runtime_capabilities"]["supports_side_chat"] = json!(false);
            result["runtime_capabilities"]["supports_file_context"] = json!(false);
            result["native_commands"] = json!([]);
            result["deleted"] = json!(ledger.session_is_deleted(root)?);
            result["history_revision"] = json!(ledger.history_revision(root)?);
        }
        return Ok(result);
    }
    routed(operation, root, &active, value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };

    #[test]
    fn handoff_keeps_the_opening_request_outside_the_recent_window() {
        let directory =
            std::env::temp_dir().join(format!("himind-handoff-{:016x}", rand::random::<u64>()));
        let database = directory.join("ledger.sqlite");
        let ledger = LocalRunLedger::new(database.clone());
        let session = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "handoff",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&session).unwrap();
        let mut row = SessionRuntimeEvent {
            runtime_provider: session.runtime_provider.clone(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: "opening".into(),
            provider_sequence: None,
            turn_id: Some("opening".into()),
            event_type: "message.user".into(),
            occurred_at_ms: None,
            payload: json!({"content": format!("开头目标。\n{}\n只在批准的目录改动\napi_key=fixture-excluded-value\n-----BEGIN PRIVATE KEY-----\nfixture-key-body\n-----END PRIVATE KEY-----", "背景。".repeat(900))}),
        };
        ledger.append_session_event(&row).unwrap();
        row.event_type = "tool.started".into();
        row.payload = json!({});
        for index in 0..52 {
            row.provider_event_id = format!("activity-{index}");
            ledger.append_session_event(&row).unwrap();
        }
        row.event_type = "message.user".into();
        row.provider_event_id = "early-constraint".into();
        row.turn_id = Some("early-constraint".into());
        row.payload = json!({"content": "另请保留只读审批约束"});
        ledger.append_session_event(&row).unwrap();
        row.turn_id = Some("opening".into());
        row.event_type = "message.assistant".into();
        for index in 0..60 {
            row.provider_event_id = format!("answer-{index}");
            row.payload = json!({"content":format!("结果 {index}")});
            ledger.append_session_event(&row).unwrap();
        }
        row.event_type = "turn.completed".into();
        row.provider_event_id = "opening-completed".into();
        row.payload = json!({});
        ledger.append_session_event(&row).unwrap();
        row.event_type = super::super::workflow_artifacts::EVENT_TYPE.into();
        row.provider_event_id = format!("host:workflow-artifact:{}", "a".repeat(64));
        row.payload =
            json!({"message_sequence":1,"artifact":{"name":"交付记录.md","run_id":"internal-run"}});
        ledger
            .append_session_artifact_link(&session.session_id, 1, &row)
            .unwrap();
        row.provider_event_id = format!("host:workflow-artifact:{}", "b".repeat(64));
        row.payload = json!({"message_sequence":2,"artifact":{"name":"无效来源.md"}});
        assert!(ledger
            .append_session_artifact_link(&session.session_id, 2, &row)
            .is_err());
        row.event_type = "tool.completed".into();
        row.provider_event_id = "verified-file".into();
        row.payload = json!({"review":{"origin":"host_file_tool","path":"src/identified.rs",
            "check":{"kind":"file_readback","outcome":"succeeded"},"unified_diff":"PRIVATE_TOOL_CONTENT"}});
        ledger.append_session_event(&row).unwrap();
        let context = handoff(&ledger, &session.session_id).unwrap();
        assert!(context.contains("#1 · 用户最初的请求"));
        assert!(context.contains("开头目标"));
        assert!(context.contains("只在批准的目录改动"));
        assert!(context.contains("#54 · 用户早期补充\n另请保留只读审批约束"));
        assert!(context.contains("结果 59"));
        assert!(!context.contains("fixture-excluded-value"));
        assert!(!context.contains("fixture-key-body"));
        assert!(context.contains("#116 · 已关联产物\n交付记录.md"));
        assert!(context.contains("#117 · 文件回读\nsrc/identified.rs"));
        assert!(!context.contains("无效来源.md"));
        assert!(!context.contains("internal-run"));
        assert!(!context.contains("PRIVATE_TOOL_CONTENT"));
        assert!(context.chars().count() < 6_000);
        let boundary =
            handoff_context(&ledger, &session.session_id, Some((115, "opening".into()))).unwrap();
        assert_eq!(boundary["through"], 115);
        assert!(!boundary["text"].as_str().unwrap().contains("交付记录.md"));
        assert!(
            handoff_context(&ledger, &session.session_id, Some((114, "opening".into()))).is_err()
        );
        rusqlite::Connection::open(database)
            .unwrap()
            .execute(
                "INSERT INTO managed_session_reverted_turns(session_id,turn_id,request_id)
                 VALUES(?1,'early-constraint','revert-fixture')",
                [&session.session_id],
            )
            .unwrap();
        assert!(ledger.handoff_sources(&session.session_id, 115, 0).is_err());
        let reverted = handoff_context(&ledger, &session.session_id, None).unwrap();
        assert_eq!(reverted["history_revision"], 1);
        assert!(!reverted["text"]
            .as_str()
            .unwrap()
            .contains("另请保留只读审批约束"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn switching_waits_for_an_active_turn_and_for_unresolved_delivery() {
        let directory =
            std::env::temp_dir().join(format!("himind-switch-gate-{:016x}", rand::random::<u64>()));
        let path = directory.join("ledger.sqlite");
        let ledger = LocalRunLedger::new(path.clone());
        let session = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "gate",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&session).unwrap();
        assert!(access(&ledger, &session.session_id).is_err());
        assert!(ready(&ledger, &session.session_id).is_ok());
        let intent = SwitchIntent {
            provider: crate::runtime::acp::managed::OPENCODE_PROVIDER.into(),
            access: "workspace_write".into(),
            from: session.runtime_provider.clone(),
            handoff: "Preserve the approved workspace scope.".into(),
            create_request: "pending-switch-fixture".into(),
            first_request: None,
            approval: None,
        };
        ledger
            .save_session_switch(&session.session_id, Some(&intent))
            .unwrap();
        let mut event = SessionRuntimeEvent {
            runtime_provider: session.runtime_provider.clone(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: "gate-1".into(),
            provider_sequence: None,
            turn_id: Some("gate-turn".into()),
            event_type: "turn.started".into(),
            occurred_at_ms: None,
            payload: json!({}),
        };
        ledger.append_session_event(&event).unwrap();
        assert!(ready(&ledger, &session.session_id).is_err());
        drop(ledger);
        let ledger = LocalRunLedger::new(path);
        assert_eq!(
            ledger
                .session_switch(&session.session_id)
                .unwrap()
                .unwrap()
                .create_request,
            intent.create_request
        );
        assert!(ready(&ledger, &session.session_id).is_err());
        event.provider_event_id = "gate-2".into();
        event.event_type = "turn.failed".into();
        event.payload["outcome"] = json!("unknown");
        ledger.append_session_event(&event).unwrap();
        assert!(ready(&ledger, &session.session_id).is_err());
        event.provider_event_id = "gate-3".into();
        event.event_type = "turn.completed".into();
        event.payload["outcome"] = json!("succeeded");
        ledger.append_session_event(&event).unwrap();
        assert!(ready(&ledger, &session.session_id).is_ok());
        ledger
            .pause_managed_session_inbox(&session.session_id, "outcome_unknown")
            .unwrap();
        assert!(ready(&ledger, &session.session_id).is_err());
        assert!(ledger
            .current_session_segment(&session.session_id)
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
