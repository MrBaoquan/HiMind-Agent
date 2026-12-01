//! Desktop pairing and activation. Registration is scoped to the Settings webview.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{Manager, State, WebviewWindow, Wry};

use crate::channels::credentials::ChannelSecretStore;
use crate::channels::local_identity;
use crate::channels::weixin_pairing_host::{
    WeixinHostAttemptId, WeixinHostProvisioning, WeixinPairingHost, WeixinPairingHostStatus,
};
use crate::store::local_runs::weixin_provisioning::{WeixinActivation, WeixinProvisioningState};
use crate::store::{local_runs::LocalRunLedger, paths::agent_home};

type HostSlot = Arc<Mutex<Option<Arc<WeixinPairingHost>>>>;

#[derive(Default)]
struct PairingState(HostSlot);

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum PairingAction {
    ExecutionProviders,
    Providers,
    List,
    QrBegin,
    QrPoll {
        attempt_id: String,
    },
    QrCancel {
        attempt_id: String,
    },
    SenderBegin {
        instance_id: String,
    },
    SenderPoll {
        attempt_id: String,
    },
    SenderCancel {
        attempt_id: String,
    },
    Activate {
        instance_id: String,
        generation: u64,
        execution_provider_id: String,
    },
    Disconnect {
        instance_id: String,
        generation: u64,
    },
    SetControl {
        instance_id: String,
        generation: u64,
        expected_revision: u32,
        enabled: bool,
        control: WeixinControl,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WeixinControl {
    Respond,
    Interrupt,
}

pub(super) fn plugin(
    gateway: crate::capability::service::CapabilityGateway,
) -> tauri::plugin::TauriPlugin<Wry> {
    tauri::plugin::Builder::new("personal-im")
        .setup(move |app, _| {
            app.manage(PairingState::default());
            app.manage(super::personal_im_workspace::WorkspaceState::default());
            match super::personal_im_worker::start(gateway) {
                Ok(supervisor) => {
                    app.manage(supervisor);
                }
                Err(_) => crate::app::crash::record_event("error", "个人消息接收器未启动"),
            }
            Ok(())
        })
        .on_event(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(supervisor) =
                    app.try_state::<super::personal_im_worker::ReceiverSupervisor>()
                {
                    supervisor.stop_for_exit();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            pairing,
            super::personal_im_chat::chat,
            super::personal_im_workspace::workspace
        ])
        .build()
}

// Use the same explicit URL allowlist on navigation and when dispatching IPC.
pub(super) fn is_settings_document(url: &tauri::Url) -> bool {
    let embedded = if cfg!(windows) {
        matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost")
    } else {
        url.scheme() == "tauri" && url.host_str() == Some("localhost")
    };
    embedded
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "/" | "/index.html")
}

#[tauri::command]
async fn pairing(
    window: WebviewWindow,
    state: State<'_, PairingState>,
    action: PairingAction,
) -> Result<Value, String> {
    if window.label() != "settings" || !window.url().is_ok_and(|url| is_settings_document(&url)) {
        return Err("PERSONAL_IM_DESKTOP_REQUIRED".into());
    }
    let slot = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || dispatch(&slot, action))
        .await
        .map_err(|_| "PERSONAL_IM_WORKER_UNAVAILABLE")?
}

fn dispatch(slot: &HostSlot, action: PairingAction) -> Result<Value, String> {
    if matches!(action, PairingAction::ExecutionProviders) {
        return Ok(json!({
            "execution_providers": crate::session_service::personal_chat::execution_provider_choices()
        }));
    }
    if matches!(action, PairingAction::Providers) {
        // The catalog uses only bundled declarations. It opens neither the
        // local pairing host nor a WeChat connection.
        let registry = crate::channels::weixin_work::personal_provider_registry()?;
        return Ok(json!({"providers": registry.settings_catalog()}));
    }
    let host = open_host(slot, matches!(action, PairingAction::QrBegin))?;
    let Some(host) = host else {
        return if matches!(action, PairingAction::List) {
            Ok(json!({"instances":[]}))
        } else {
            Err("PERSONAL_IM_ATTEMPT_UNAVAILABLE".into())
        };
    };
    let fault =
        |error: crate::channels::weixin_pairing_host::WeixinPairingHostError| error.to_string();
    let attempt = |id: String| WeixinHostAttemptId::decode(&id).map_err(fault);
    let status = match action {
        PairingAction::ExecutionProviders => {
            unreachable!("execution-provider catalog handled before opening pairing host")
        }
        PairingAction::Providers => unreachable!("metadata-only action handled before pairing"),
        PairingAction::List => {
            let mut instances = host
                .list_provisioning()
                .map_err(fault)?
                .into_iter()
                .map(instance_view)
                .collect::<Vec<_>>();
            let (ledger, identity, secrets) = activation_inputs()?;
            let ready = ledger
                .list_weixin_active_routes(
                    &identity.installation_id,
                    &identity.local_principal_id,
                    32,
                    &secrets,
                )
                .map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?
                .into_iter()
                .map(|route| {
                    (
                        (
                            route.activation.instance_id.clone(),
                            route.activation.generation,
                        ),
                        route,
                    )
                })
                .collect::<HashMap<_, _>>();
            let configured = ledger
                .list_weixin_configured(&identity.installation_id, &identity.local_principal_id, 32)
                .map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?;
            let configured_views = configured
                .into_iter()
                .map(|mut activation| {
                    let route = ready.get(&(activation.instance_id.clone(), activation.generation));
                    let active = route.is_some();
                    if let Some(route) = route {
                        activation.managed_session_id = ledger
                            .selected_weixin_chat(
                                route,
                                &identity.installation_id,
                                &identity.local_principal_id,
                            )
                            .map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?;
                    }
                    let execution_provider_pin = match personal_chat_provider_pin_for_session(
                        &ledger,
                        &identity.installation_id,
                        &identity.local_principal_id,
                        &activation.managed_session_id,
                    ) {
                        Ok(pin) => pin,
                        Err(error) if !active && error == crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED => None,
                        Err(error) => return Err(error),
                    };
                    let execution_provider_health =
                        personal_chat_provider_pin_health(execution_provider_pin.as_ref());
                    let mut view = configured_instance_view(
                        activation.clone(),
                        active,
                        execution_provider_pin
                            .as_ref()
                            .map(|pin| pin.provider_id.as_str()),
                        Some(execution_provider_health),
                    );
                    if active {
                        view["respond_permission"] = json!(ledger
                            .weixin_respond_grant(
                                &identity.installation_id,
                                &identity.local_principal_id,
                                &activation.instance_id,
                                activation.generation,
                                &secrets,
                            )
                            .map_err(|_| "PERSONAL_IM_RESPOND_UNAVAILABLE")?);
                        view["interrupt_permission"] = json!(ledger
                            .weixin_interrupt_grant(
                                &identity.installation_id,
                                &identity.local_principal_id,
                                &activation.instance_id,
                                activation.generation,
                                &secrets,
                            )
                            .map_err(|_| "PERSONAL_IM_INTERRUPT_UNAVAILABLE")?);
                        if let Some(health) =
                            super::personal_im_worker::receive_health(&identity, &activation)
                        {
                            view["receive_health"] = json!(health);
                        }
                    }
                    Ok(view)
                })
                .collect::<Result<Vec<_>, String>>()?;
            instances.extend(configured_views);
            return Ok(json!({ "instances": instances }));
        }
        PairingAction::QrBegin => {
            let start = host.begin_pairing().map_err(fault)?;
            return Ok(json!({
                "attempt_id":start.attempt_id.encode(),
                "expires_in_seconds":start.expires_at.saturating_duration_since(Instant::now()).as_secs(),
                "display_payload":start.display_payload,
            }));
        }
        PairingAction::QrPoll { attempt_id } => host.poll_pairing(attempt(attempt_id)?),
        PairingAction::QrCancel { attempt_id } => host.cancel_pairing(attempt(attempt_id)?),
        PairingAction::SenderBegin { instance_id } => {
            let start = host.begin_sender_proof(&instance_id).map_err(fault)?;
            return Ok(json!({"attempt_id":start.attempt_id.encode(),"challenge":start.challenge}));
        }
        PairingAction::SenderPoll { attempt_id } => host.poll_sender_proof(attempt(attempt_id)?),
        PairingAction::SenderCancel { attempt_id } => {
            host.cancel_sender_proof(attempt(attempt_id)?)
        }
        PairingAction::Activate {
            instance_id,
            generation,
            execution_provider_id,
        } => {
            return activate_weixin(&instance_id, generation, &execution_provider_id);
        }
        PairingAction::Disconnect {
            instance_id,
            generation,
        } => {
            return disconnect_weixin(&instance_id, generation);
        }
        PairingAction::SetControl {
            instance_id,
            generation,
            expected_revision,
            enabled,
            control,
        } => {
            let (ledger, identity, secrets) = activation_inputs()?;
            let args = (
                &identity.installation_id,
                &identity.local_principal_id,
                &instance_id,
            );
            let permission = match control {
                WeixinControl::Respond => json!(ledger
                    .set_weixin_respond_grant(
                        args.0,
                        args.1,
                        args.2,
                        generation,
                        expected_revision,
                        enabled,
                        &secrets,
                    )
                    .map_err(|_| "PERSONAL_IM_RESPOND_UNAVAILABLE")?),
                WeixinControl::Interrupt => json!(ledger
                    .set_weixin_interrupt_grant(
                        args.0,
                        args.1,
                        args.2,
                        generation,
                        expected_revision,
                        enabled,
                        &secrets,
                    )
                    .map_err(|_| "PERSONAL_IM_INTERRUPT_UNAVAILABLE")?),
            };
            return Ok(
                json!({"instance_id": instance_id, "generation": generation, "permission": permission}),
            );
        }
    };
    status.map(status_view).map_err(fault)
}

pub(super) fn activation_inputs() -> Result<
    (
        LocalRunLedger,
        local_identity::LocalChannelIdentity,
        ChannelSecretStore,
    ),
    String,
> {
    let identity = local_identity::load(&agent_home())?.ok_or("PERSONAL_IM_ATTEMPT_UNAVAILABLE")?;
    let ledger = LocalRunLedger::open_default().map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?;
    Ok((ledger, identity, ChannelSecretStore::default()))
}

fn activate_weixin(
    instance_id: &str,
    generation: u64,
    execution_provider_id: &str,
) -> Result<Value, String> {
    use crate::runtime::acp::deepseek_chat_only;

    let (ledger, identity, secrets) = activation_inputs()?;
    let installation = &identity.installation_id;
    let principal = &identity.local_principal_id;
    let next = generation
        .checked_add(1)
        .ok_or("PERSONAL_IM_ACTIVATION_STALE")?;
    if let Some(route) = ledger
        .weixin_active_route(instance_id, installation, principal, next, &secrets)
        .map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?
    {
        let pinned_provider = personal_chat_provider_pin_for_session(
            &ledger,
            installation,
            principal,
            &route.activation.managed_session_id,
        )?;
        let pinned_provider = run_if_selected_provider_matches_pin(
            execution_provider_id,
            pinned_provider.as_ref().map(|pin| pin.provider_id.as_str()),
            || {
                crate::session_service::personal_chat::require_current_provider_pin(
                    pinned_provider.as_ref(),
                )
            },
        )?;
        return Ok(json!({
            "state":"active",
            "instance":configured_instance_view(
                route.activation,
                true,
                Some(pinned_provider.provider_id.as_str()),
                Some("ready"),
            )
        }));
    }
    let staged = ledger
        .weixin_provisioning(instance_id, installation, principal)
        .map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?
        .ok_or("PERSONAL_IM_ACTIVATION_STALE")?;
    if staged.instance.generation != generation
        || !matches!(staged.state, WeixinProvisioningState::SenderVerified { .. })
    {
        return Err("PERSONAL_IM_ACTIVATION_STALE".into());
    }
    let key = serde_json::to_vec(&(installation, principal, instance_id, generation))
        .map_err(|_| "PERSONAL_IM_ACTIVATION_STALE")?;
    let request_id = format!("personal-weixin-{:x}", Sha256::digest(key));
    let session = create_personal_chat_with_selected_provider(
        execution_provider_id,
        |provider_id| {
            crate::session_service::personal_chat::create_for_provider(
                &ledger,
                installation,
                principal,
                &request_id,
                crate::store::local_runs::channel_session_profiles::PersonalChatChannelRoutePin {
                    instance_id: instance_id.to_owned(),
                    generation: next,
                },
                deepseek_chat_only::POLICY_VERSION,
                &deepseek_chat_only::policy_hash(),
                provider_id,
                crate::store::local_runs::channel_session_profiles::PersonalChatExecutionScope::ChatOnlyNoWorkspace,
            )
        },
    )?;
    let session_id = session["session"]["session_id"]
        .as_str()
        .ok_or("PERSONAL_IM_CHAT_UNAVAILABLE")?;
    let pinned_provider = session["session"]["runtime_provider"]
        .as_str()
        .ok_or("PERSONAL_IM_EXECUTION_PROVIDER_PINNED")?;
    let activation = ledger
        .activate_weixin_provisioning(
            instance_id,
            installation,
            principal,
            staged.revision,
            session_id,
            super::personal_im_worker::now_seconds(),
            &secrets,
        )
        .map_err(|_| "PERSONAL_IM_ACTIVATION_UNAVAILABLE")?;
    Ok(json!({
        "state":"active",
        "instance":configured_instance_view(activation, true, Some(pinned_provider), Some("ready"))
    }))
}

fn run_if_selected_provider_matches_pin<T>(
    selected_provider_id: &str,
    pinned_provider_id: Option<&str>,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if pinned_provider_id != Some(selected_provider_id) {
        return Err("PERSONAL_IM_EXECUTION_PROVIDER_PINNED".into());
    }
    action()
}

fn create_personal_chat_with_selected_provider(
    selected_provider_id: &str,
    create: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    let session = create(selected_provider_id)?;
    if session["session"]["runtime_provider"].as_str() != Some(selected_provider_id) {
        return Err("PERSONAL_IM_EXECUTION_PROVIDER_PINNED".into());
    }
    Ok(session)
}

fn personal_chat_provider_pin_for_session(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    session_id: &str,
) -> Result<
    Option<crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin>,
    String,
> {
    ledger
        .personal_chat_session_profile(session_id, installation_id, local_principal_id)
        .map(|profile| {
            profile.and_then(|profile| {
                profile
                    .create_binding
                    .execution_provider
                    .filter(|pin| pin.provider_id == profile.binding.runtime_provider)
            })
        })
        .map_err(|error| {
            if error.to_string() == crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED {
                crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED.into()
            } else {
                "PERSONAL_IM_STORE_UNAVAILABLE".into()
            }
        })
}

fn personal_chat_provider_pin_health(
    pinned: Option<
        &crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
    >,
) -> &'static str {
    let Some(pinned) = pinned else {
        return "pin_missing";
    };
    let current = crate::session_service::personal_chat::current_provider_pin(&pinned.provider_id);
    personal_chat_provider_pin_health_with_current(Some(pinned), current)
}

fn personal_chat_provider_pin_health_with_current(
    pinned: Option<
        &crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
    >,
    current: Result<
        crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
        String,
    >,
) -> &'static str {
    let Some(pinned) = pinned else {
        return "pin_missing";
    };
    match current {
        Ok(current) if current == *pinned => "ready",
        Ok(_) => "version_drift",
        Err(error)
            if matches!(
                error.as_str(),
                "PERSONAL_CHAT_EXECUTION_PROVIDER_UNAVAILABLE"
                    | "CLAUDE_RUNTIME_UNAVAILABLE"
                    | "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE"
            ) =>
        {
            "unavailable"
        }
        Err(_) => "unverifiable",
    }
}

fn disconnect_weixin(instance_id: &str, generation: u64) -> Result<Value, String> {
    let (ledger, identity, secrets) = activation_inputs()?;
    let now = super::personal_im_worker::now_seconds();
    let tombstone = ledger
        .disconnect_weixin_provisioning(
            instance_id,
            &identity.installation_id,
            &identity.local_principal_id,
            generation,
            now,
        )
        .map_err(|error| match error.to_string().as_str() {
            "WEIXIN_DISCONNECT_STALE" | "WEIXIN_DISCONNECT_NOT_FOUND" => {
                "PERSONAL_IM_DISCONNECT_STALE"
            }
            _ => "PERSONAL_IM_DISCONNECT_UNAVAILABLE",
        })?;
    // The route is already fenced. The supervisor retries broker cleanup if this save fails.
    if secrets.retire_instance(&tombstone).is_ok() {
        let _ = ledger.complete_weixin_credential_cleanup(
            &tombstone,
            &identity.installation_id,
            &identity.local_principal_id,
            now,
        );
    }
    Ok(json!({"state":"disconnected","instance_id":instance_id}))
}

fn configured_instance_view(
    value: WeixinActivation,
    active: bool,
    execution_provider_id: Option<&str>,
    execution_provider_health: Option<&str>,
) -> Value {
    json!({
        "instance_id":value.instance_id,
        "generation":value.generation,
        "sender_verified":true,
        "active":active,
        "reconnect_required":!active,
        "managed_session_id":value.managed_session_id,
        "execution_provider_id":execution_provider_id,
        "execution_provider_health":execution_provider_health,
    })
}

fn open_host(
    slot: &HostSlot,
    create_owner: bool,
) -> Result<Option<Arc<WeixinPairingHost>>, String> {
    let mut host = slot.lock().map_err(|_| "PERSONAL_IM_HOST_UNAVAILABLE")?;
    if let Some(existing) = host.as_ref() {
        return Ok(Some(existing.clone()));
    }
    let root = agent_home();
    let identity = if create_owner {
        Some(local_identity::get_or_create(&root)?)
    } else {
        local_identity::load(&root)?
    };
    let Some(identity) = identity else {
        return Ok(None);
    };
    let coordinator = Arc::new(
        WeixinPairingHost::official(
            LocalRunLedger::open_default().map_err(|_| "PERSONAL_IM_STORE_UNAVAILABLE")?,
            ChannelSecretStore::default(),
            identity.installation_id,
            identity.local_principal_id,
        )
        .map_err(|error| error.to_string())?,
    );
    *host = Some(coordinator.clone());
    Ok(Some(coordinator))
}

fn instance_view(value: WeixinHostProvisioning) -> Value {
    json!({
        "instance_id":value.instance_id,
        "generation":value.generation,
        "sender_verified":value.sender_verified,
        "reconnect_required":value.reconnect_required,
    })
}

fn status_view(status: WeixinPairingHostStatus) -> Value {
    use WeixinPairingHostStatus::*;
    let state = match status {
        WaitingForScan => "waiting_for_scan",
        Scanned => "scanned",
        Staged(instance) => return json!({"state":"staged","instance":instance_view(instance)}),
        WaitingForSender => "waiting_for_sender",
        SenderVerified(instance) => {
            return json!({"state":"sender_verified","instance":instance_view(instance)})
        }
        ReconnectRequired(instance) => {
            return json!({"state":"reconnect_required","instance":instance_view(instance)})
        }
        Expired => "expired",
        Cancelled => "cancelled",
        Failed => "failed",
    };
    json!({"state":state})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_embedded_settings_document_matches_and_plugin_or_loopback_do_not() {
        let embedded = if cfg!(windows) {
            "http://tauri.localhost/index.html"
        } else {
            "tauri://localhost/index.html"
        };
        assert!(is_settings_document(&embedded.parse().unwrap()));
        for invalid in [
            "http://plugin-ui.localhost/index.html",
            "plugin-ui://plugin/index.html",
            "http://127.0.0.1:18181/index.html",
            "http://tauri.localhost:18181/index.html",
            "http://tauri.localhost.example/index.html",
            "http://tauri.localhost/other.html",
            "data:text/html,hello",
        ] {
            assert!(
                !is_settings_document(&invalid.parse().unwrap()),
                "{invalid}"
            );
        }
    }

    #[test]
    fn activation_requires_an_explicit_execution_provider() {
        let accepted = serde_json::from_value::<PairingAction>(json!({
            "operation": "activate",
            "instance_id": "wx-instance",
            "generation": 3,
            "execution_provider_id": "personal.claude"
        }));
        assert!(accepted.is_ok());

        let missing = serde_json::from_value::<PairingAction>(json!({
            "operation": "activate",
            "instance_id": "wx-instance",
            "generation": 3
        }));
        assert!(
            missing.is_err(),
            "missing provider must not fall back silently"
        );
    }

    #[test]
    fn active_provider_mismatch_rejects_before_any_activation_action() {
        let mut called = false;
        let result =
            run_if_selected_provider_matches_pin("personal.claude", Some("personal.codex"), || {
                called = true;
                Ok(())
            });
        assert_eq!(result, Err("PERSONAL_IM_EXECUTION_PROVIDER_PINNED".into()));
        assert!(
            !called,
            "provider mismatch must have zero activation side effects"
        );
    }

    #[test]
    fn active_provider_match_revalidates_before_returning_existing_route() {
        let result = run_if_selected_provider_matches_pin(
            "personal.claude",
            Some("personal.claude"),
            || Ok("revalidated"),
        );
        assert_eq!(result.unwrap(), "revalidated");
    }

    #[test]
    fn create_receipt_must_echo_the_selected_execution_provider() {
        let mut captured = String::new();
        let receipt = create_personal_chat_with_selected_provider("personal.claude", |provider| {
            captured = provider.to_owned();
            Ok(json!({"session":{"runtime_provider":provider}}))
        })
        .unwrap();
        assert_eq!(captured, "personal.claude");
        assert_eq!(receipt["session"]["runtime_provider"], "personal.claude");

        let mismatched = create_personal_chat_with_selected_provider("personal.claude", |_| {
            Ok(json!({"session":{"runtime_provider":"personal.codex"}}))
        });
        assert_eq!(
            mismatched.unwrap_err(),
            "PERSONAL_IM_EXECUTION_PROVIDER_PINNED"
        );
    }

    #[test]
    fn provider_pin_health_distinguishes_ready_missing_unavailable_and_drift() {
        use crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin;

        let pin = PersonalChatExecutionProviderPin {
            provider_id: "personal.claude".into(),
            installation_fingerprint: "a".repeat(64),
            version: "version:1".into(),
        };
        assert_eq!(personal_chat_provider_pin_health(None), "pin_missing");
        assert_eq!(
            personal_chat_provider_pin_health_with_current(None, Ok(pin.clone())),
            "pin_missing"
        );
        assert_eq!(
            personal_chat_provider_pin_health_with_current(Some(&pin), Ok(pin.clone())),
            "ready"
        );
        let mut drifted = pin.clone();
        drifted.version = "version:2".into();
        assert_eq!(
            personal_chat_provider_pin_health_with_current(Some(&pin), Ok(drifted)),
            "version_drift"
        );
        for error in [
            "PERSONAL_CHAT_EXECUTION_PROVIDER_UNAVAILABLE",
            "CLAUDE_RUNTIME_UNAVAILABLE",
            "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE",
        ] {
            assert_eq!(
                personal_chat_provider_pin_health_with_current(Some(&pin), Err(error.into())),
                "unavailable",
                "{error} must report an unavailable provider"
            );
        }
        assert_eq!(
            personal_chat_provider_pin_health_with_current(
                Some(&pin),
                Err("PERSONAL_CHAT_PROFILE_INVALID".into())
            ),
            "unverifiable"
        );
    }
}
