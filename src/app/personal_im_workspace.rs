//! Settings IPC for explicit grants to a local personal IM endpoint.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{State, WebviewWindow};

use crate::{
    store::local_runs::channel_workspace_grants::{
        WorkspaceGrantDraft, WorkspaceGrantRef, WorkspaceOperationClass,
    },
    workspace_registry::Registry,
};

use super::{
    personal_im::{activation_inputs, is_settings_document},
    personal_im_worker::now_seconds,
};

const MAX_PREVIEWS: usize = 24;
const PREVIEW_LIFETIME: Duration = Duration::from_secs(120);
const UNAVAILABLE: &str = "PERSONAL_IM_WORKSPACE_UNAVAILABLE";
const STALE: &str = "PERSONAL_IM_WORKSPACE_PREVIEW_STALE";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct InstanceTarget {
    instance_id: String,
    generation: u64,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WorkspaceAction {
    List {
        instance_id: String,
        generation: u64,
    },
    Preview {
        instance_id: String,
        generation: u64,
        project_id: String,
        workspace_id: String,
        access: WorkspaceOperationClass,
        duration_seconds: u32,
    },
    Confirm {
        instance_id: String,
        generation: u64,
        preview_id: String,
    },
    Revoke {
        instance_id: String,
        generation: u64,
        grant_id: String,
        revision: u64,
    },
}

impl WorkspaceAction {
    fn target(&self) -> InstanceTarget {
        let (instance_id, generation) = match self {
            Self::List {
                instance_id,
                generation,
            }
            | Self::Preview {
                instance_id,
                generation,
                ..
            }
            | Self::Confirm {
                instance_id,
                generation,
                ..
            }
            | Self::Revoke {
                instance_id,
                generation,
                ..
            } => (instance_id, generation),
        };
        InstanceTarget {
            instance_id: instance_id.clone(),
            generation: *generation,
        }
    }
}

struct Preview {
    target: InstanceTarget,
    draft: WorkspaceGrantDraft,
    workspace_label: String,
    access: WorkspaceOperationClass,
    expires_at: i64,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct WorkspaceState(Arc<Mutex<HashMap<String, Preview>>>);

#[tauri::command]
pub(super) async fn workspace(
    window: WebviewWindow,
    state: State<'_, WorkspaceState>,
    action: WorkspaceAction,
) -> Result<Value, String> {
    if window.label() != "settings" || !window.url().is_ok_and(|url| is_settings_document(&url)) {
        return Err("PERSONAL_IM_DESKTOP_REQUIRED".into());
    }
    let previews = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || dispatch(&previews, action))
        .await
        .map_err(|_| "PERSONAL_IM_WORKER_UNAVAILABLE")?
}

fn dispatch(
    previews: &Mutex<HashMap<String, Preview>>,
    action: WorkspaceAction,
) -> Result<Value, String> {
    let target = action.target();
    let (ledger, owner, secrets) = activation_inputs()?;
    let route = ledger
        .weixin_active_route(
            &target.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            target.generation,
            &secrets,
        )
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    // A05 is the only operation in this integration candidate.
    let access_classes = [WorkspaceOperationClass::ReadOnly];
    let registry = Registry::load().map_err(|_| UNAVAILABLE)?;
    let now = now_seconds();
    if now < 0 {
        return Err(UNAVAILABLE.into());
    }

    match action {
        WorkspaceAction::List { .. } => {
            let mut choices = registry
                .workspaces
                .iter()
                .filter_map(|entry| {
                    let label = workspace_label(&registry, &entry.project_id, &entry.id)?;
                    Some((label, entry.project_id.as_str(), entry.id.as_str()))
                })
                .collect::<Vec<_>>();
            choices.sort();
            let choices = choices.into_iter().map(|(label, project_id, workspace_id)| {
                json!({ "label": label, "project_id": project_id, "workspace_id": workspace_id })
            }).collect::<Vec<_>>();

            let grants = ledger
                .list_channel_workspace_grants(
                    &owner,
                    &route.endpoint,
                    target.generation,
                    &registry,
                    now,
                )
                .map_err(|_| UNAVAILABLE)?;
            let grants = grants.into_iter().filter_map(|grant| {
                let label = workspace_label(&registry, &grant.project_id, &grant.workspace_id)?;
                Some(json!({
                    "grant_id": grant.reference.grant_id, "revision": grant.reference.revision,
                    "workspace_label": label, "access": grant.operation, "expires_at": grant.expires_at,
                }))
            }).collect::<Vec<_>>();
            Ok(json!({"choices": choices, "grants": grants, "allowed_operations": access_classes}))
        }
        WorkspaceAction::Preview {
            project_id,
            workspace_id,
            access,
            duration_seconds,
            ..
        } => {
            if !matches!(duration_seconds, 3_600 | 86_400) || !access_classes.contains(&access) {
                return Err(UNAVAILABLE.into());
            }
            let label =
                workspace_label(&registry, &project_id, &workspace_id).ok_or(UNAVAILABLE)?;
            let expires_at = now
                .checked_add(i64::from(duration_seconds))
                .ok_or(UNAVAILABLE)?;
            let draft = ledger
                .prepare_channel_workspace_grant(
                    &owner,
                    &route.endpoint,
                    target.generation,
                    &registry,
                    &project_id,
                    &workspace_id,
                    access,
                    now,
                    expires_at,
                )
                .map_err(|_| UNAVAILABLE)?;
            let mut previews = previews.lock().map_err(|_| UNAVAILABLE)?;
            let instant = Instant::now();
            previews.retain(|_, preview| preview.deadline > instant);
            if previews.len() >= MAX_PREVIEWS {
                return Err(UNAVAILABLE.into());
            }
            let preview_id = format!("workspace-preview-{:032x}", rand::random::<u128>());
            let response = json!({
                "preview_id": preview_id, "workspace_label": label,
                "canonical_root": draft.canonical_root(), "access": access, "expires_at": expires_at,
            });
            previews.insert(
                preview_id,
                Preview {
                    target,
                    draft,
                    workspace_label: label,
                    access,
                    expires_at,
                    deadline: instant + PREVIEW_LIFETIME,
                },
            );
            Ok(response)
        }
        WorkspaceAction::Confirm { preview_id, .. } => {
            let previews = previews.lock().map_err(|_| UNAVAILABLE)?;
            let preview = previews.get(&preview_id).ok_or(STALE)?;
            if preview.target != target
                || preview.deadline <= Instant::now()
                || !access_classes.contains(&preview.access)
            {
                return Err(STALE.into());
            }
            let reference = ledger
                .issue_confirmed_channel_workspace_grant(&owner, &registry, &preview.draft, now)
                .map_err(|_| STALE)?;
            Ok(json!({
                "grant_id": reference.grant_id, "revision": reference.revision,
                "workspace_label": preview.workspace_label, "access": preview.access,
                "expires_at": preview.expires_at,
            }))
        }
        WorkspaceAction::Revoke {
            grant_id, revision, ..
        } => {
            let reference = WorkspaceGrantRef { grant_id, revision };
            ledger
                .revoke_channel_workspace_grant_for_instance(
                    &owner,
                    &reference,
                    &target.instance_id,
                    target.generation,
                    now,
                )
                .map_err(|_| UNAVAILABLE)?;
            Ok(json!({"revoked": true}))
        }
    }
}

fn workspace_label(registry: &Registry, project_id: &str, workspace_id: &str) -> Option<String> {
    let project = registry.project(project_id)?;
    let workspace = registry
        .workspaces
        .iter()
        .find(|entry| entry.project_id == project_id && entry.id == workspace_id)?;
    let basename = std::path::Path::new(&workspace.path)
        .file_name()?
        .to_str()?;
    Some(format!("{} · {}", project.display_name(), basename))
}
