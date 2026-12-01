//! Read committed scheduled result references. Only the desktop preview opens
//! the two explicit artifact types by their committed identity.
//!
//! Gateway/MCP authority and tool activation remain unchanged. A requested project
//! ID is an identity constraint, not a new per-project access grant.
use crate::mission::completion::READ_ONLY_RESULT_SCHEMA;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{error::Error, path::Path, time::Duration};

const MAX_JSON_BYTES: i64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    mission_id: String,
    occurrence_id: String,
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
}

pub(crate) fn input_schema() -> Value {
    let id = json!({"type":"string","minLength":1,"maxLength":256,"pattern":"^[a-zA-Z0-9:._-]+$"});
    json!({
        "type":"object",
        "properties":{"project_id":id,"mission_id":id,"occurrence_id":id},
        "required":["project_id","mission_id","occurrence_id"],"additionalProperties":false
    })
}

pub(crate) fn resolve(input: &Value) -> Result<Value, Box<dyn Error>> {
    let request = request(input)?;
    let path = super::store_path().with_file_name("schedule-occurrences.sqlite3");
    resolve_at(&path, &request)
}

fn request(input: &Value) -> Result<Request, Box<dyn Error>> {
    let request: Request = serde_json::from_value(input.clone())?;
    if [
        &request.project_id,
        &request.mission_id,
        &request.occurrence_id,
    ]
    .into_iter()
    .any(|value| !valid_id(value))
    {
        return Err("mission.result.resolve requires exact bounded identity values".into());
    }
    Ok(request)
}

fn unavailable(code: &str) -> Value {
    json!({"schema_version":"mission_result_refs.v1","result_state":"unavailable","reason_code":code})
}

#[derive(Deserialize)]
struct Target {
    workspace_id: String,
    input: TargetInput,
}
#[derive(Deserialize)]
struct TargetInput {
    project_id: String,
    #[serde(default)]
    execution_mode: String,
    #[serde(default)]
    permission_mode: String,
}

type CommittedRow = (String, String, String, Option<String>, Option<String>);

fn resolve_at(path: &Path, request: &Request) -> Result<Value, Box<dyn Error>> {
    resolve_at_with(path, request, |_, _| Ok(()))
}

fn resolve_at_with(
    path: &Path,
    request: &Request,
    desktop: impl FnOnce(&mut Value, &Value) -> Result<(), Box<dyn Error>>,
) -> Result<Value, Box<dyn Error>> {
    // No parent creation, migration, MissionStore/registry open or recovery call.
    // Normal MCP request audit remains the Gateway's independent responsibility.
    if !path.is_file() {
        return Ok(unavailable("store_unavailable"));
    }
    let connection = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(connection) => connection,
        Err(_) => return Ok(unavailable("store_unavailable")),
    };
    connection.busy_timeout(Duration::from_secs(2))?;
    let row: Option<CommittedRow> = match connection
        .query_row(
            "SELECT schedule_id,mission_id,status,
          CASE WHEN length(CAST(frozen_target AS BLOB))<=?2 THEN frozen_target END,
          CASE WHEN length(CAST(result_json AS BLOB))<=?2 THEN result_json END
         FROM scheduled_mission WHERE id=?1",
            rusqlite::params![request.occurrence_id, MAX_JSON_BYTES],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
    {
        Ok(row) => row,
        // An absent/legacy table is not a license to initialize or migrate.
        Err(_) => return Ok(unavailable("store_unavailable")),
    };
    let Some((schedule, mission, status, target, result)) = row else {
        return Ok(unavailable("result_not_found"));
    };
    let Some(target) = target else {
        return Ok(unavailable("invalid_record"));
    };
    let Ok(target) = serde_json::from_str::<Target>(&target) else {
        return Ok(unavailable("invalid_record"));
    };
    if mission != request.mission_id || target.input.project_id != request.project_id {
        return Ok(unavailable("result_not_found"));
    }
    if !valid_id(&schedule)
        || !valid_id(&target.workspace_id)
        || !matches!(
            status.as_str(),
            "pending"
                | "dispatching"
                | "created"
                | "awaiting_confirmation"
                | "running"
                | "waiting"
                | "completed"
                | "failed"
                | "canceled"
                | "missed"
        )
    {
        return Ok(unavailable("invalid_record"));
    }
    let Some(raw) = result else {
        return Ok(unavailable("invalid_record"));
    };
    let Ok(result) = serde_json::from_str::<Value>(&raw) else {
        return Ok(unavailable("invalid_record"));
    };
    if !result.is_object() {
        return Ok(unavailable("invalid_record"));
    }
    let mut output = json!({
        "schema_version":"mission_result_refs.v1",
        "project_id":request.project_id,"workspace_id":target.workspace_id,
        "mission_id":mission,"occurrence_id":request.occurrence_id,"schedule_id":schedule,
        "occurrence_status":status,
        "provenance":"committed_occurrence_record",
        "artifact_content_validation":"not_opened"
    });
    project_references(&mut output, &result, request, &target, &status);
    desktop(&mut output, &result)?;
    Ok(output)
}

fn project_references(
    output: &mut Value,
    result: &Value,
    request: &Request,
    target: &Target,
    status: &str,
) {
    let Some(published) = result
        .get("scheduled_result")
        .filter(|value| !value.is_null())
    else {
        let needs_attention = result
            .pointer("/completion_publication/state")
            .and_then(Value::as_str)
            == Some("needs_attention");
        output["result_state"] = json!(if needs_attention
            || matches!(status, "failed" | "canceled" | "missed")
        {
            "unavailable"
        } else {
            "publication_pending"
        });
        output["reason_code"] = json!(if needs_attention {
            "publication_needs_attention"
        } else if matches!(status, "failed" | "canceled" | "missed") {
            "terminal_without_published_result"
        } else {
            "not_published"
        });
        return;
    };
    // A running/created projection may lag behind committed publication. A
    // contradictory terminal failure is different: do not export success
    // references until a writer has reconciled the conflicting record.
    if matches!(status, "failed" | "canceled" | "missed") {
        output["result_state"] = json!("unavailable");
        output["reason_code"] = json!("conflicting_terminal_status");
        return;
    }
    let read_only = target.input.permission_mode == "read_only";
    let refs = match published["schema_version"].as_str() {
        Some("scheduled_mission_result.v1") if !read_only => {
            references(published, request, &target.workspace_id, "scheduler")
        }
        Some(READ_ONLY_RESULT_SCHEMA)
            if read_only && target.input.execution_mode == "native_tools" =>
        {
            read_only_references(published, request, &target.workspace_id)
        }
        Some("scheduled_mission_result.v1" | READ_ONLY_RESULT_SCHEMA) => None,
        _ => {
            output["result_state"] = json!("unavailable");
            output["reason_code"] = json!("unsupported_result_schema");
            return;
        }
    };
    match refs {
        Some(references) => {
            // Result publication may commit before occurrence status projection.
            output["result_state"] = json!("available");
            output["references"] = references;
        }
        None => {
            output["result_state"] = json!("unavailable");
            output["reason_code"] = json!("invalid_result_identity");
        }
    }
}

pub(crate) fn published_digest(
    result: &Value,
    occurrence_id: &str,
    mission_id: &str,
) -> Option<String> {
    let published = result.get("scheduled_result")?;
    if !matches!(
        published["schema_version"].as_str(),
        Some("scheduled_mission_result.v1" | READ_ONLY_RESULT_SCHEMA)
    ) || published["mission_status"] != "completed"
        || text(published, "occurrence_id")? != occurrence_id
        || text(published, "mission_id")? != mission_id
    {
        return None;
    }
    Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(published).ok()?)
    ))
}

fn desktop_request(
    mission: &crate::mission::MissionView,
) -> Result<Option<Request>, Box<dyn Error>> {
    let Some(handoff) = mission
        .handoff
        .as_ref()
        .filter(|_| crate::mission::completion::is_scheduled(mission))
    else {
        return Ok(None);
    };
    let project_id = super::scheduled_mission::project_id_for_occurrence(
        &handoff.source_reference,
        &mission.mission_id,
    )?;
    request(&json!({
        "project_id":project_id,"mission_id":mission.mission_id,
        "occurrence_id":handoff.source_reference
    }))
    .map(Some)
}

pub(crate) fn desktop_delivery(
    mission: &crate::mission::MissionView,
) -> Result<Value, Box<dyn Error>> {
    if crate::mission::draft_workspace::is_personal_candidate(mission) {
        let handoff = mission.handoff.as_ref().ok_or("missing Mission handoff")?;
        let mut projection = json!({
            "mission_id":mission.mission_id,
            "occurrence_id":handoff.source_reference,
            "result_state":"publication_pending",
            "reason_code":"not_published",
        });
        if let Some((result, refs)) = personal_delivery(mission)? {
            projection["result_state"] = json!("available");
            projection["result_refs"] = refs;
            projection["project_id"] = result["checkpoint"]["project_id"].clone();
            projection["result_sha256"] = json!(format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&result)?)
            ));
            projection.as_object_mut().unwrap().remove("reason_code");
        }
        return Ok(projection);
    }
    let Some(request) = desktop_request(mission)? else {
        return Ok(Value::Null);
    };
    let path = super::store_path().with_file_name("schedule-occurrences.sqlite3");
    let mut projection = resolve_at_with(&path, &request, |output, result| {
        let digest = (output["result_state"] == "available")
            .then(|| published_digest(result, &request.occurrence_id, &request.mission_id))
            .flatten();
        if let Some(digest) = digest.as_ref() {
            output["result_sha256"] = json!(digest);
        }
        let personal = result.get("personal_weixin_notification").filter(|marker| {
            digest.is_some()
                && super::scheduled_mission::personal_weixin_publication(
                    result,
                    &request.occurrence_id,
                    &request.mission_id,
                )
                .as_ref()
                    == Some(*marker)
        });
        if let Some(marker) = personal.or_else(|| result.get("terminal_notification")) {
            let state = marker["state"].as_str().unwrap_or_default();
            let status = marker["status"].as_str().unwrap_or_default();
            let webhook = matches!(
                state,
                "pending" | "dispatching" | "handed_off" | "uncertain" | "superseded"
            ) && matches!(
                status,
                "candidate_ready"
                    | "read_only_ready"
                    | "needs_attention"
                    | "failed"
                    | "skipped"
                    | "canceled"
            );
            if personal.is_some() || webhook {
                let mut notification = json!({"state":state,"status":status});
                if let Some(attempt_id) = text(marker, "attempt_id") {
                    notification["attempt_id"] = json!(attempt_id);
                }
                if let Some(notification_id) = text(marker, "notification_id") {
                    notification["notification_id"] = json!(notification_id);
                }
                for key in ["channels_delivered", "channels_failed"] {
                    if let Some(count) = marker[key].as_u64() {
                        notification[key] = json!(count);
                    }
                }
                if let Some(digest) = digest.filter(|digest| marker["result_sha256"] == *digest) {
                    notification["result_sha256"] = json!(digest);
                }
                output["notification"] = notification;
            }
        }
        if let Some(references) = output
            .as_object_mut()
            .and_then(|obj| obj.remove("references"))
        {
            output["result_refs"] = references;
        }
        Ok(())
    })?;
    // Keep lookup failures tied to the open Mission, without projecting a
    // schedule or workspace identity that has not been validated.
    projection["mission_id"] = json!(request.mission_id);
    projection["occurrence_id"] = json!(request.occurrence_id);
    projection["project_id"] = json!(request.project_id);
    Ok(projection)
}

/// Explicit desktop detail read. This verifies an existing host snapshot; it
/// never renews an authorization, appends an event, or resumes an attempt.
pub(crate) fn desktop_workspace_preparation(
    mission: &crate::mission::MissionView,
    delivery: &Value,
) -> Result<Value, Box<dyn Error>> {
    let Some(request) = desktop_request(mission)? else {
        return Ok(Value::Null);
    };
    if delivery["provenance"] != "committed_occurrence_record"
        || delivery["mission_id"] != request.mission_id
        || delivery["occurrence_id"] != request.occurrence_id
    {
        return Ok(Value::Null);
    }
    let Some(binding) = super::authorization::binding_snapshot(&request.occurrence_id)? else {
        return Ok(Value::Null);
    };
    let Some(record) = super::authorization::record_snapshot(&binding.authorization)? else {
        return Ok(Value::Null);
    };
    if delivery["workspace_id"] != record.policy.workspace_id
        || delivery["schedule_id"] != binding.schedule_id
        || binding.mission_id != request.mission_id
        || binding.occurrence_id != request.occurrence_id
    {
        return Err("定时候选准备记录与原触发工作区不匹配".into());
    }
    let storage = super::candidate::scheduled_storage_root();
    let receipt =
        super::candidate::completion_receipt(&storage, &binding, &record.policy.source_root)?;
    let projection = workspace_preparation_projection(
        &request,
        &mission.workspace.root,
        &binding,
        &receipt,
        PreparationIdentity {
            project_id: &record.policy.project_id,
            workspace_id: &record.policy.workspace_id,
            schedule_id: &record.policy.schedule_id,
            source_root: &record.policy.source_root,
        },
    )?;
    super::candidate::validate_prepared_snapshot(&receipt, &storage)?;
    Ok(projection)
}

struct PreparationIdentity<'a> {
    project_id: &'a str,
    workspace_id: &'a str,
    schedule_id: &'a str,
    source_root: &'a str,
}

fn workspace_preparation_projection(
    request: &Request,
    workspace_root: &str,
    binding: &super::authorization::Binding,
    receipt: &super::candidate::CandidateReceipt,
    target: PreparationIdentity<'_>,
) -> Result<Value, Box<dyn Error>> {
    let same_path = crate::workspace_registry::paths_equal;
    if binding.mission_id != request.mission_id
        || binding.occurrence_id != request.occurrence_id
        || binding.schedule_id != target.schedule_id
        || target.project_id != request.project_id
        || !valid_id(target.workspace_id)
        || receipt.schema_version != "scheduled_candidate.v1"
        || receipt.occurrence_id != request.occurrence_id
        || !same_path(&binding.candidate_root, workspace_root)
        || !same_path(&receipt.candidate_root, workspace_root)
        || !same_path(&receipt.source_root, target.source_root)
        || same_path(&receipt.source_root, &receipt.candidate_root)
        || receipt.source_manifest_sha256 != binding.source_manifest_sha256
        || receipt.source_manifest_sha256
            != crate::mission::schedule_authorization::sha256(&receipt.files)?
    {
        return Err("定时候选准备记录与当前任务不匹配".into());
    }
    Ok(json!({
        "schema_version":"scheduled_workspace_preparation_review.v1",
        "provenance":"validated_host_snapshot",
        "mission_id":request.mission_id,"occurrence_id":request.occurrence_id,
        "project_id":target.project_id,"workspace_id":target.workspace_id,
        "source_root":receipt.source_root,"candidate_root":receipt.candidate_root,
        "source_head":receipt.source_head,"baseline_head":receipt.baseline_head,
        "source_manifest_sha256":receipt.source_manifest_sha256,
        "receipt_sha256":crate::mission::schedule_authorization::sha256(receipt)?
    }))
}

pub(crate) fn desktop_artifact(
    mission: &crate::mission::MissionView,
    occurrence_id: &str,
    artifact_id: &str,
) -> Result<Value, Box<dyn Error>> {
    if crate::mission::draft_workspace::is_personal_candidate(mission) {
        let (result, refs) = personal_delivery(mission)?.ok_or("正式交付产物尚不可用")?;
        if result["occurrence_id"] != occurrence_id || !valid_id(artifact_id) {
            return Err("artifact request does not match the open Mission".into());
        }
        return artifact_preview(mission, occurrence_id, artifact_id, &result, &refs);
    }
    let request = desktop_request(mission)?
        .filter(|request| request.occurrence_id == occurrence_id && valid_id(artifact_id))
        .ok_or("artifact request does not match the open Mission")?;
    let path = super::store_path().with_file_name("schedule-occurrences.sqlite3");
    let mut preview = None;
    resolve_at_with(&path, &request, |output, result| {
        if output["result_state"] != "available" {
            return Ok(());
        }
        preview = Some(artifact_preview(
            mission,
            occurrence_id,
            artifact_id,
            &result["scheduled_result"],
            &output["references"],
        )?);
        Ok(())
    })?;
    preview.ok_or_else(|| "正式交付产物尚不可用".into())
}

fn personal_delivery(
    mission: &crate::mission::MissionView,
) -> Result<Option<(Value, Value)>, Box<dyn Error>> {
    let store = crate::mission::MissionStore::open_default()?;
    let Some((_, result)) = store.personal_candidate_publication(&mission.mission_id)? else {
        return Ok(None);
    };
    let handoff = mission.handoff.as_ref().ok_or("missing Mission handoff")?;
    let proof = store
        .require_confirmed_draft_workspace(mission)?
        .ok_or("completed Mission has no workspace receipt")?;
    let request = Request {
        project_id: proof.target.project_id,
        mission_id: mission.mission_id.clone(),
        occurrence_id: handoff.source_reference.clone(),
    };
    let refs = references(
        &result,
        &request,
        &proof.target.workspace_id,
        &handoff.source_client,
    )
    .filter(|refs| refs["plan_sha256"] == mission.plan_sha256)
    .ok_or("published result does not match the confirmed Mission")?;
    Ok(Some((result, refs)))
}

fn artifact_preview(
    mission: &crate::mission::MissionView,
    occurrence_id: &str,
    artifact_id: &str,
    published: &Value,
    references: &Value,
) -> Result<Value, Box<dyn Error>> {
    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    let origin = mission.handoff.as_ref().ok_or("missing Mission handoff")?;
    let reference = references["artifacts"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["artifact_id"] == artifact_id))
        .ok_or("artifact was not published for this Mission")?;
    let artifact = published["artifacts"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["artifact_id"] == artifact_id))
        .ok_or("artifact metadata missing from the committed result")?;
    let sha256 = digest(reference, "sha256").ok_or("artifact digest is invalid")?;
    let size = reference["size_bytes"]
        .as_u64()
        .and_then(|size| usize::try_from(size).ok())
        .ok_or("artifact size is invalid")?;
    let uri = artifact["uri"]
        .as_str()
        .ok_or("artifact reference has no file")?;
    let bytes = match reference["kind"].as_str() {
        Some("scheduled_diff") => {
            let storage = if origin.source_client == "scheduler-candidate" {
                super::candidate::scheduled_storage_root()
            } else {
                crate::mission::draft_workspace::storage_root()
            };
            super::candidate::read_mission_diff(&storage, occurrence_id, uri, &sha256, size)?
        }
        Some("development_checkpoint") => {
            if size > MAX_JSON_BYTES as usize {
                return Err("checkpoint exceeds the artifact size limit".into());
            }
            let checkpoint = &published["checkpoint"];
            let id = text(checkpoint, "checkpoint_id")
                .filter(|id| {
                    id.strip_prefix("devcp_").is_some_and(|sha| {
                        sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                })
                .ok_or("checkpoint ID is invalid")?;
            let root = Path::new(&mission.workspace.root).canonicalize()?;
            let repository = Path::new(
                checkpoint["repository_root"]
                    .as_str()
                    .ok_or("checkpoint has no repository")?,
            )
            .canonicalize()?;
            if !root.starts_with(&repository) {
                return Err("checkpoint does not belong to this Mission workspace".into());
            }
            let expected = repository
                .join(".himind")
                .join("checkpoints")
                .join(format!("{id}.json"));
            if Path::new(uri) != expected {
                return Err("checkpoint file does not match the published identity".into());
            }
            super::candidate::read_frozen_artifact(&expected, &sha256, size)?
        }
        _ => return Err("unsupported scheduled artifact type".into()),
    };
    let size = bytes.len().min(MAX_PREVIEW_BYTES);
    let mut end = size;
    while end > 0 && end < bytes.len() && bytes[end] & 0b1100_0000 == 0b1000_0000 {
        end -= 1;
    }
    Ok(json!({
        "artifact_id":artifact_id, "sha256":sha256,
        "text":String::from_utf8_lossy(&bytes[..end]), "truncated":end < bytes.len()
    }))
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|value| valid_id(value))
}

fn digest(value: &Value, key: &str) -> Option<String> {
    let raw = value.get(key)?.as_str()?;
    (raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| raw.to_owned())
}

// Match the current producer's SHA-1 Git object contract. Do not silently
// reinterpret an arbitrary identifier as a frozen Git baseline or tree.
fn git_object_id<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let raw = value.get(key)?.as_str()?;
    (raw.len() == 40 && raw.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(raw)
}

fn read_only_references(published: &Value, request: &Request, workspace_id: &str) -> Option<Value> {
    if published["mission_status"] != "completed"
        || text(published, "mission_id")? != request.mission_id
        || text(published, "occurrence_id")? != request.occurrence_id
        || text(published, "project_id")? != request.project_id
        || text(published, "workspace_id")? != workspace_id
        || published.get("checkpoint").is_some()
        || published.get("artifacts").is_some()
    {
        return None;
    }
    let recorded_checks = published.get("checks")?.as_array()?;
    if recorded_checks.is_empty() || recorded_checks.len() > 128 {
        return None;
    }
    let mut task_ids = std::collections::BTreeSet::new();
    let mut checks = Vec::with_capacity(recorded_checks.len());
    for check in recorded_checks {
        let task_id = text(check, "task_id")?;
        let implementation = text(check, "implementation_run_id")?;
        let verification = text(check, "verification_run_id")?;
        if check["verification_passed"] != true
            || implementation == verification
            || !task_ids.insert(task_id)
        {
            return None;
        }
        checks.push(json!({
            "task_id":task_id,
            "implementation_run_id":implementation,
            "verified_by_task_id":text(check,"verified_by_task_id")?,
            "verification_run_id":verification,
            "recorded_verification_passed":true
        }));
    }
    Some(json!({
        "kind":"read_only_check",
        "plan_sha256":digest(published, "plan_sha256")?,
        "checks":checks,
        "artifacts":[]
    }))
}

fn references(
    published: &Value,
    request: &Request,
    workspace_id: &str,
    client: &str,
) -> Option<Value> {
    if text(published, "mission_id")? != request.mission_id
        || text(published, "occurrence_id")? != request.occurrence_id
        || published["mission_status"] != "completed"
    {
        return None;
    }
    let plan = digest(published, "plan_sha256")?;
    let checkpoint = published.get("checkpoint")?;
    if checkpoint["schema_version"] != "development_checkpoint.v1"
        || text(checkpoint, "project_id")? != request.project_id
        || text(checkpoint, "target_id")? != workspace_id
        || checkpoint.pointer("/created_by/client")?.as_str()? != client
        || checkpoint.pointer("/created_by/session_id")?.as_str()? != request.mission_id
    {
        return None;
    }
    let checkpoint_id = text(checkpoint, "checkpoint_id")?;
    let tree = git_object_id(checkpoint, "tree_digest")?;
    let baseline_head = git_object_id(checkpoint, "commit_sha")?;
    let mut workspace_receipt = None;
    let recorded_checks = published.get("checks")?.as_array()?;
    if recorded_checks.is_empty() || recorded_checks.len() > 128 {
        return None;
    }
    let mut checks = Vec::new();
    for check in recorded_checks {
        if check["verification_passed"] != true {
            return None;
        }
        checks.push(json!({
            "task_id":text(check,"task_id")?,
            "verified_by_task_id":text(check,"verified_by_task_id")?,
            "verification_run_id":text(check,"verification_run_id")?,
            "recorded_verification_passed":true
        }));
    }
    let recorded_artifacts = published.get("artifacts")?.as_array()?;
    if recorded_artifacts.len() > 64 {
        return None;
    }
    let mut artifacts = Vec::new();
    let mut checkpoint_seen = false;
    let mut diff_seen = false;
    for artifact in recorded_artifacts {
        match artifact["artifact_type"].as_str()? {
            "development_checkpoint" => {
                if checkpoint_seen || artifact["artifact_id"] != "development-checkpoint" {
                    return None;
                }
                checkpoint_seen = true;
                artifacts.push(json!({
                    "kind":"development_checkpoint","artifact_id":"development-checkpoint",
                    "checkpoint_id":checkpoint_id,"sha256":digest(artifact,"sha256")?,
                    "size_bytes":artifact.get("size_bytes")?.as_u64()?
                }));
            }
            "git_patch" if artifact["schema_version"] == "scheduled_mission_diff.v1" => {
                let sha = digest(artifact, "sha256")?;
                let receipt = digest(artifact, "workspace_receipt_sha256")?;
                if diff_seen
                    || artifact["artifact_id"] != format!("scheduled-diff-{sha}")
                    || text(artifact, "mission_id")? != request.mission_id
                    || text(artifact, "occurrence_id")? != request.occurrence_id
                    || digest(artifact, "plan_sha256")? != plan
                    || text(artifact, "checkpoint_id")? != checkpoint_id
                    || git_object_id(artifact, "tree_digest")? != tree
                    || git_object_id(artifact, "baseline_head")? != baseline_head
                    || !checkpoint.get("artifacts")?.as_array()?.contains(artifact)
                {
                    return None;
                }
                diff_seen = true;
                // This is the digest recorded by the committed result. It is
                // not authentication of a separately opened workspace receipt.
                workspace_receipt = Some(receipt);
                artifacts.push(json!({
                    "kind":"scheduled_diff","artifact_id":artifact["artifact_id"],"sha256":sha,
                    "checkpoint_id":checkpoint_id,"size_bytes":artifact.get("size_bytes")?.as_u64()?
                }));
            }
            // Unknown types stay local. They cannot inject a generic file opener.
            _ => {}
        }
    }
    if !checkpoint_seen || !diff_seen {
        return None;
    }
    Some(json!({
        "plan_sha256":plan,
        "checkpoint":{"checkpoint_id":checkpoint_id,"target_id":workspace_id,
            "tree_digest":tree,"baseline_head":baseline_head},
        "workspace_receipt_sha256":workspace_receipt?,
        "workspace_receipt_validation":"recorded_digest_only",
        "checks":checks,"artifacts":artifacts
    }))
}

#[cfg(test)]
pub(super) mod tests;
