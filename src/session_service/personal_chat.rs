//! Host-only orchestration for durable personal ChatOnly creation receipts.

use crate::channels::contracts::require_identifier;
use crate::store::local_runs::channel_session_profiles::{
    PersonalChatChannelRoutePin, PersonalChatCreateBinding, PersonalChatCreateIntent,
    PersonalChatExecutionProfile, PersonalChatExecutionProviderPin, PersonalChatExecutionScope,
    PERSONAL_CHAT_CREATE_OPERATION,
};
use crate::store::local_runs::{LocalRunLedger, SessionRequestRecord};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const INDETERMINATE: &str = "PERSONAL_CHAT_CREATE_INDETERMINATE";
const OWNER_DENIED: &str = "PERSONAL_CHAT_OWNER_DENIED";
const REQUEST_CONFLICT: &str = "SESSION_REQUEST_ID_CONFLICT";
const PROVIDER_UNAVAILABLE: &str = "PERSONAL_CHAT_EXECUTION_PROVIDER_UNAVAILABLE";

/// Resolve an installed execution provider to a host-owned immutable pin.
/// The provider ID is the only selection input; executable paths and versions
/// are always discovered by the Agent host.
pub(crate) fn current_provider_pin(
    provider_id: &str,
) -> Result<PersonalChatExecutionProviderPin, String> {
    if provider_id == super::runtime::deepseek_harness::PROVIDER {
        return crate::runtime::acp::deepseek_harness::personal_chat_provider_pin();
    }
    let (executable, reported_version) = match provider_id {
        crate::runtime::PROVIDER_CODEX => {
            let (executable, version) = crate::runtime::codex::resolve_codex_executable()
                .map_err(|_| PROVIDER_UNAVAILABLE)?;
            (Path::new(&executable).to_path_buf(), version)
        }
        super::runtime::claude::PROVIDER => {
            return current_claude_provider_identity().map(|(_, pin)| pin);
        }
        _ => return Err(PROVIDER_UNAVAILABLE.into()),
    };
    pin_executable(provider_id, &executable, &reported_version)
}

pub(crate) fn supported_execution_providers() -> [(&'static str, &'static str); 3] {
    [
        (
            super::runtime::deepseek_harness::PROVIDER,
            "DeepSeek Harness ACP",
        ),
        (super::runtime::claude::PROVIDER, "Claude Code"),
        (crate::runtime::PROVIDER_CODEX, "Codex"),
    ]
}

/// Personal ChatOnly can select only providers with a complete workspace-free
/// owner. Provider health is resolved independently for each installed client;
/// an unavailable provider remains visible but cannot be selected.
pub(crate) fn execution_provider_choices() -> Vec<Value> {
    supported_execution_providers()
        .into_iter()
        .map(|(provider_id, label)| {
            json!({
                "provider_id": provider_id,
                "label": label,
                "available": current_provider_pin(provider_id).is_ok()
                    && require_create_prerequisites(provider_id).is_ok(),
            })
        })
        .collect()
}

fn require_create_prerequisites(provider_id: &str) -> Result<(), String> {
    if provider_id == super::runtime::deepseek_harness::PROVIDER {
        let installation = crate::runtime::acp::deepseek_harness::Installation::discover()?;
        crate::runtime::acp::deepseek_chat_only::require_verified_harness(&installation)?;
        crate::app::ai_provider_import::deepseek_harness::require_registered_source()?;
    }
    Ok(())
}

pub(crate) fn current_claude_provider_identity(
) -> Result<(PathBuf, PersonalChatExecutionProviderPin), String> {
    let (executable, reported_version) =
        super::runtime::claude::personal_chat_executable_identity()?;
    let pin = pin_executable(
        super::runtime::claude::PROVIDER,
        &executable,
        &reported_version,
    )?;
    Ok((executable, pin))
}

/// Re-resolve and compare the immutable pin before a PersonalChat operation.
/// Legacy profiles without a historical pin remain explicitly unbound and may
/// not silently adopt whichever executable happens to be installed now.
pub(crate) fn require_current_provider_pin(
    pinned: Option<&PersonalChatExecutionProviderPin>,
) -> Result<PersonalChatExecutionProviderPin, String> {
    require_current_provider_pin_with(pinned, current_provider_pin)
}

fn require_current_provider_pin_with(
    pinned: Option<&PersonalChatExecutionProviderPin>,
    resolve: impl FnOnce(&str) -> Result<PersonalChatExecutionProviderPin, String>,
) -> Result<PersonalChatExecutionProviderPin, String> {
    let pinned = pinned.ok_or("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED")?;
    let current = resolve(&pinned.provider_id)?;
    if current != *pinned {
        return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
    }
    Ok(current)
}

fn pin_executable(
    provider_id: &str,
    executable: &Path,
    reported_version: &str,
) -> Result<PersonalChatExecutionProviderPin, String> {
    if !executable.is_absolute() || reported_version.trim().is_empty() {
        return Err(PROVIDER_UNAVAILABLE.into());
    }
    let canonical = executable
        .canonicalize()
        .map_err(|_| PROVIDER_UNAVAILABLE)?;
    let metadata = fs::symlink_metadata(&canonical).map_err(|_| PROVIDER_UNAVAILABLE)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(PROVIDER_UNAVAILABLE.into());
    }
    let canonical_text = canonical.to_str().ok_or(PROVIDER_UNAVAILABLE)?;
    let installation_fingerprint = format!("{:x}", Sha256::digest(canonical_text.as_bytes()));
    let mut executable_file = fs::File::open(&canonical).map_err(|_| PROVIDER_UNAVAILABLE)?;
    let mut executable_hash = Sha256::new();
    io::copy(&mut executable_file, &mut executable_hash).map_err(|_| PROVIDER_UNAVAILABLE)?;
    let executable_hash = executable_hash.finalize();
    let mut version_hash = Sha256::new();
    version_hash.update(reported_version.trim().as_bytes());
    version_hash.update([0]);
    version_hash.update(executable_hash);
    Ok(PersonalChatExecutionProviderPin {
        provider_id: provider_id.into(),
        installation_fingerprint,
        version: format!("sha256:{:x}", version_hash.finalize()),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedNativeCreated {
    intent: PersonalChatCreateIntent,
    #[allow(dead_code)]
    provider_session_id: String,
}

pub(crate) fn send(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    request_id: &str,
    content: &str,
) -> Result<Value, String> {
    send_with_skills(ledger, profile, request_id, content, &[])
}

pub(crate) fn send_with_skills(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    request_id: &str,
    content: &str,
    skills: &[super::conversation_skills::SkillReference],
) -> Result<Value, String> {
    if !skills.is_empty()
        && (!text_skills_allowed(profile) || skills.iter().any(|skill| skill.is_native()))
    {
        return Err(super::conversation_skills::UNSUPPORTED.into());
    }
    let session_id = &profile.binding.session_id;
    let runtime = runtime_for_profile(ledger, profile)?;
    if ledger
        .session_request(request_id)
        .map_err(safe_store_error)?
        .is_none()
    {
        let status = runtime.reconcile(session_id)?;
        if status["live"].as_bool() != Some(false) {
            return Err("PERSONAL_CHAT_RETRY_BUSY".into());
        }
    }
    super::requests::send_without_workspace(
        ledger,
        &profile.binding,
        content,
        request_id,
        skills,
        |provider_request_id| match &runtime {
            PersonalChatRuntime::Claude(runtime) if !skills.is_empty() => {
                runtime.send_with_skills(session_id, content, provider_request_id, skills)
            }
            _ => runtime.send(session_id, content, provider_request_id),
        },
    )
}

pub(crate) fn text_skills_allowed(profile: &PersonalChatExecutionProfile) -> bool {
    profile.binding.runtime_provider == super::runtime::claude::PROVIDER
        && matches!(
            profile.create_binding.scope,
            PersonalChatExecutionScope::ChatOnlyNoWorkspace
        )
}

pub(crate) fn reconcile(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
) -> Result<Value, String> {
    runtime_for_profile(ledger, profile)?.reconcile(&profile.binding.session_id)
}

pub(crate) fn reconcile_request(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    request_id: &str,
) -> Result<Value, String> {
    let record = ledger
        .session_request(request_id)
        .map_err(safe_store_error)?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    if record.operation != "send"
        || record.payload["session_id"].as_str() != Some(&profile.binding.session_id)
        || !matches!(record.state.as_str(), "prepared" | "indeterminate")
    {
        return Err("SESSION_REQUEST_ID_CONFLICT".into());
    }
    reconcile(ledger, profile)?;
    super::requests::reconcile_workspace_free_send(ledger, &profile.binding, &record)
}

pub(crate) fn interrupt(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    expected_turn_id: &str,
) -> Result<Value, String> {
    runtime_for_profile(ledger, profile)?.interrupt(&profile.binding.session_id, expected_turn_id)
}

/// A remote stop is bound to the original channel event and its receive lease.
/// The provider owner obtains the durable fence only around its enqueue.
pub(crate) fn interrupt_from_channel(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    expected_turn_id: &str,
    lease: &crate::store::local_runs::channel_records::ChannelReceiverLease,
    event_id: &str,
    clock: impl FnOnce() -> i64,
) -> Result<Value, String> {
    let session_id = &profile.binding.session_id;
    let authorize_enqueue = || {
        ledger
            .guard_personal_turn_stop_dispatch(lease, event_id, profile, expected_turn_id, clock)
            .map_err(|_| {
                crate::store::local_runs::personal_turn_control::CONTROL_UNAVAILABLE.into()
            })
    };
    match runtime_for_profile(ledger, profile)? {
        PersonalChatRuntime::DeepSeek(runtime) => {
            runtime.interrupt_guarded(session_id, expected_turn_id, authorize_enqueue)
        }
        PersonalChatRuntime::Claude(runtime) => {
            runtime.interrupt_guarded(session_id, expected_turn_id, authorize_enqueue)
        }
        PersonalChatRuntime::Codex(runtime) => {
            runtime.interrupt_from_channel(session_id, expected_turn_id, lease, event_id)
        }
    }
}

enum PersonalChatRuntime {
    DeepSeek(super::runtime::deepseek_harness::PersonalChatRuntime),
    Claude(super::runtime::claude::PersonalChatRuntime),
    Codex(super::runtime::codex::PersonalChatRuntime),
}

impl PersonalChatRuntime {
    fn send(
        &self,
        session_id: &str,
        content: &str,
        provider_request_id: &str,
    ) -> Result<Value, String> {
        match self {
            Self::DeepSeek(runtime) => runtime.send(session_id, content, provider_request_id),
            Self::Claude(runtime) => runtime.send(session_id, content, provider_request_id),
            Self::Codex(runtime) => runtime.send(session_id, content, provider_request_id),
        }
    }

    fn reconcile(&self, session_id: &str) -> Result<Value, String> {
        match self {
            Self::DeepSeek(runtime) => runtime.reconcile(session_id),
            Self::Claude(runtime) => runtime.reconcile(session_id),
            Self::Codex(runtime) => runtime.reconcile(session_id),
        }
    }

    fn interrupt(&self, session_id: &str, expected_turn_id: &str) -> Result<Value, String> {
        match self {
            Self::DeepSeek(runtime) => runtime.interrupt(session_id, expected_turn_id),
            Self::Claude(runtime) => runtime.interrupt(session_id, expected_turn_id),
            Self::Codex(runtime) => runtime.interrupt(session_id, expected_turn_id),
        }
    }
}

fn runtime_for_profile(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
) -> Result<PersonalChatRuntime, String> {
    let pin = profile
        .create_binding
        .execution_provider
        .as_ref()
        .ok_or("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED")?;
    if pin.provider_id != profile.binding.runtime_provider {
        return Err("PERSONAL_CHAT_PROFILE_INVALID".into());
    }
    require_current_provider_pin(Some(pin))?;
    match pin.provider_id.as_str() {
        super::runtime::deepseek_harness::PROVIDER => Ok(PersonalChatRuntime::DeepSeek(
            super::runtime::deepseek_harness::PersonalChatRuntime::new(
                ledger.clone(),
                &profile.installation_id,
                &profile.local_principal_id,
            )?,
        )),
        super::runtime::claude::PROVIDER => Ok(PersonalChatRuntime::Claude(
            super::runtime::claude::PersonalChatRuntime::new(
                ledger.clone(),
                &profile.installation_id,
                &profile.local_principal_id,
            )?,
        )),
        crate::runtime::PROVIDER_CODEX => Ok(PersonalChatRuntime::Codex(
            super::runtime::codex::PersonalChatRuntime::new(
                ledger.clone(),
                &profile.installation_id,
                &profile.local_principal_id,
                pin.clone(),
                profile.runtime_cwd.clone(),
            )?,
        )),
        _ => Err("PERSONAL_CHAT_EXECUTION_PROVIDER_UNAVAILABLE".into()),
    }
}

/// The caller supplies the authenticated local identity and host-owned policy.
/// This entry point is for trusted host code, without a capability input schema.
pub(crate) fn create(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    request_id: &str,
    channel_route: PersonalChatChannelRoutePin,
    policy_version: u16,
    policy_sha256: &str,
) -> Result<Value, String> {
    create_for_provider(
        ledger,
        installation_id,
        local_principal_id,
        request_id,
        channel_route,
        policy_version,
        policy_sha256,
        super::runtime::deepseek_harness::PROVIDER,
        PersonalChatExecutionScope::ChatOnlyNoWorkspace,
    )
}

/// Trusted host entry point for selecting the immutable execution provider at
/// ChatOnly creation time. Channel routing remains an independent binding.
pub(crate) fn create_for_provider(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    request_id: &str,
    channel_route: PersonalChatChannelRoutePin,
    policy_version: u16,
    policy_sha256: &str,
    provider_id: &str,
    scope: PersonalChatExecutionScope,
) -> Result<Value, String> {
    let provider = current_provider_pin(provider_id)?;
    if provider_id == super::runtime::deepseek_harness::PROVIDER
        && ledger
            .session_request(request_id)
            .map_err(safe_store_error)?
            .is_none()
    {
        require_create_prerequisites(provider_id)?;
    }
    let provider_id = provider_id.to_owned();
    let create_binding = PersonalChatCreateBinding {
        execution_provider: Some(provider),
        channel_route: Some(channel_route),
        scope,
    };
    let ledger_for_create = ledger.clone();
    let installation_for_create = installation_id.to_owned();
    let principal_for_create = local_principal_id.to_owned();
    create_with(
        ledger,
        installation_id,
        local_principal_id,
        request_id,
        policy_version,
        policy_sha256,
        create_binding.clone(),
        move |cwd, version, sha256, pin| match provider_id.as_str() {
            super::runtime::deepseek_harness::PROVIDER => {
                super::runtime::deepseek_harness::create_personal_chat_native(
                    cwd, version, sha256, pin,
                )
            }
            super::runtime::claude::PROVIDER => {
                super::runtime::claude::create_personal_chat_native(cwd, pin)
            }
            crate::runtime::PROVIDER_CODEX => super::runtime::codex::create_personal_chat_native(
                ledger_for_create.clone(),
                &installation_for_create,
                &principal_for_create,
                cwd,
                pin,
            ),
            _ => Err("PERSONAL_CHAT_PROVIDER_UNAVAILABLE".into()),
        },
    )
}

fn create_with(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    request_id: &str,
    policy_version: u16,
    policy_sha256: &str,
    create_binding: PersonalChatCreateBinding,
    native_create: impl FnOnce(
        &Path,
        u16,
        &str,
        &PersonalChatExecutionProviderPin,
    ) -> Result<String, String>,
) -> Result<Value, String> {
    create_with_id(
        ledger,
        installation_id,
        local_principal_id,
        request_id,
        policy_version,
        policy_sha256,
        create_binding,
        || super::runtime::control::new_managed_session_id().map(|id| format!("managed:{id}")),
        native_create,
    )
}

fn create_with_id(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    request_id: &str,
    policy_version: u16,
    policy_sha256: &str,
    create_binding: PersonalChatCreateBinding,
    managed_session_id: impl FnOnce() -> Result<String, String>,
    native_create: impl FnOnce(
        &Path,
        u16,
        &str,
        &PersonalChatExecutionProviderPin,
    ) -> Result<String, String>,
) -> Result<Value, String> {
    require_identifier("INSTALLATION_ID", installation_id)?;
    require_identifier("LOCAL_PRINCIPAL_ID", local_principal_id)?;
    super::requests::request_id(Some(request_id))?;
    let selected_provider = create_binding
        .execution_provider
        .as_ref()
        .ok_or("PERSONAL_CHAT_PROVIDER_PIN_REQUIRED")?;
    if !matches!(
        selected_provider.provider_id.as_str(),
        super::runtime::deepseek_harness::PROVIDER
            | super::runtime::claude::PROVIDER
            | crate::runtime::PROVIDER_CODEX
    ) {
        return Err("PERSONAL_CHAT_PROVIDER_UNAVAILABLE".into());
    }

    let recover = |record| {
        recover_receipt(
            ledger,
            installation_id,
            local_principal_id,
            policy_version,
            policy_sha256,
            &create_binding,
            record,
        )
    };
    if let Some(previous) = ledger
        .session_request(request_id)
        .map_err(safe_store_error)?
    {
        return recover(previous);
    }

    super::runtime::personal_chat_scope::validate_scratch_root(ledger)?;

    let intent = PersonalChatCreateIntent {
        managed_session_id: managed_session_id()?,
        installation_id: installation_id.into(),
        local_principal_id: local_principal_id.into(),
        policy_version,
        policy_sha256: policy_sha256.into(),
        create_binding: create_binding.clone(),
    };
    let expected_cwd = ledger
        .personal_chat_runtime_cwd(&intent.managed_session_id)
        .map_err(safe_store_error)?;
    let prepared = match ledger
        .reserve_personal_chat_session_create(request_id, &intent)
        .map_err(safe_store_error)
    {
        Ok((true, prepared)) => prepared,
        Ok((false, previous)) => return recover(previous),
        // Another creator can reserve its own managed ID after our initial read.
        Err(error) if error == REQUEST_CONFLICT => {
            let previous = ledger
                .session_request(request_id)
                .map_err(safe_store_error)?
                .ok_or(error)?;
            return recover(previous);
        }
        Err(error) => return Err(error),
    };

    let cwd = match super::runtime::personal_chat_scope::prepare_scratch(
        ledger,
        &intent.managed_session_id,
    ) {
        Ok(cwd) if std::fs::canonicalize(&expected_cwd).is_ok_and(|expected| cwd == expected) => {
            cwd
        }
        Ok(_) => {
            ledger
                .update_session_request(request_id, "prepared", "rejected", &prepared.payload)
                .map_err(safe_store_error)?;
            return Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into());
        }
        Err(error) => {
            ledger
                .update_session_request(request_id, "prepared", "rejected", &prepared.payload)
                .map_err(safe_store_error)?;
            return Err(error);
        }
    };

    let provider_pin = intent
        .create_binding
        .execution_provider
        .as_ref()
        .ok_or("PERSONAL_CHAT_PROVIDER_PIN_REQUIRED")?;
    let observed = native_create(
        &cwd,
        intent.policy_version,
        &intent.policy_sha256,
        provider_pin,
    )
    .and_then(|id| {
        ledger
            .mark_personal_chat_native_created(request_id, installation_id, local_principal_id, &id)
            .map_err(safe_store_error)
    });
    if observed.is_err() {
        // Native failure and receipt persistence failure can both leave an
        // unobserved native create. Either prepared or indeterminate blocks replay.
        let _ = ledger.update_session_request(
            request_id,
            "prepared",
            "indeterminate",
            &prepared.payload,
        );
        return Err(INDETERMINATE.into());
    }
    ledger
        .finish_personal_chat_session_create(request_id, installation_id, local_principal_id)
        .map_err(safe_store_error)
}

fn recover_receipt(
    ledger: &LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    policy_version: u16,
    policy_sha256: &str,
    create_binding: &PersonalChatCreateBinding,
    record: SessionRequestRecord,
) -> Result<Value, String> {
    if record.operation != PERSONAL_CHAT_CREATE_OPERATION {
        return Err(REQUEST_CONFLICT.into());
    }
    let saved = match record.state.as_str() {
        "accepted" => {
            let session_id = record
                .payload
                .pointer("/session/session_id")
                .and_then(Value::as_str)
                .ok_or("PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?;
            let profile = ledger
                .personal_chat_session_profile(session_id, installation_id, local_principal_id)
                .map_err(safe_store_error)?
                .ok_or("PERSONAL_CHAT_PROFILE_NOT_FOUND")?;
            PersonalChatCreateIntent {
                managed_session_id: session_id.into(),
                installation_id: profile.installation_id,
                local_principal_id: profile.local_principal_id,
                policy_version: profile.policy_version,
                policy_sha256: profile.policy_sha256,
                create_binding: profile.create_binding,
            }
        }
        "external_created" => {
            serde_json::from_value::<PersistedNativeCreated>(record.payload.clone())
                .map_err(|_| "PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?
                .intent
        }
        "prepared" | "indeterminate" | "rejected" => serde_json::from_value(record.payload.clone())
            .map_err(|_| "PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?,
        _ => return Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into()),
    };
    if saved.installation_id != installation_id || saved.local_principal_id != local_principal_id {
        return Err(OWNER_DENIED.into());
    }
    if saved.policy_version != policy_version
        || saved.policy_sha256 != policy_sha256
        || &saved.create_binding != create_binding
    {
        return Err(REQUEST_CONFLICT.into());
    }
    match record.state.as_str() {
        "accepted" | "external_created" => ledger
            .finish_personal_chat_session_create(
                &record.request_id,
                installation_id,
                local_principal_id,
            )
            .map_err(safe_store_error),
        "prepared" | "indeterminate" | "rejected" => {
            let intent: PersonalChatCreateIntent = serde_json::from_value(record.payload)
                .map_err(|_| "PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?;
            if intent.installation_id != installation_id
                || intent.local_principal_id != local_principal_id
            {
                return Err(OWNER_DENIED.into());
            }
            if record.state == "rejected" {
                return Err("PERSONAL_CHAT_CREATE_REJECTED".into());
            }
            Err(INDETERMINATE.into())
        }
        _ => Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into()),
    }
}

fn safe_store_error(error: Box<dyn std::error::Error>) -> String {
    let code = error.to_string();
    match code.as_str() {
        OWNER_DENIED
        | REQUEST_CONFLICT
        | "SESSION_REQUEST_INVALID"
        | "PERSONAL_CHAT_POLICY_INVALID"
        | "PERSONAL_CHAT_PROVIDER_PIN_INVALID"
        | "PERSONAL_CHAT_PROVIDER_UNAVAILABLE"
        | "PERSONAL_CHAT_PROVIDER_PIN_REQUIRED"
        | "PERSONAL_CHAT_CHANNEL_ROUTE_INVALID"
        | "PERSONAL_CHAT_CREATE_BINDING_CONFLICT"
        | "PERSONAL_CHAT_CREATE_RECEIPT_INVALID"
        | "PERSONAL_CHAT_CREATE_STATE_INVALID"
        | "PERSONAL_CHAT_BINDING_ID_CONFLICT"
        | "PERSONAL_CHAT_SCRATCH_ROOT_INVALID"
        | "PERSONAL_CHAT_SCRATCH_NOT_EMPTY" => code,
        _ => "PERSONAL_CHAT_CREATE_STORE_UNAVAILABLE".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const INSTALLATION: &str = "test-installation";
    const OWNER: &str = "test-owner";
    const REQUEST: &str = "test-personal-create-request";
    const MANAGED: &str = "managed:30000000-0000-4000-8000-000000000003";
    const NATIVE: &str = "test-native-session";
    const POLICY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const EARLIER_POLICY: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn test_binding() -> PersonalChatCreateBinding {
        crate::store::local_runs::channel_session_profiles::test_personal_chat_binding()
    }

    fn claude_binding() -> PersonalChatCreateBinding {
        let mut binding = test_binding();
        binding.execution_provider = Some(PersonalChatExecutionProviderPin {
            provider_id: crate::session_service::runtime::claude::PROVIDER.into(),
            installation_fingerprint: "a".repeat(64),
            version: format!("sha256:{}", "b".repeat(64)),
        });
        binding
    }

    fn codex_binding() -> PersonalChatCreateBinding {
        let mut binding = test_binding();
        binding.execution_provider = Some(PersonalChatExecutionProviderPin {
            provider_id: crate::runtime::PROVIDER_CODEX.into(),
            installation_fingerprint: "a".repeat(64),
            version: format!("sha256:{}", "b".repeat(64)),
        });
        binding
    }

    #[test]
    fn execution_provider_pin_tracks_host_identity_and_binary_version() {
        let root = std::env::temp_dir().join(format!(
            "himind-personal-provider-pin-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&root).unwrap();
        let executable = root.join("provider.exe");
        fs::write(&executable, b"provider build one").unwrap();
        let first = pin_executable("personal.claude", &executable, "Claude Code 1.0").unwrap();
        let same = pin_executable("personal.claude", &executable, "Claude Code 1.0").unwrap();
        assert_eq!(first, same);

        fs::write(&executable, b"provider build two").unwrap();
        let changed = pin_executable("personal.claude", &executable, "Claude Code 1.0").unwrap();
        assert_eq!(
            first.installation_fingerprint,
            changed.installation_fingerprint
        );
        assert_ne!(first.version, changed.version);
        let reported_version_changed =
            pin_executable("personal.claude", &executable, "Claude Code 1.1").unwrap();
        assert_ne!(changed.version, reported_version_changed.version);

        let relocated = root.join("relocated.exe");
        fs::copy(&executable, &relocated).unwrap();
        let other_install =
            pin_executable("personal.claude", &relocated, "Claude Code 1.0").unwrap();
        assert_ne!(
            changed.installation_fingerprint,
            other_install.installation_fingerprint
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unknown_execution_provider_is_rejected_without_discovery_or_fallback() {
        assert_eq!(
            current_provider_pin("personal.unknown"),
            Err(PROVIDER_UNAVAILABLE.into())
        );
    }

    #[test]
    fn personal_provider_catalog_advertises_only_supported_personal_owners() {
        let providers = supported_execution_providers();
        assert_eq!(
            providers.map(|(provider_id, _)| provider_id),
            [
                crate::session_service::runtime::deepseek_harness::PROVIDER,
                crate::session_service::runtime::claude::PROVIDER,
                crate::runtime::PROVIDER_CODEX,
            ]
        );
    }

    #[test]
    fn codex_create_receipt_binds_selected_provider_native_thread_and_no_workspace() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let route = PersonalChatChannelRoutePin {
            instance_id: "weixin-fixture".into(),
            generation: 4,
        };
        let mut binding = codex_binding();
        binding.channel_route = Some(route.clone());
        let receipt = create_with(
            &ledger,
            INSTALLATION,
            OWNER,
            REQUEST,
            2,
            POLICY,
            binding.clone(),
            |cwd, version, policy, pin| {
                assert!(cwd.is_dir());
                assert!(std::fs::read_dir(cwd).unwrap().next().is_none());
                assert_eq!((version, policy), (2, POLICY));
                assert_eq!(pin, binding.execution_provider.as_ref().unwrap());
                assert_eq!(pin.provider_id, crate::runtime::PROVIDER_CODEX);
                Ok("codex-native-thread".into())
            },
        )
        .unwrap();

        assert_eq!(receipt["execution_mode"], "chat_only");
        assert_eq!(
            receipt["session"]["runtime_provider"],
            crate::runtime::PROVIDER_CODEX
        );
        assert_eq!(
            receipt["session"]["provider_session_id"],
            "codex-native-thread"
        );
        assert!(receipt["session"]["workspace_ref"].is_null());
        assert!(receipt["session"]["project_id"].is_null());
        let profile = ledger
            .personal_chat_session_profile(
                receipt["session"]["session_id"].as_str().unwrap(),
                INSTALLATION,
                OWNER,
            )
            .unwrap()
            .unwrap();
        assert_eq!(profile.create_binding, binding);
        assert_eq!(profile.create_binding.channel_route.as_ref(), Some(&route));
    }

    #[test]
    fn claude_create_receipt_binds_the_selected_provider_native_uuid_and_no_workspace() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let route = PersonalChatChannelRoutePin {
            instance_id: "weixin-fixture".into(),
            generation: 4,
        };
        let mut binding = claude_binding();
        binding.channel_route = Some(route.clone());
        let receipt = create_with(
            &ledger,
            INSTALLATION,
            OWNER,
            REQUEST,
            2,
            POLICY,
            binding.clone(),
            |cwd, version, policy, pin| {
                assert!(cwd.is_dir());
                assert!(std::fs::read_dir(cwd).unwrap().next().is_none());
                assert_eq!((version, policy), (2, POLICY));
                assert_eq!(pin, binding.execution_provider.as_ref().unwrap());
                assert_eq!(
                    pin.provider_id,
                    crate::session_service::runtime::claude::PROVIDER
                );
                crate::session_service::runtime::claude::new_native_id()
            },
        )
        .unwrap();

        assert_eq!(receipt["execution_mode"], "chat_only");
        assert_eq!(
            receipt["session"]["runtime_provider"],
            crate::session_service::runtime::claude::PROVIDER
        );
        assert_eq!(
            receipt["session"]["provider_session_id"]
                .as_str()
                .unwrap()
                .len(),
            36
        );
        assert!(receipt["session"]["workspace_ref"].is_null());
        assert!(receipt["session"]["project_id"].is_null());
        let profile = ledger
            .personal_chat_session_profile(
                receipt["session"]["session_id"].as_str().unwrap(),
                INSTALLATION,
                OWNER,
            )
            .unwrap()
            .unwrap();
        assert_eq!(profile.create_binding, binding);
        assert_eq!(profile.create_binding.channel_route.as_ref(), Some(&route));
    }

    #[test]
    fn execution_provider_pin_must_be_present_and_match_before_dispatch() {
        let selected = test_binding().execution_provider.unwrap();
        let resolves = std::cell::Cell::new(0);
        assert_eq!(
            require_current_provider_pin_with(None, |_| {
                resolves.set(resolves.get() + 1);
                Ok(selected.clone())
            }),
            Err("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED".into())
        );
        assert_eq!(resolves.get(), 0);

        assert_eq!(
            require_current_provider_pin_with(Some(&selected), |id| {
                assert_eq!(id, selected.provider_id);
                Ok(selected.clone())
            }),
            Ok(selected.clone())
        );

        let mut drifted = selected.clone();
        drifted.version = format!("sha256:{}", "f".repeat(64));
        assert_eq!(
            require_current_provider_pin_with(Some(&selected), |_| Ok(drifted)),
            Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into())
        );
        assert_eq!(
            require_current_provider_pin_with(Some(&selected), |_| {
                Err(PROVIDER_UNAVAILABLE.into())
            }),
            Err(PROVIDER_UNAVAILABLE.into())
        );
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "himind-personal-chat-create-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn ledger(&self) -> LocalRunLedger {
            LocalRunLedger::new(self.0.join("receipt.sqlite3"))
        }

        fn prepare(&self) {
            let intent = PersonalChatCreateIntent {
                managed_session_id: MANAGED.into(),
                installation_id: INSTALLATION.into(),
                local_principal_id: OWNER.into(),
                policy_version: 2,
                policy_sha256: POLICY.into(),
                create_binding: test_binding(),
            };
            assert!(
                self.ledger()
                    .reserve_personal_chat_session_create(REQUEST, &intent)
                    .unwrap()
                    .0
            );
        }

        fn observe_native(&self) {
            self.ledger()
                .mark_personal_chat_native_created(REQUEST, INSTALLATION, OWNER, NATIVE)
                .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn replay(ledger: &LocalRunLedger, installation: &str, owner: &str) -> Result<Value, String> {
        create_with(
            ledger,
            installation,
            owner,
            REQUEST,
            2,
            POLICY,
            test_binding(),
            |_, _, _, _| panic!("receipt replay attempted native creation"),
        )
    }

    #[test]
    fn fresh_create_reserves_before_native_and_replays_the_accepted_binding() {
        let fixture = Fixture::new();
        let receipt = create_with(
            &fixture.ledger(),
            INSTALLATION,
            OWNER,
            REQUEST,
            2,
            POLICY,
            test_binding(),
            |cwd, version, sha256, pin| {
                let reopened = fixture.ledger();
                assert_eq!(
                    replay(&reopened, INSTALLATION, OWNER),
                    Err(INDETERMINATE.into())
                );
                let prepared = reopened.session_request(REQUEST).unwrap().unwrap();
                assert_eq!(prepared.state, "prepared");
                let managed_id = prepared.payload["managed_session_id"].as_str().unwrap();
                assert_eq!(
                    cwd,
                    std::fs::canonicalize(reopened.personal_chat_runtime_cwd(managed_id).unwrap())
                        .unwrap()
                );
                assert_eq!((version, sha256), (2, POLICY));
                assert_eq!(pin, &test_binding().execution_provider.unwrap());
                Ok(NATIVE.into())
            },
        )
        .unwrap();
        assert_eq!(receipt["request_id"], REQUEST);
        assert_eq!(receipt["execution_mode"], "chat_only");
        assert_eq!(receipt["session"]["provider_session_id"], NATIVE);
        assert!(receipt["session"]["workspace_ref"].is_null());
        assert!(receipt["session"]["project_id"].is_null());
        let wire = receipt.to_string();
        for private in [INSTALLATION, OWNER, POLICY, "conversation-scratch"] {
            assert!(!wire.contains(private));
        }
        assert_eq!(
            replay(&fixture.ledger(), INSTALLATION, OWNER).unwrap(),
            receipt
        );
    }

    #[test]
    fn invalid_scratch_root_is_rejected_without_reserving_or_calling_native_create() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        std::fs::write(fixture.0.join("conversation-scratch"), b"occupied").unwrap();
        let calls = std::cell::Cell::new(0);

        assert_eq!(
            create_with(
                &ledger,
                INSTALLATION,
                OWNER,
                REQUEST,
                2,
                POLICY,
                test_binding(),
                |_, _, _, _| {
                    calls.set(calls.get() + 1);
                    Ok(NATIVE.into())
                },
            ),
            Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into())
        );
        assert_eq!(calls.get(), 0);
        assert!(ledger.session_request(REQUEST).unwrap().is_none());
    }

    #[test]
    fn invalid_session_scratch_is_rejected_after_reservation_without_native_create() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let expected = ledger.personal_chat_runtime_cwd(MANAGED).unwrap();
        std::fs::create_dir_all(expected.parent().unwrap()).unwrap();
        std::fs::write(&expected, b"unexpected file").unwrap();
        let calls = std::cell::Cell::new(0);

        assert_eq!(
            create_with_id(
                &ledger,
                INSTALLATION,
                OWNER,
                REQUEST,
                2,
                POLICY,
                test_binding(),
                || Ok(MANAGED.into()),
                |_, _, _, _| {
                    calls.set(calls.get() + 1);
                    Ok(NATIVE.into())
                },
            ),
            Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into())
        );
        assert_eq!(calls.get(), 0);
        let record = ledger.session_request(REQUEST).unwrap().unwrap();
        assert_eq!(record.state, "rejected");
        assert_eq!(
            replay(&ledger, INSTALLATION, OWNER),
            Err("PERSONAL_CHAT_CREATE_REJECTED".into())
        );
    }

    #[test]
    fn accepted_request_rejects_provider_version_changes_without_creating_a_second_session() {
        let fixture = Fixture::new();
        let calls = std::cell::Cell::new(0);
        let mut selected = test_binding();
        selected.channel_route = Some(PersonalChatChannelRoutePin {
            instance_id: "weixin-instance".into(),
            generation: 9,
        });
        create_with(
            &fixture.ledger(),
            INSTALLATION,
            OWNER,
            REQUEST,
            2,
            POLICY,
            selected.clone(),
            |_, _, _, _| {
                calls.set(calls.get() + 1);
                Ok(NATIVE.into())
            },
        )
        .unwrap();

        // The first create chooses a generated managed ID, so inspect the accepted receipt.
        let record = fixture.ledger().session_request(REQUEST).unwrap().unwrap();
        let session_id = record.payload["session"]["session_id"].as_str().unwrap();
        let persisted = fixture
            .ledger()
            .personal_chat_session_profile(session_id, INSTALLATION, OWNER)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.create_binding, selected);

        let mut changed = persisted.create_binding;
        changed.execution_provider.as_mut().unwrap().version = format!("sha256:{}", "f".repeat(64));
        assert_eq!(
            create_with(
                &fixture.ledger(),
                INSTALLATION,
                OWNER,
                REQUEST,
                2,
                POLICY,
                changed,
                |_, _, _, _| {
                    calls.set(calls.get() + 1);
                    Ok("must-not-be-created".into())
                },
            ),
            Err(REQUEST_CONFLICT.into())
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(
            fixture
                .ledger()
                .session_request(REQUEST)
                .unwrap()
                .unwrap()
                .payload["session"]["session_id"],
            session_id
        );
    }

    #[test]
    fn after_native_observation_the_original_managed_id_and_binding_are_recovered() {
        let fixture = Fixture::new();
        fixture.prepare();
        fixture.observe_native();
        let reopened = fixture.ledger();
        assert!(reopened.get_session_binding(MANAGED).unwrap().is_none());
        let receipt = replay(&reopened, INSTALLATION, OWNER).unwrap();
        assert_eq!(receipt["session"]["session_id"], MANAGED);
        let profile = reopened
            .personal_chat_session_profile(MANAGED, INSTALLATION, OWNER)
            .unwrap()
            .unwrap();
        assert_eq!(
            (profile.policy_version, profile.policy_sha256.as_str()),
            (2, POLICY)
        );
        assert_eq!(
            replay(&fixture.ledger(), INSTALLATION, OWNER).unwrap(),
            receipt
        );
    }

    #[test]
    fn a_crash_after_reservation_does_not_retry_native_create() {
        let fixture = Fixture::new();
        fixture.prepare();
        let reopened = fixture.ledger();
        assert_eq!(
            replay(&reopened, INSTALLATION, OWNER),
            Err(INDETERMINATE.into())
        );
        assert_eq!(
            reopened.session_request(REQUEST).unwrap().unwrap().state,
            "prepared"
        );
        assert!(reopened.get_session_binding(MANAGED).unwrap().is_none());
    }

    #[test]
    fn uncertain_native_failure_is_recorded_without_exposing_native_errors() {
        let fixture = Fixture::new();
        let failure = create_with(
            &fixture.ledger(),
            INSTALLATION,
            OWNER,
            REQUEST,
            2,
            POLICY,
            test_binding(),
            |_, _, _, _| Err("fixture-provider-private-error".into()),
        );
        assert_eq!(failure, Err(INDETERMINATE.into()));
        let reopened = fixture.ledger();
        let record = reopened.session_request(REQUEST).unwrap().unwrap();
        assert_eq!(record.state, "indeterminate");
        assert!(!record
            .payload
            .to_string()
            .contains("fixture-provider-private-error"));
        assert_eq!(
            replay(&reopened, INSTALLATION, OWNER),
            Err(INDETERMINATE.into())
        );
    }

    #[test]
    fn foreign_owners_and_installations_cannot_observe_or_settle_a_receipt() {
        let fixture = Fixture::new();
        let deny_foreign = || {
            let ledger = fixture.ledger();
            assert_eq!(
                replay(&ledger, "another-installation", OWNER),
                Err(OWNER_DENIED.into())
            );
            assert_eq!(
                replay(&ledger, INSTALLATION, "another-owner"),
                Err(OWNER_DENIED.into())
            );
        };
        fixture.prepare();
        deny_foreign();
        fixture.observe_native();
        deny_foreign();
        assert!(fixture
            .ledger()
            .get_session_binding(MANAGED)
            .unwrap()
            .is_none());
        replay(&fixture.ledger(), INSTALLATION, OWNER).unwrap();
        deny_foreign();
    }
}
