//! Desktop links to workflow outputs recorded in the run ledger.
use super::runtime::{control::SessionRuntimeReference, events::SessionRuntimeEvent};
use crate::agent_core_contracts::{
    InteractionEnvelope, InteractionSource, LocalRun, LocalRunStatus,
};
use crate::store::local_runs::LocalRunLedger;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) const EVENT_TYPE: &str = "host.workflow_artifact";
pub(crate) const EVENT_ID_PREFIX: &str = "host:workflow-artifact:";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionInput {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkInput {
    session_id: String,
    message_sequence: u64,
    run_id: String,
    artifact_id: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceInput {
    session_id: String,
    sequence: u64,
}

#[derive(Deserialize, Serialize)]
struct Artifact {
    run_id: String,
    workflow_id: String,
    artifact_id: String,
    name: String,
    sha256: String,
    updated_at: String,
}

pub(super) const MAX_DOCUMENT_BYTES: usize = 12 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;

pub(super) fn preview_format(path: &Path, bytes: Vec<u8>) -> Result<Value> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "pdf" {
        if !bytes.starts_with(b"%PDF-") {
            return Err("SESSION_ARTIFACT_PREVIEW_FORMAT".into());
        }
        return Ok(
            json!({ "kind": "pdf", "base64": base64::engine::general_purpose::STANDARD.encode(bytes) }),
        );
    }
    if matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp") {
        let (format, mime) = match extension.as_str() {
            "png" => (image::ImageFormat::Png, "image/png"),
            "webp" => (image::ImageFormat::WebP, "image/webp"),
            _ => (image::ImageFormat::Jpeg, "image/jpeg"),
        };
        if image::guess_format(&bytes).ok() != Some(format) {
            return Err("SESSION_ARTIFACT_PREVIEW_FORMAT".into());
        }
        let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
            .into_dimensions()
            .map_err(|_| "SESSION_ARTIFACT_PREVIEW_FORMAT")?;
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 24_000_000 {
            return Err("SESSION_ARTIFACT_PREVIEW_TOO_LARGE".into());
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Ok(json!({ "kind": "image", "url": format!("data:{mime};base64,{encoded}") }));
    }
    if bytes.len() > MAX_TEXT_BYTES {
        return Err("SESSION_ARTIFACT_PREVIEW_TOO_LARGE".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "SESSION_ARTIFACT_PREVIEW_FORMAT")?;
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
    {
        return Err("SESSION_ARTIFACT_PREVIEW_FORMAT".into());
    }
    let kind = if matches!(extension.as_str(), "md" | "markdown") {
        "markdown"
    } else {
        "text"
    };
    Ok(json!({ "kind": kind, "text": text }))
}

fn scoped_workspace(reference: &SessionRuntimeReference) -> Result<PathBuf> {
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    let project = reference
        .project_id
        .as_deref()
        .ok_or("SESSION_PROJECT_INVALID")?;
    let normalized = crate::workspace_registry::normalize_path(workspace)?;
    let registry = crate::workspace_registry::Registry::load()?;
    let hit = crate::workspace_registry::resolve_path(&registry, &normalized)?
        .filter(|entry| entry.project.id == project)
        .ok_or("SESSION_PROJECT_WORKSPACE_MISMATCH")?;
    let canonical = Path::new(workspace).canonicalize()?;
    let registry_root = Path::new(&hit.workspace.path).canonicalize()?;
    if !canonical.is_dir() || !canonical.starts_with(registry_root) {
        return Err("SESSION_PROJECT_WORKSPACE_MISMATCH".into());
    }
    Ok(canonical)
}

fn run_source(
    ledger: &LocalRunLedger,
    run: &LocalRun,
    workspace: &Path,
) -> Result<(InteractionEnvelope, String)> {
    let path = Path::new(&run.workspace_ref);
    if run.status != LocalRunStatus::Succeeded
        || run.source != InteractionSource::Workflow
        || !path.is_absolute()
        || path.canonicalize().ok().as_deref() != Some(workspace)
    {
        return Err("SESSION_ARTIFACT_WORKSPACE_MISMATCH".into());
    }
    let interaction = ledger
        .get_interaction(&run.interaction_id)?
        .filter(|entry| entry.source == InteractionSource::Workflow)
        .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?;
    let workflow = interaction
        .business_context
        .pointer("/workflow/id")
        .and_then(Value::as_str)
        .filter(|value| crate::path_guard::is_safe_dir_name(value))
        .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?
        .to_owned();
    Ok((interaction, workflow))
}

fn artifact_metadata(run: &LocalRun, workflow_id: &str, artifact_id: &str) -> Option<Artifact> {
    let mut matches = run
        .artifacts
        .iter()
        .filter(|item| item.artifact_id == artifact_id);
    let item = matches.next()?;
    if matches.next().is_some()
        || super::runtime::events::native_item_id(artifact_id).is_none()
        || item.sha256.len() != 64
        || !item.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !crate::workflow::artifact_path(&item.uri).is_some_and(|path| path.is_absolute())
    {
        return None;
    }
    let name: String = item
        .name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(180)
        .collect();
    Some(Artifact {
        run_id: run.run_id.clone(),
        workflow_id: workflow_id.into(),
        artifact_id: artifact_id.into(),
        name: if name.trim().is_empty() {
            artifact_id.into()
        } else {
            name
        },
        sha256: item.sha256.to_ascii_lowercase(),
        updated_at: run.updated_at.clone(),
    })
}

pub(crate) fn invoke(
    operation: &str,
    input: Value,
    reference: SessionRuntimeReference,
) -> Result<Value> {
    let ledger = LocalRunLedger::open_default()?;
    let workspace = scoped_workspace(&reference)?;
    if ledger.session_is_deleted(&reference.session_id)? {
        return Err("SESSION_DELETED".into());
    }
    match operation {
        "artifact.list" => {
            let request: SessionInput = serde_json::from_value(input)?;
            if request.session_id != reference.session_id {
                return Err("SESSION_ARTIFACT_SESSION_MISMATCH".into());
            }
            let mut items = Vec::new();
            for run in ledger.recent_successful_workspace_runs(
                reference.workspace_ref.as_deref().unwrap_or_default(),
            )? {
                let Ok((_, workflow)) = run_source(&ledger, &run, &workspace) else {
                    continue;
                };
                for item in &run.artifacts {
                    if let Some(metadata) = artifact_metadata(&run, &workflow, &item.artifact_id) {
                        items.push(metadata);
                    }
                    if items.len() == 50 {
                        return Ok(json!({ "items": items }));
                    }
                }
            }
            Ok(json!({ "items": items }))
        }
        "artifact.link" => {
            let request: LinkInput = serde_json::from_value(input)?;
            if request.session_id != reference.session_id
                || reference.runtime_provider == crate::runtime::PROVIDER_BUILTIN
            {
                return Err("SESSION_ARTIFACT_SESSION_MISMATCH".into());
            }
            let run = ledger
                .get_run(&request.run_id)?
                .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?;
            let (_, workflow) = run_source(&ledger, &run, &workspace)?;
            let artifact = artifact_metadata(&run, &workflow, &request.artifact_id)
                .filter(|item| item.sha256 == request.sha256)
                .ok_or("SESSION_ARTIFACT_SOURCE_CHANGED")?;
            let message = ledger
                .session_event_at(&reference.session_id, request.message_sequence)?
                .ok_or("SESSION_ARTIFACT_MESSAGE_REQUIRED")?;
            let key = serde_json::to_vec(&(
                request.message_sequence,
                &artifact.run_id,
                &artifact.artifact_id,
                &artifact.sha256,
            ))?;
            let event = SessionRuntimeEvent {
                runtime_provider: reference.runtime_provider,
                provider_session_id: reference.provider_session_id,
                provider_event_id: format!("{EVENT_ID_PREFIX}{:x}", Sha256::digest(key)),
                provider_sequence: None,
                turn_id: message.turn_id,
                event_type: EVENT_TYPE.into(),
                occurred_at_ms: None,
                payload: json!({ "artifact": artifact, "message_sequence": request.message_sequence }),
            };
            let linked = ledger.append_session_artifact_link(
                &reference.session_id,
                request.message_sequence,
                &event,
            )?;
            Ok(serde_json::to_value(linked)?)
        }
        "artifact.source" | "artifact.preview" => {
            let request: SourceInput = serde_json::from_value(input)?;
            if request.session_id != reference.session_id {
                return Err("SESSION_ARTIFACT_SESSION_MISMATCH".into());
            }
            let event = ledger
                .session_event_at(&reference.session_id, request.sequence)?
                .filter(|event| {
                    event.event_type == EVENT_TYPE
                        && event.provider_event_id.starts_with(EVENT_ID_PREFIX)
                        && event.runtime_provider == reference.runtime_provider
                        && event.provider_session_id == reference.provider_session_id
                })
                .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?;
            let artifact: Artifact = serde_json::from_value(event.payload["artifact"].clone())?;
            let message_sequence = event.payload["message_sequence"]
                .as_u64()
                .ok_or("SESSION_ARTIFACT_MESSAGE_REQUIRED")?;
            ledger
                .session_event_at(&reference.session_id, message_sequence)?
                .filter(|source| {
                    message_sequence < request.sequence
                        && matches!(
                            source.event_type.as_str(),
                            "message.user" | "message.assistant"
                        )
                        && source.turn_id.is_some()
                        && source.turn_id == event.turn_id
                        && source.runtime_provider == event.runtime_provider
                        && source.provider_session_id == event.provider_session_id
                })
                .ok_or("SESSION_ARTIFACT_MESSAGE_REQUIRED")?;
            let run = ledger
                .get_run(&artifact.run_id)?
                .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?;
            let (interaction, workflow) = run_source(&ledger, &run, &workspace)?;
            artifact_metadata(&run, &workflow, &artifact.artifact_id)
                .filter(|item| {
                    item.sha256 == artifact.sha256 && item.workflow_id == artifact.workflow_id
                })
                .ok_or("SESSION_ARTIFACT_SOURCE_CHANGED")?;
            let verified = crate::app::workflow_manager::verify_historical_run(&interaction, &run)
                .map_err(|_| "SESSION_ARTIFACT_VERIFICATION_FAILED")?;
            let verified_artifact = verified
                .artifacts
                .iter()
                .find(|item| {
                    item.artifact_id == artifact.artifact_id
                        && item.sha256.eq_ignore_ascii_case(&artifact.sha256)
                })
                .ok_or("SESSION_ARTIFACT_VERIFICATION_FAILED")?;
            if operation == "artifact.preview" {
                let path = crate::workflow::artifact_path(&verified_artifact.uri)
                    .ok_or("SESSION_ARTIFACT_SOURCE_UNAVAILABLE")?;
                let size = usize::try_from(verified_artifact.size_bytes)
                    .map_err(|_| "SESSION_ARTIFACT_PREVIEW_TOO_LARGE")?;
                if size > MAX_DOCUMENT_BYTES {
                    return Err("SESSION_ARTIFACT_PREVIEW_TOO_LARGE".into());
                }
                let bytes = crate::scheduler::candidate::read_frozen_artifact(
                    &path,
                    &artifact.sha256,
                    size,
                )
                .map_err(|_| "SESSION_ARTIFACT_SOURCE_CHANGED")?;
                return preview_format(&path, bytes);
            }
            Ok(json!({"run_id":artifact.run_id, "artifact_id":artifact.artifact_id}))
        }
        _ => Err("SESSION_OPERATION_UNSUPPORTED".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_markdown_and_code_as_inert_text() {
        let code = b"<script>alert(1)</script>";
        assert_eq!(
            preview_format(Path::new("output.html"), code.to_vec()).unwrap(),
            json!({"kind":"text", "text":"<script>alert(1)</script>"})
        );
        assert_eq!(
            preview_format(Path::new("report.md"), b"# Title".to_vec()).unwrap(),
            json!({"kind":"markdown", "text":"# Title"})
        );
        assert!(preview_format(Path::new("binary"), b"a\0b".to_vec()).is_err());
        assert!(preview_format(Path::new("too-large.rs"), vec![b'x'; MAX_TEXT_BYTES + 1]).is_err());
    }

    #[test]
    fn document_preview_requires_matching_type_and_preserves_verified_bytes() {
        let pdf = b"%PDF-1.4\n";
        let preview = preview_format(Path::new("report.PDF"), pdf.to_vec()).unwrap();
        assert_eq!(preview["kind"], "pdf");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(preview["base64"].as_str().unwrap())
                .unwrap(),
            pdf
        );
        assert!(preview_format(Path::new("report.pdf"), b"<html>".to_vec()).is_err());
        assert!(preview_format(Path::new("image.png"), pdf.to_vec()).is_err());
        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP1sAAAAASUVORK5CYII=")
            .unwrap();
        let preview = preview_format(Path::new("artifact.png"), png).unwrap();
        assert_eq!(preview["kind"], "image");
        assert!(preview["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
    }
}
