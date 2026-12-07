//! Owned Claude Code turns over the native stream-json CLI.
use super::{
    claude_access::Access, claude_files, claude_mcp, claude_native, claude_wire as wire,
    control::SessionRuntimeReference, controller, events::SessionRuntimeEvent, preview,
};
use crate::{
    channels::contracts::require_identifier,
    store::local_runs::{
        channel_session_profiles::{
            PersonalChatExecutionProfile, PersonalChatExecutionProviderPin,
        },
        LocalRunLedger,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const PROVIDER: &str = "personal.claude";
pub(crate) const EXECUTION_ACCESS: &str = if cfg!(windows) {
    "selected_workspace_files"
} else {
    "conversation_only"
};
const READY_TIMEOUT: Duration = Duration::from_secs(25);
const TURN_TIMEOUT: Duration = Duration::from_secs(900);

mod binding;
use binding::Launch;
#[cfg(all(test, windows))]
mod executor_binding_tests;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub operation: String,
    pub session_id: Option<String>,
    pub content: Option<String>,
    pub request_id: Option<String>,
    pub expected_turn_id: Option<String>,
    pub file_grant_id: Option<String>,
    pub skill_references: Option<Value>,
}

pub(crate) fn select_files(
    session_id: &str,
    workspace: &Path,
    files: Vec<PathBuf>,
    writable: bool,
) -> Result<Value, String> {
    claude_files::select(
        session_id,
        workspace,
        claude_files::Grant { files, writable },
    )
}

pub(crate) fn call(workspace: &str, request: Request) -> Result<Value, String> {
    call_value(
        workspace,
        serde_json::to_value(request).map_err(|_| "CLAUDE_REQUEST_INVALID")?,
    )
}

pub(crate) fn create(workspace: &str, execution_access: Option<&str>) -> Result<Value, String> {
    create_with_binding(workspace, execution_access, None)
}

pub(crate) fn create_with_binding(
    workspace: &str,
    execution_access: Option<&str>,
    expected: Option<&crate::store::local_runs::session_executor::SessionExecutorBinding>,
) -> Result<Value, String> {
    call_value(
        workspace,
        json!({"operation":"create","execution_access":execution_access,"expected_executor":expected}),
    )
}

pub(crate) fn switch_binding(workspace: &str, access: &str) -> Result<Value, String> {
    call_value(
        workspace,
        json!({"operation":"probe-switch","execution_access":access}),
    )
}

fn call_value(workspace: &str, request: Value) -> Result<Value, String> {
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    if !Path::new(&workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    if request["operation"] == "interrupt" {
        if let Some(owner) = controller::existing(PROVIDER, &workspace) {
            return owner.call(request);
        }
        return Err("CLAUDE_TURN_NOT_OWNED".into());
    }
    let scope = workspace.clone();
    let owner = controller::resolve(PROVIDER, &workspace, move |listener, token, stop, ready| {
        thread::spawn(move || serve(listener, token, scope, stop, ready));
    })?;
    owner.call(request)
}

pub(crate) fn read_preview(workspace: &str, managed: &str) -> Option<preview::Preview> {
    if let Some(value) = preview::snapshot(managed) {
        return Some(value);
    }
    let owner = controller::existing(PROVIDER, workspace)?;
    let value = owner
        .call_with_timeout(
            json!({"operation":"preview","session_id":managed}),
            Duration::from_millis(350),
        )
        .ok()?;
    serde_json::from_value(value).ok()
}

pub(crate) fn question_control(workspace: &str, input: Value) -> Result<Value, String> {
    let owner = controller::existing(PROVIDER, workspace).ok_or("SESSION_INTERACTION_EXPIRED")?;
    let timeout = if input["operation"] == "question.list" {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(3)
    };
    owner.call_with_timeout(input, timeout)
}

pub(crate) fn new_native_id() -> Result<String, String> {
    wire::session_uuid()
}

/// ChatOnly reserves Claude's native session UUID in the durable create
/// receipt. Claude creates the transcript on the first invocation using this
/// UUID and the ledger-derived scratch cwd.
pub(in crate::session_service) fn create_personal_chat_native(
    _cwd: &Path,
    expected_provider: &PersonalChatExecutionProviderPin,
) -> Result<String, String> {
    let current = crate::session_service::personal_chat::current_provider_pin(PROVIDER)?;
    if current != *expected_provider {
        return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
    }
    wire::session_uuid()
}

pub(crate) fn has_installation_candidate() -> bool {
    super::claude_wire::executable().is_ok()
}

pub(crate) fn personal_chat_executable_identity() -> Result<(PathBuf, String), String> {
    let executable = wire::executable()?;
    let version = crate::runtime::process::verify_command(executable.as_os_str(), &["--version"])
        .map_err(|_| "CLAUDE_RUNTIME_UNAVAILABLE")?;
    if !version.contains("(Claude Code)") {
        return Err("CLAUDE_RUNTIME_UNAVAILABLE".into());
    }
    Ok((executable, version))
}

pub(crate) fn creation_access(value: Option<&str>) -> Result<Option<String>, String> {
    Ok(Access::parse(value)?.persisted().map(str::to_string))
}

struct Live {
    turn: String,
    stop: mpsc::SyncSender<mpsc::Sender<Result<(), String>>>,
    interactions: Arc<Mutex<super::claude_interactions::Interactions>>,
}

struct Owner {
    executable: PathBuf,
    workspace: String,
    personal: Option<PersonalOwner>,
    ledger: LocalRunLedger,
    active: Mutex<HashMap<String, Live>>,
}

#[derive(Clone)]
struct PersonalOwner {
    installation_id: String,
    local_principal_id: String,
    provider_pin: PersonalChatExecutionProviderPin,
    #[cfg(test)]
    pin_resolver: fn(
        Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String>,
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct PersonalOwnerKey {
    ledger: PathBuf,
    installation_id: String,
    local_principal_id: String,
}

/// Native control for trusted local ChatOnly host code. The owner is keyed by
/// ledger and authenticated local identity, never by a caller workspace.
#[derive(Clone)]
pub(in crate::session_service) struct PersonalChatRuntime(Arc<Owner>);

impl PersonalChatRuntime {
    pub(in crate::session_service) fn new(
        ledger: LocalRunLedger,
        installation_id: &str,
        local_principal_id: &str,
    ) -> Result<Self, String> {
        require_identifier("INSTALLATION_ID", installation_id)?;
        require_identifier("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !ledger.path().is_absolute() {
            return Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into());
        }
        let ledger_root = ledger
            .path()
            .parent()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let ledger_file = ledger
            .path()
            .file_name()
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let key = PersonalOwnerKey {
            ledger: ledger_root.join(ledger_file),
            installation_id: installation_id.into(),
            local_principal_id: local_principal_id.into(),
        };
        static OWNERS: OnceLock<Mutex<HashMap<PersonalOwnerKey, Weak<Owner>>>> = OnceLock::new();
        let mut owners = OWNERS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| "CLAUDE_OWNER_UNAVAILABLE")?;
        owners.retain(|_, owner| owner.strong_count() > 0);
        if let Some(owner) = owners.get(&key).and_then(Weak::upgrade) {
            return Ok(Self(owner));
        }
        let (executable, provider_pin) =
            crate::session_service::personal_chat::current_claude_provider_identity()?;
        let owner = Arc::new(Owner {
            executable,
            workspace: String::new(),
            personal: Some(PersonalOwner {
                installation_id: installation_id.into(),
                local_principal_id: local_principal_id.into(),
                provider_pin,
                #[cfg(test)]
                pin_resolver: crate::session_service::personal_chat::require_current_provider_pin,
            }),
            ledger,
            active: Mutex::default(),
        });
        owners.insert(key, Arc::downgrade(&owner));
        Ok(Self(owner))
    }

    pub(in crate::session_service) fn send(
        &self,
        session_id: &str,
        content: &str,
        provider_request_id: &str,
    ) -> Result<Value, String> {
        self.send_with_skills(session_id, content, provider_request_id, &[])
    }

    pub(in crate::session_service) fn send_with_skills(
        &self,
        session_id: &str,
        content: &str,
        provider_request_id: &str,
        skills: &[crate::session_service::conversation_skills::SkillReference],
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0.start(
            session,
            Request {
                operation: "send".into(),
                session_id: None,
                content: Some(content.into()),
                request_id: Some(provider_request_id.into()),
                expected_turn_id: None,
                file_grant_id: None,
                skill_references: (!skills.is_empty()).then(|| json!(skills)),
            },
        )
    }

    pub(in crate::session_service) fn reconcile(&self, session_id: &str) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0.reconcile(&session)
    }

    pub(in crate::session_service) fn interrupt_guarded<G>(
        &self,
        session_id: &str,
        expected_turn_id: &str,
        authorize_enqueue: impl FnOnce() -> Result<G, String>,
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0
            .interrupt_guarded(&session, expected_turn_id, authorize_enqueue)
    }

    pub(in crate::session_service) fn interrupt(
        &self,
        session_id: &str,
        expected_turn_id: &str,
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0.interrupt(&session, expected_turn_id)
    }
}

impl Owner {
    fn binding(&self, session: Option<&str>) -> Result<SessionRuntimeReference, String> {
        let session = session.ok_or("CLAUDE_REQUEST_INVALID")?;
        if self.personal.is_some() {
            return Ok(self.personal_profile(session)?.binding);
        }
        let reference = self
            .ledger
            .get_session_binding(session)
            .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?
            .ok_or("CLAUDE_SESSION_NOT_FOUND")?;
        if !reference.matches_owner(PROVIDER, &self.workspace) {
            return Err("SESSION_WORKSPACE_MISMATCH".into());
        }
        Ok(reference)
    }

    fn personal_profile(&self, session_id: &str) -> Result<PersonalChatExecutionProfile, String> {
        let owner = self.personal.as_ref().ok_or("PERSONAL_CHAT_OWNER_DENIED")?;
        let profile = self
            .ledger
            .personal_chat_session_profile(
                session_id,
                &owner.installation_id,
                &owner.local_principal_id,
            )
            .map_err(|error| match error.to_string().as_str() {
                "PERSONAL_CHAT_OWNER_DENIED" | "PERSONAL_CHAT_SESSION_ID_INVALID" => {
                    "PERSONAL_CHAT_SESSION_UNAVAILABLE"
                }
                _ => "PERSONAL_CHAT_PROFILE_UNAVAILABLE",
            })?
            .ok_or("PERSONAL_CHAT_SESSION_UNAVAILABLE")?;
        let pin = profile
            .create_binding
            .execution_provider
            .as_ref()
            .ok_or("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED")?;
        let current = {
            #[cfg(test)]
            {
                (owner.pin_resolver)(Some(pin))?
            }
            #[cfg(not(test))]
            {
                crate::session_service::personal_chat::require_current_provider_pin(Some(pin))?
            }
        };
        let expected_cwd = self
            .ledger
            .personal_chat_runtime_cwd(session_id)
            .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let canonical_cwd =
            crate::session_service::runtime::personal_chat_scope::validate_existing_scratch(
                &self.ledger,
                session_id,
            )?;
        let canonical_profile_cwd = std::fs::canonicalize(&profile.runtime_cwd)
            .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let metadata = std::fs::symlink_metadata(&profile.runtime_cwd)
            .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        if current != owner.provider_pin
            || pin != &owner.provider_pin
            || profile.binding.runtime_provider != PROVIDER
            || profile.binding.workspace_ref.is_some()
            || profile.binding.project_id.is_some()
            || profile.binding.history_session_id.is_some()
            || profile.runtime_cwd != expected_cwd
            || canonical_cwd != canonical_profile_cwd
            || !metadata.is_dir()
            || crate::session_service::runtime::personal_chat_scope::is_reparse_point(&metadata)
        {
            return Err("PERSONAL_CHAT_PROFILE_INVALID".into());
        }
        let mut profile = profile;
        profile.runtime_cwd = canonical_cwd;
        Ok(profile)
    }

    fn reconcile(&self, session: &SessionRuntimeReference) -> Result<Value, String> {
        let active = self.active.lock().map_err(|_| "CLAUDE_OWNER_UNAVAILABLE")?;
        let live = active.contains_key(&session.session_id);
        let recovered = if live {
            false
        } else {
            let state = self
                .ledger
                .session_turn_state(&session.session_id)
                .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
            self.record_lost_turn(session, state["active_turn"].as_str().unwrap_or_default())?
        };
        Ok(json!({"live":live,"complete_at_snapshot":false,"recovered_unknown_turn":recovered}))
    }

    fn interrupt(
        &self,
        session: &SessionRuntimeReference,
        expected_turn_id: &str,
    ) -> Result<Value, String> {
        self.interrupt_guarded(session, expected_turn_id, || Ok(()))
    }

    fn interrupt_guarded<G>(
        &self,
        session: &SessionRuntimeReference,
        expected_turn_id: &str,
        authorize_enqueue: impl FnOnce() -> Result<G, String>,
    ) -> Result<Value, String> {
        let (reply, receipt) = mpsc::channel();
        {
            let active = self.active.lock().map_err(|_| "CLAUDE_OWNER_UNAVAILABLE")?;
            let turn = active
                .get(&session.session_id)
                .filter(|live| live.turn == expected_turn_id)
                .ok_or("CLAUDE_TURN_NOT_OWNED")?;
            let _authorization = authorize_enqueue()?;
            turn.stop
                .try_send(reply)
                .map_err(|_| "CLAUDE_STOP_UNAVAILABLE")?;
        }
        receipt
            .recv_timeout(Duration::from_secs(8))
            .map_err(|_| "CLAUDE_STOP_UNCONFIRMED")??;
        Ok(json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":expected_turn_id}}}))
    }

    fn execution_executable(&self, session_id: &str) -> Result<PathBuf, String> {
        let Some(owner) = self.personal.as_ref() else {
            return Ok(self.executable.clone());
        };
        let profile = self.personal_profile(session_id)?;
        if profile.create_binding.execution_provider.as_ref() != Some(&owner.provider_pin) {
            return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
        }
        #[cfg(test)]
        {
            Ok(self.executable.clone())
        }
        #[cfg(not(test))]
        {
            let (executable, current) =
                crate::session_service::personal_chat::current_claude_provider_identity()?;
            if current != owner.provider_pin {
                return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
            }
            Ok(executable)
        }
    }

    fn dispatch(self: &Arc<Self>, payload: Value) -> Result<Value, String> {
        if matches!(
            payload["operation"].as_str(),
            Some("question.list" | "question.answer")
        ) {
            if self.personal.is_some() {
                return Err("SESSION_INTERACTION_UNAVAILABLE".into());
            }
            let control: super::claude_interactions::Control = serde_json::from_value(payload)
                .map_err(|_| "SESSION_INTERACTION_ANSWER_INVALID")?;
            self.binding(Some(&control.session_id))?;
            let active = self
                .active
                .lock()
                .map_err(|_| "SESSION_INTERACTION_EXPIRED")?;
            let live = active
                .get(&control.session_id)
                .filter(|live| live.turn == control.turn_id)
                .ok_or("SESSION_INTERACTION_EXPIRED")?;
            let result = live
                .interactions
                .lock()
                .map_err(|_| "SESSION_INTERACTION_EXPIRED")?
                .control(&control);
            return result;
        }
        if matches!(
            payload["operation"].as_str(),
            Some("create" | "probe-switch")
        ) {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Create {
                operation: String,
                execution_access: Option<String>,
                expected_executor:
                    Option<crate::store::local_runs::session_executor::SessionExecutorBinding>,
            }
            let request: Create =
                serde_json::from_value(payload).map_err(|_| "CLAUDE_REQUEST_INVALID")?;
            let access = Access::parse(request.execution_access.as_deref())?;
            let launch = Launch::capture(
                &self.executable,
                Path::new(&self.workspace),
                access,
                request.expected_executor.as_ref(),
            )?;
            if request.operation == "probe-switch" {
                return Ok(json!({"executor_binding":launch.binding}));
            }
            return Ok(
                json!({"provider_session_id":new_native_id()?,"executor_binding":launch.binding}),
            );
        }
        let request: Request =
            serde_json::from_value(payload).map_err(|_| "CLAUDE_REQUEST_INVALID")?;
        if request.operation == "probe" {
            Launch::capture(
                &self.executable,
                Path::new(&self.workspace),
                Access::Legacy,
                None,
            )?;
            return Ok(json!({"available":true}));
        }
        let session = self.binding(request.session_id.as_deref())?;
        let id = &session.session_id;
        match request.operation.as_str() {
            "preview" => Ok(json!(preview::snapshot(id))),
            "reconcile" => self.reconcile(&session),
            "interrupt" => self.interrupt(
                &session,
                request
                    .expected_turn_id
                    .as_deref()
                    .ok_or("SESSION_TURN_REQUIRED")?,
            ),
            "send" => self.start(session, request),
            _ => Err("CLAUDE_REQUEST_INVALID".into()),
        }
    }

    fn start(
        self: &Arc<Self>,
        session: SessionRuntimeReference,
        request: Request,
    ) -> Result<Value, String> {
        use crate::session_service::conversation_skills;
        let references = request
            .skill_references
            .map(serde_json::from_value::<Vec<conversation_skills::SkillReference>>)
            .transpose()
            .map_err(|_| conversation_skills::INVALID)?
            .unwrap_or_default();
        conversation_skills::validate_references(&references, PROVIDER)?;
        let content = request
            .content
            .filter(|c| {
                (!c.trim().is_empty() || !references.is_empty()) && c.chars().count() <= 32_000
            })
            .ok_or("CLAUDE_REQUEST_INVALID")?;
        let personal_profile = if self.personal.is_some() {
            if request.file_grant_id.is_some() {
                return Err("PERSONAL_CHAT_FILE_GRANT_DENIED".into());
            }
            Some(self.personal_profile(&session.session_id)?)
        } else {
            None
        };
        let workspace = personal_profile
            .is_none()
            .then(|| Path::new(&self.workspace));
        let guided = conversation_skills::guidance(workspace, &references, &content)?;
        let provider_id = request.request_id.ok_or("CLAUDE_REQUEST_INVALID")?;
        let turn = wire::request_uuid(&provider_id);
        let session_id = session.session_id.clone();
        let (signal, control) = mpsc::sync_channel(1);
        let (delivered, receipt) = mpsc::channel();
        {
            let mut active = self.active.lock().map_err(|_| "CLAUDE_OWNER_UNAVAILABLE")?;
            if active.contains_key(&session_id) {
                return Err("SESSION_BUSY".into());
            }
            if active.len() >= 8 {
                return Err("CLAUDE_OWNER_BUSY".into());
            }
            let status = self
                .ledger
                .session_turn_state(&session_id)
                .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
            if status["active_turn"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            {
                return Err("CLAUDE_TURN_RECOVERY_REQUIRED".into());
            }
            let resume = status["as_of_sequence"]
                .as_u64()
                .is_some_and(|value| value > 0);
            let stored_access = self
                .ledger
                .session_execution_access(&session_id)
                .map_err(|_| "CLAUDE_EXECUTION_ACCESS_INVALID")?;
            let access = Access::parse(stored_access.as_deref())?;
            if access != Access::Legacy && request.file_grant_id.is_some() {
                return Err("CLAUDE_FILE_GRANT_MODE_MISMATCH".into());
            }
            // Personal IM retains its own pinned provider and scratch cwd.
            // It is never upgraded through the workspace execution binding.
            let launch = if personal_profile.is_some() {
                if access != Access::Legacy {
                    return Err("PERSONAL_CHAT_EXECUTION_ACCESS_DENIED".into());
                }
                None
            } else {
                let expected = self
                    .ledger
                    .session_executor_binding(&session_id)
                    .map_err(|error| error.to_string())?
                    .ok_or("SESSION_EXECUTOR_UNBOUND")?;
                Some(Launch::capture(
                    &self.executable,
                    Path::new(&self.workspace),
                    access,
                    Some(&expected),
                )?)
            };
            let native_lease = matches!(access, Access::Full | Access::Approval)
                .then(|| {
                    let target = personal_profile
                        .is_none()
                        .then(|| format!("conversation:{session_id}"))
                        .unwrap_or_default();
                    crate::workspace_lease::RuntimeLeaseGuard::acquire_for_target(
                        Path::new(&self.workspace),
                        &turn,
                        &target,
                        900,
                    )
                })
                .transpose()
                .map_err(|_| "CLAUDE_WORKSPACE_WRITE_BUSY")?;
            let scope = request
                .file_grant_id
                .as_deref()
                .map(|id| {
                    let grant = claude_files::take(&session_id, id)?;
                    claude_files::Scope::open(Path::new(&self.workspace), &grant, &turn)
                })
                .transpose()?;
            let cwd = personal_profile.as_ref().map_or_else(
                || PathBuf::from(&self.workspace),
                |profile| profile.runtime_cwd.clone(),
            );
            let owned = self.clone();
            let work_id = session_id.clone();
            let work_turn = turn.clone();
            let interactions = Arc::new(Mutex::new(
                super::claude_interactions::Interactions::default(),
            ));
            active.insert(
                session_id,
                Live {
                    turn: turn.clone(),
                    stop: signal,
                    interactions: interactions.clone(),
                },
            );
            thread::spawn(move || {
                let outcome = owned.run(
                    &session,
                    &work_turn,
                    &provider_id,
                    &content,
                    guided.as_deref(),
                    &references,
                    cwd,
                    resume,
                    &interactions,
                    control,
                    &delivered,
                    scope,
                    access,
                    native_lease.as_ref(),
                    launch,
                );
                // run drops the entire owned process tree before releasing the
                // workspace write fence, including on uncertain delivery.
                drop(native_lease);
                if let Err(error) = outcome {
                    // run has dropped the owned process tree and file bridge.
                    // This closes the host activity, not the unknown native
                    // result. Never replay the input or fabricate a success.
                    let _ = owned.record_lost_turn(&session, &work_turn);
                    let _ = delivered.send(Err(error));
                }
                preview::clear(&work_id, Some(&work_turn), None);
                if let Ok(mut active) = owned.active.lock() {
                    active.remove(&work_id);
                }
            });
        }
        let details = receipt
            .recv_timeout(READY_TIMEOUT)
            .map_err(|_| "CLAUDE_DELIVERY_UNCONFIRMED")??;
        let mut result = json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":turn}}});
        if !details.is_null() {
            result["result"]["value"]["skills"] = details;
        }
        Ok(result)
    }

    fn record(
        &self,
        s: &SessionRuntimeReference,
        turn: &str,
        kind: &str,
        identity: &str,
        payload: Value,
    ) -> Result<(), String> {
        if self.personal.is_some() {
            let profile = self.personal_profile(&s.session_id)?;
            if profile.binding != *s {
                return Err("PERSONAL_CHAT_SESSION_UNAVAILABLE".into());
            }
        }
        let bytes = serde_json::to_vec(&(s.provider_session_id.as_str(), turn, kind, identity))
            .map_err(|_| "CLAUDE_FRAME_INVALID")?;
        let event = SessionRuntimeEvent {
            runtime_provider: PROVIDER.into(),
            provider_session_id: s.provider_session_id.clone(),
            provider_event_id: format!("claude-{:x}", Sha256::digest(bytes)),
            provider_sequence: None,
            turn_id: Some(turn.into()),
            event_type: kind.into(),
            occurred_at_ms: None,
            payload,
        };
        self.ledger
            .append_session_event(&event)
            .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?
            .ok_or("CLAUDE_BINDING_UNAVAILABLE")?;
        Ok(())
    }

    fn record_lost_turn(&self, s: &SessionRuntimeReference, turn: &str) -> Result<bool, String> {
        let state = self
            .ledger
            .session_turn_state(&s.session_id)
            .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
        if turn.is_empty() || state["active_turn"].as_str() != Some(turn) {
            return Ok(false);
        }
        self.record(
            s,
            turn,
            "turn.failed",
            turn,
            json!({
                "outcome":"unknown", "origin":"host_observation",
                "reason":"native_connection_lost", "native_outcome":"unknown"
            }),
        )?;
        self.ledger
            .set_session_stream_state(&s.session_id, "stopped")
            .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        self: &Arc<Self>,
        s: &SessionRuntimeReference,
        turn: &str,
        provider_id: &str,
        content: &str,
        guided: Option<&str>,
        references: &[crate::session_service::conversation_skills::SkillReference],
        cwd: PathBuf,
        resume: bool,
        interactions: &Mutex<super::claude_interactions::Interactions>,
        control: mpsc::Receiver<mpsc::Sender<Result<(), String>>>,
        delivered: &mpsc::Sender<Result<Value, String>>,
        scope: Option<claude_files::Scope>,
        access: Access,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        launch: Option<Launch>,
    ) -> Result<(), String> {
        let native = &s.provider_session_id;
        if let Some(launch) = &launch {
            launch.validate_file()?;
        }
        let bridge = scope
            .map(|scope| {
                let owner = self.clone();
                let reference = s.clone();
                let turn = turn.to_owned();
                claude_mcp::Bridge::start(scope, move |kind, id, data| {
                    owner.record(&reference, &turn, kind, id, data)
                })
            })
            .transpose()?;
        let executable = match &launch {
            Some(launch) => launch.path().to_path_buf(),
            None => self.execution_executable(&s.session_id)?,
        };
        let mut process = OwnedClaude::start(
            &executable,
            &cwd,
            native,
            resume,
            bridge.as_ref(),
            access,
            native_lease,
        )?;
        // On early exit, revoke and drain tools before the owned process
        // drops. The bridge retains its workspace lease through teardown.
        let revoke_on_exit = bridge.as_ref().map(claude_mcp::Bridge::revoke_on_drop);
        // All identity errors above and here precede the first native input.
        // Once write starts, preserve the original uncertain-delivery path.
        if let Some(launch) = &launch {
            launch.validate_file()?;
        }
        let launch_pid = process.child.id();
        let launch_observed_at = chrono::Utc::now().to_rfc3339();
        process.write(wire::message(native, turn, guided.unwrap_or(content)))?;
        let started = Instant::now();
        let deadline = started + TURN_TIMEOUT;
        let mut init = false;
        let mut accepted = false;
        let mut stop = None;
        let mut stop_confirmed = false;
        let mut terminal = None;
        let mut authentication_failed = false;
        let mut native_tools = claude_native::Tools::default();
        while Instant::now() < deadline {
            if !accepted && started.elapsed() >= READY_TIMEOUT {
                break;
            }
            if let Ok(reply) = control.try_recv() {
                if accepted && stop.is_none() && terminal.is_none() {
                    if let Some(bridge) = &bridge {
                        bridge.revoke();
                    }
                    let id = wire::session_uuid()?;
                    if process.write(wire::interrupt(&id)).is_err() {
                        let _ = reply.send(Err("CLAUDE_STOP_UNCONFIRMED".into()));
                        break;
                    }
                    stop = Some((id, reply, Instant::now() + Duration::from_secs(7)));
                } else {
                    let _ = reply.send(Err("CLAUDE_STOP_UNAVAILABLE".into()));
                }
            }
            if stop
                .as_ref()
                .is_some_and(|(_, _, expiry)| Instant::now() >= *expiry)
            {
                if let Some((_, reply, _)) = stop.take() {
                    let _ = reply.send(Err("CLAUDE_STOP_UNCONFIRMED".into()));
                }
            }
            if access == Access::Approval {
                let stopping = stop.is_some() || terminal.is_some();
                let replies = interactions
                    .lock()
                    .map_err(|_| "SESSION_INTERACTION_UNAVAILABLE")?
                    .drain(stopping);
                for reply in replies {
                    process.write(reply)?;
                }
            }
            let row = match process.frames.recv_timeout(Duration::from_millis(75)) {
                Ok(Ok(row)) => row,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if terminal.is_some() && stop.is_none() {
                        break;
                    }
                    continue;
                }
                _ => break,
            };
            let tools = bridge.as_ref().map_or(&[][..], |bridge| bridge.tools());
            let decoded = if access == Access::Legacy {
                wire::decode_scoped(&row, native, turn, tools)
            } else {
                wire::decode_native(&row, native, turn, access, &mut native_tools)
            };
            let frame = match decoded {
                Ok(frame) => frame,
                Err(error) if !accepted => return Err(error),
                Err(_) => break,
            };
            let held = access == Access::Approval
                && accepted
                && stop.is_none()
                && terminal.is_none()
                && interactions
                    .lock()
                    .map_err(|_| "SESSION_INTERACTION_UNAVAILABLE")?
                    .receive(&row, &self.workspace, turn)
                    .unwrap_or(false);
            if held {
                crate::session_service::changes::notify(&s.session_id);
            } else if let Some(denial) = wire::deny_interactive(&row)? {
                process.write(denial)?;
            }
            match frame {
                wire::Frame::Ready => init = true,
                // A resumed Claude process can withhold the replay until the
                // assistant block ends. A top-level native response on this
                // dedicated stream can only answer the one input we wrote.
                receipt @ (wire::Frame::Delivered | wire::Frame::ResponseStarted)
                    if init && !accepted =>
                {
                    let evidence = if receipt == wire::Frame::Delivered {
                        "native_replay"
                    } else {
                        "exclusive_native_response"
                    };
                    self.record(
                        s,
                        turn,
                        "turn.started",
                        turn,
                        launch.as_ref().map_or_else(|| json!({}), |launch| json!({
                            "executor_binding":launch.binding,
                            "executor_launch":{"pid":launch_pid,"observed_at":launch_observed_at}
                        })),
                    )?;
                    let mut user = json!({"content":content,"request_id":provider_id,"delivery_evidence":evidence});
                    let skills = if references.is_empty() {
                        Value::Null
                    } else {
                        let skills = crate::session_service::conversation_skills::receipt(
                            references, evidence,
                        );
                        user["skills"] = skills.clone();
                        skills
                    };
                    self.record(s, turn, "message.user", turn, user)?;
                    self.ledger
                        .set_session_stream_state(&s.session_id, "live")
                        .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
                    accepted = true;
                    if let Some(bridge) = &bridge {
                        bridge.activate();
                    }
                    preview::begin(&s.session_id, turn, turn, None, None);
                    let _ = delivered.send(Ok(skills));
                }
                wire::Frame::Delta(text) if accepted => {
                    preview::append(&s.session_id, turn, turn, text)
                }
                wire::Frame::Message(id, text) if accepted => {
                    self.record(s, turn, "message.assistant", id, json!({"content":text}))?;
                    preview::begin(&s.session_id, turn, turn, None, None);
                }
                wire::Frame::AuthenticationFailed => authentication_failed = true,
                wire::Frame::StopReceipt(id, ok)
                    if stop.as_ref().is_some_and(|(wanted, _, _)| wanted == id) =>
                {
                    let (_, reply, _) = stop.take().expect("receipt matches active control");
                    stop_confirmed = ok;
                    let _ = reply.send(if ok {
                        Ok(())
                    } else {
                        Err("CLAUDE_STOP_REJECTED".into())
                    });
                    if terminal.is_some() {
                        break;
                    }
                }
                wire::Frame::Result {
                    ok,
                    execution_error,
                } => {
                    terminal = Some((ok, execution_error));
                    if stop.is_none() {
                        break;
                    }
                }
                _ => {}
            }
            if accepted && access != Access::Legacy {
                for event in native_tools.project(&row)? {
                    self.record(s, turn, event.kind, &event.id, event.payload)?;
                }
            }
        }
        if let Some(bridge) = &bridge {
            bridge.revoke();
        }
        if !accepted {
            return Err("CLAUDE_DELIVERY_UNCONFIRMED".into());
        }
        let (kind, outcome) = match terminal {
            Some(_) if authentication_failed => ("turn.failed", "authentication_required"),
            Some((true, _)) => ("turn.completed", "succeeded"),
            Some((false, true)) if stop_confirmed => ("turn.canceled", "canceled"),
            Some((false, _)) => ("turn.failed", "failed"),
            None => {
                self.ledger
                    .set_session_stream_state(&s.session_id, "stopped")
                    .map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
                return Err("CLAUDE_TURN_RECOVERY_REQUIRED".into());
            }
        };
        process.finish();
        drop(revoke_on_exit);
        drop(process);
        drop(bridge);
        let payload = if self.personal.is_some() {
            json!({
                "outcome": outcome,
                "origin": "native_prompt_response",
                "request_id": provider_id,
            })
        } else {
            json!({"outcome":outcome})
        };
        self.record(s, turn, kind, turn, payload)
    }
}

struct OwnedClaude {
    child: Child,
    tree: crate::runtime::owned_tree::OwnedTree,
    input: Option<std::process::ChildStdin>,
    frames: mpsc::Receiver<Result<Value, ()>>,
}

impl OwnedClaude {
    fn start(
        executable: &Path,
        scope: &Path,
        native: &str,
        resume: bool,
        bridge: Option<&claude_mcp::Bridge>,
        access: Access,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
    ) -> Result<Self, String> {
        #[cfg(test)]
        let mut command = if executable
            .extension()
            .is_some_and(|extension| extension == "ps1")
        {
            let system_root =
                std::env::var_os("SystemRoot").ok_or("CLAUDE_TEST_SHELL_UNAVAILABLE")?;
            let powershell =
                PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let mut command = Command::new(powershell);
            command
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(executable)
                .args([
                    "--print",
                    "--verbose",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--replay-user-messages",
                    "--permission-mode",
                    "dontAsk",
                    "--setting-sources",
                    "user",
                    "--strict-mcp-config",
                    "--mcp-config",
                    r#"{"mcpServers":{}}"#,
                    "--settings",
                    r#"{"disableAllHooks":true}"#,
                    "--no-chrome",
                    "--disable-slash-commands",
                    "--tools",
                    "",
                    if resume { "--resume" } else { "--session-id" },
                    native,
                ])
                .current_dir(scope);
            command
        } else {
            wire::command(executable, scope, native, resume, bridge, access)
        };
        #[cfg(not(test))]
        let mut command = wire::command(executable, scope, native, resume, bridge, access);
        if let Some(bridge) = bridge {
            bridge.configure(&mut command);
        }
        if let Some(lease) = native_lease {
            lease.configure_child(&mut command);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)
            .map_err(|_| "CLAUDE_RUNTIME_UNAVAILABLE")?;
        let input = child.stdin.take().ok_or("CLAUDE_PIPE_UNAVAILABLE")?;
        let output = child.stdout.take().ok_or("CLAUDE_PIPE_UNAVAILABLE")?;
        let (send, frames) = mpsc::sync_channel(32);
        thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                let bounded = (&mut output)
                    .take((wire::MAX_FRAME + 1) as u64)
                    .read_until(b'\n', &mut line);
                if !matches!(bounded, Ok(1..)) {
                    break;
                }
                let frame = if line.len() <= wire::MAX_FRAME && line.last() == Some(&b'\n') {
                    serde_json::from_slice(&line).map_err(|_| ())
                } else {
                    Err(())
                };
                let valid = frame.is_ok();
                if send.send(frame).is_err() || !valid {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            tree,
            input: Some(input),
            frames,
        })
    }

    fn write(&mut self, value: Value) -> Result<(), String> {
        let input = self.input.as_mut().ok_or("CLAUDE_PIPE_UNAVAILABLE")?;
        serde_json::to_writer(&mut *input, &value).map_err(|_| "CLAUDE_DELIVERY_UNCONFIRMED")?;
        input
            .write_all(b"\n")
            .and_then(|_| input.flush())
            .map_err(|_| "CLAUDE_DELIVERY_UNCONFIRMED".into())
    }

    fn finish(&mut self) {
        // End input after the terminal frame so Claude can flush its transcript.
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            if self.frames.recv_timeout(Duration::from_millis(25)).is_err() {
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

impl Drop for OwnedClaude {
    fn drop(&mut self) {
        if self.tree.terminate(&mut self.child).is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn serve(
    listener: std::net::TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let owner = (|| -> Result<Arc<Owner>, String> {
        let executable = wire::executable()?;
        // Probe/create still check --version. Send must compare the persisted
        // file before executing even --version on a rediscovered installation.
        let ledger =
            LocalRunLedger::open_default_best_effort().map_err(|_| "CLAUDE_LEDGER_UNAVAILABLE")?;
        Ok(Arc::new(Owner {
            executable,
            workspace: workspace.clone(),
            personal: None,
            ledger,
            active: Mutex::default(),
        }))
    })();
    let owner = match owner {
        Ok(owner) => owner,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let handler: controller::Handler = Arc::new(move |request| owner.dispatch(request));
    if ready.send(Ok(())).is_err() {
        return;
    }
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                if connections.fetch_add(1, Ordering::AcqRel) >= 32 {
                    connections.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                let (handler, token, connections) =
                    (handler.clone(), token.clone(), connections.clone());
                thread::spawn(move || {
                    let _ = controller::serve(stream, &token, &handler);
                    connections.fetch_sub(1, Ordering::AcqRel);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25))
            }
            Err(_) => break,
        }
    }
    controller::unpublish(PROVIDER, &workspace, &token);
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::session_service::personal_chat_reply::{self, PersonalChatReply};
    use crate::store::local_runs::channel_session_profiles::{
        PersonalChatChannelRoutePin, PersonalChatCreateIntent, PersonalChatExecutionScope,
    };

    const PERSONAL_SESSION: &str = "managed:6c642c72-48b9-4b78-8bce-61a32e0d4911";
    const PERSONAL_INSTALLATION: &str = "fixture-installation";
    const PERSONAL_PRINCIPAL: &str = "fixture-principal";

    fn matching_pin(
        pin: Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String> {
        pin.cloned()
            .ok_or_else(|| "PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED".into())
    }

    fn drifted_pin(
        pin: Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String> {
        let expected = pin
            .cloned()
            .ok_or_else(|| "PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED".to_string())?;
        let mut pin = matching_pin(pin)?;
        pin.version = format!("sha256:{}", "f".repeat(64));
        if pin != expected {
            Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into())
        } else {
            Ok(pin)
        }
    }

    fn fixture_pin() -> PersonalChatExecutionProviderPin {
        PersonalChatExecutionProviderPin {
            provider_id: PROVIDER.into(),
            installation_fingerprint: "a".repeat(64),
            version: format!("sha256:{}", "b".repeat(64)),
        }
    }

    fn personal_fixture(
        executable: PathBuf,
        resolver: fn(
            Option<&PersonalChatExecutionProviderPin>,
        ) -> Result<PersonalChatExecutionProviderPin, String>,
    ) -> (PathBuf, Arc<Owner>, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(format!(
            "himind-claude-personal-{}",
            new_native_id().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("ledger.sqlite3"));
        let pin = fixture_pin();
        let intent = PersonalChatCreateIntent {
            managed_session_id: PERSONAL_SESSION.into(),
            installation_id: PERSONAL_INSTALLATION.into(),
            local_principal_id: PERSONAL_PRINCIPAL.into(),
            policy_version: 2,
            policy_sha256: "c".repeat(64),
            create_binding:
                crate::store::local_runs::channel_session_profiles::PersonalChatCreateBinding {
                    execution_provider: Some(pin.clone()),
                    channel_route: Some(PersonalChatChannelRoutePin {
                        instance_id: "weixin-fixture".into(),
                        generation: 1,
                    }),
                    scope: PersonalChatExecutionScope::ChatOnlyNoWorkspace,
                },
        };
        ledger
            .reserve_personal_chat_session_create("claude-personal-create", &intent)
            .unwrap();
        crate::session_service::runtime::personal_chat_scope::prepare_scratch(
            &ledger,
            PERSONAL_SESSION,
        )
        .unwrap();
        let native = new_native_id().unwrap();
        ledger
            .mark_personal_chat_native_created(
                "claude-personal-create",
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
                &native,
            )
            .unwrap();
        ledger
            .finish_personal_chat_session_create(
                "claude-personal-create",
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
            )
            .unwrap();
        let session = ledger
            .get_session_binding(PERSONAL_SESSION)
            .unwrap()
            .unwrap();
        let owner = Arc::new(Owner {
            executable,
            workspace: String::new(),
            personal: Some(PersonalOwner {
                installation_id: PERSONAL_INSTALLATION.into(),
                local_principal_id: PERSONAL_PRINCIPAL.into(),
                provider_pin: pin,
                pin_resolver: resolver,
            }),
            ledger,
            active: Mutex::default(),
        });
        (root, owner, session)
    }

    fn copy_owner(owner: &Owner) -> Owner {
        Owner {
            executable: owner.executable.clone(),
            workspace: owner.workspace.clone(),
            personal: owner.personal.clone(),
            ledger: owner.ledger.clone(),
            active: Mutex::default(),
        }
    }

    fn fake_claude_script(log: &Path) -> PathBuf {
        let script = log.parent().unwrap().join(format!(
            "himind-fake-claude-{}.ps1",
            new_native_id().unwrap()
        ));
        let source = r#"
$log = '__LOG__'
$requestLine = [Console]::In.ReadLine()
if ([string]::IsNullOrWhiteSpace($requestLine)) { exit 31 }
$request = $requestLine | ConvertFrom-Json
$native = [string]$args[$args.Length - 1]
$mode = if ($args -contains '--resume') { '--resume' } else { '--session-id' }
[System.IO.File]::AppendAllText($log, ($mode + '|' + $native + '|' + (Get-Location).Path + "`n"))
$frames = @(
  @{type='system';subtype='init';session_id=$native;tools=@();mcp_servers=@()},
  @{type='stream_event';session_id=$native;parent_tool_use_id=$null;event=@{type='message_start';message=@{role='assistant';id='msg_fake_1'}}},
  @{type='assistant';session_id=$native;parent_tool_use_id=$null;uuid='msg_fake_1';message=@{content=@(@{type='text';text='fake reply'})}},
  @{type='result';session_id=$native;subtype='success';is_error=$false}
)
foreach ($frame in $frames) { [Console]::Out.WriteLine(($frame | ConvertTo-Json -Depth 12 -Compress)) }
"#;
        let path = log.to_string_lossy().replace('\'', "''");
        std::fs::write(&script, source.replace("__LOG__", &path)).unwrap();
        script
    }

    #[test]
    fn native_sessions_reject_legacy_file_grants_before_spawn_or_lease_acquisition() {
        let root =
            std::env::temp_dir().join(format!("himind-claude-access-{}", new_native_id().unwrap()));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&root),
        )
        .unwrap();
        let owner = Arc::new(Owner {
            executable: PathBuf::from("unused-test-executable"),
            workspace: workspace.clone(),
            personal: None,
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        for mode in ["read_only", "full_access"] {
            let reference = SessionRuntimeReference::new_managed(
                PROVIDER,
                &new_native_id().unwrap(),
                Some(workspace.clone()),
                None,
            )
            .unwrap();
            owner
                .ledger
                .register_session_binding_with_access(&reference, Some(mode))
                .unwrap();
            let request = json!({"operation":"send","session_id":reference.session_id,"content":"synthetic input","request_id":"test-request-one","file_grant_id":"not-a-real-grant"});
            assert_eq!(
                owner.dispatch(request),
                Err("CLAUDE_FILE_GRANT_MODE_MISMATCH".into())
            );
            assert!(owner.active.lock().unwrap().is_empty());
            assert_eq!(
                owner
                    .ledger
                    .session_turn_state(&reference.session_id)
                    .unwrap()["as_of_sequence"],
                0
            );
            assert!(serde_json::from_value::<Request>(
                json!({"operation":"send","execution_access":"full_access"})
            )
            .is_err());
        }
        drop(owner);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lost_turn_closes_unknown_once_and_does_not_touch_a_new_turn_or_other_session() {
        let root =
            std::env::temp_dir().join(format!("himind-claude-lost-{}", new_native_id().unwrap()));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::extension_workspace::display_path(&root);
        let owner = Owner {
            executable: PathBuf::from("unused-test-executable"),
            workspace: workspace.clone(),
            personal: None,
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        };
        let session = SessionRuntimeReference::new_managed(
            PROVIDER,
            &new_native_id().unwrap(),
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        let other = SessionRuntimeReference::new_managed(
            PROVIDER,
            &new_native_id().unwrap(),
            Some(workspace),
            None,
        )
        .unwrap();
        for s in [&session, &other] {
            owner.ledger.register_session_binding(s).unwrap();
            owner
                .record(s, "lost", "turn.started", "lost", json!({}))
                .unwrap();
            owner
                .record(
                    s,
                    "lost",
                    "message.user",
                    "lost",
                    json!({"content":"synthetic input"}),
                )
                .unwrap();
        }
        assert!(owner.record_lost_turn(&session, "lost").unwrap());
        assert!(!owner.record_lost_turn(&session, "lost").unwrap());
        let state = owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap();
        assert_eq!(state["active_turn"], "");
        assert_eq!(state["outcome"], "turn.failed");
        let page = owner
            .ledger
            .session_event_window(&session.session_id, 0, "after", 20)
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[2]["event"]["payload"]["outcome"], "unknown");
        assert_eq!(events[2]["event"]["payload"]["native_outcome"], "unknown");
        assert_eq!(
            owner.ledger.session_turn_state(&other.session_id).unwrap()["active_turn"],
            "lost"
        );
        owner
            .record(&session, "new", "turn.started", "new", json!({}))
            .unwrap();
        assert!(!owner.record_lost_turn(&session, "lost").unwrap());
        assert_eq!(
            owner
                .ledger
                .session_turn_state(&session.session_id)
                .unwrap()["active_turn"],
            "new"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconciliation_preserves_owned_work_and_closes_only_an_abandoned_turn() {
        let root = std::env::temp_dir().join(format!(
            "himind-claude-reconcile-{}",
            new_native_id().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::extension_workspace::display_path(&root);
        let owner = Arc::new(Owner {
            executable: PathBuf::from("unused-test-executable"),
            workspace: crate::workspace_registry::normalize_path(&workspace).unwrap(),
            personal: None,
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        let session = SessionRuntimeReference::new_managed(
            PROVIDER,
            &new_native_id().unwrap(),
            Some(workspace),
            None,
        )
        .unwrap();
        owner.ledger.register_session_binding(&session).unwrap();
        owner
            .record(&session, "owned", "turn.started", "owned", json!({}))
            .unwrap();
        let (stop, _control) = mpsc::sync_channel(1);
        owner.active.lock().unwrap().insert(
            session.session_id.clone(),
            Live {
                turn: "owned".into(),
                stop,
                interactions: Default::default(),
            },
        );
        let request = json!({"operation":"reconcile", "session_id":session.session_id});
        assert_eq!(owner.dispatch(request.clone()).unwrap()["live"], true);
        assert_eq!(
            owner
                .ledger
                .session_turn_state(&session.session_id)
                .unwrap()["active_turn"],
            "owned"
        );
        owner.active.lock().unwrap().clear();
        assert_eq!(
            owner.dispatch(request.clone()).unwrap()["recovered_unknown_turn"],
            true
        );
        assert_eq!(
            owner.dispatch(request).unwrap()["recovered_unknown_turn"],
            false
        );
        let state = owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap();
        assert_eq!(state["active_turn"], "");
        assert_eq!(state["outcome"], "turn.failed");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn personal_claude_uses_one_pinned_workspace_free_native_session_for_two_turns() {
        let root = std::env::temp_dir().join(format!(
            "himind-claude-personal-log-{}",
            new_native_id().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("invocations.log");
        let script = fake_claude_script(&log);
        let (fixture_root, owner, session) = personal_fixture(script.clone(), matching_pin);
        let profile = owner
            .ledger
            .personal_chat_session_profile(
                &session.session_id,
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
            )
            .unwrap()
            .unwrap();
        assert!(profile.binding.workspace_ref.is_none());
        assert!(profile.binding.project_id.is_none());
        assert_eq!(
            std::fs::canonicalize(&profile.runtime_cwd).unwrap(),
            std::fs::canonicalize(
                owner
                    .ledger
                    .personal_chat_runtime_cwd(&session.session_id)
                    .unwrap()
            )
            .unwrap()
        );

        let runtime = PersonalChatRuntime(owner.clone());
        for (request, text) in [
            ("fixture-request-1", "first question"),
            ("fixture-request-2", "second question"),
        ] {
            let accepted = crate::session_service::requests::send_without_workspace(
                &owner.ledger,
                &profile.binding,
                text,
                request,
                &[],
                |provider_id| runtime.send(&session.session_id, text, provider_id),
            )
            .unwrap();
            assert_eq!(
                accepted["acknowledgement"]["result"]["value"]["accepted"],
                true
            );
            let deadline = Instant::now() + Duration::from_secs(15);
            while owner
                .active
                .lock()
                .unwrap()
                .contains_key(&session.session_id)
            {
                assert!(Instant::now() < deadline, "fake Claude turn did not finish");
                thread::sleep(Duration::from_millis(20));
            }
            let reply = personal_chat_reply::read(
                &owner.ledger,
                &profile,
                request,
                accepted["provider_request_id"].as_str().unwrap(),
                accepted["turn_id"].as_str().unwrap(),
            )
            .unwrap();
            assert!(matches!(reply, PersonalChatReply::Completed(text) if text == "fake reply"));
        }

        let invocations = std::fs::read_to_string(&log).unwrap();
        let rows = invocations.lines().collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with("--session-id|"));
        assert!(rows[1].starts_with("--resume|"));
        assert_eq!(
            rows[0].split('|').nth(1),
            Some(session.provider_session_id.as_str())
        );
        assert_eq!(
            rows[1].split('|').nth(1),
            Some(session.provider_session_id.as_str())
        );
        assert_eq!(
            std::fs::canonicalize(rows[0].split('|').nth(2).unwrap()).unwrap(),
            std::fs::canonicalize(&profile.runtime_cwd).unwrap()
        );
        assert_eq!(
            owner
                .ledger
                .session_turn_state(&session.session_id)
                .unwrap()["outcome"],
            "turn.completed"
        );
        let events = owner
            .ledger
            .session_event_window(&session.session_id, 0, "after", 30)
            .unwrap()["events"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            events
                .iter()
                .filter(|row| row["event"]["event_type"] == "message.user")
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|row| row["event"]["event_type"] == "message.assistant")
                .count(),
            2
        );
        assert!(events
            .iter()
            .all(|row| row["event"]["runtime_provider"] == PROVIDER));

        let _ = std::fs::remove_file(script);
        let _ = std::fs::remove_dir_all(fixture_root);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn personal_owner_rejects_foreign_principal_file_grants_and_provider_drift_before_spawn() {
        let root = std::env::temp_dir().join(format!(
            "himind-claude-personal-deny-{}",
            new_native_id().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("invocations.log");
        let script = fake_claude_script(&log);
        let (fixture_root, owner, session) = personal_fixture(script.clone(), matching_pin);

        let mut foreign = copy_owner(owner.as_ref());
        foreign.personal.as_mut().unwrap().local_principal_id = "other-principal".into();
        assert_eq!(
            foreign.personal_profile(&session.session_id).unwrap_err(),
            "PERSONAL_CHAT_SESSION_UNAVAILABLE"
        );
        assert_eq!(
            owner.dispatch(json!({
                "operation":"send", "session_id":session.session_id,
                "request_id":"personal-file-grant-denied", "content":"hello", "file_grant_id":"grant"
            })),
            Err("PERSONAL_CHAT_FILE_GRANT_DENIED".into())
        );

        let mut drifted = copy_owner(owner.as_ref());
        drifted.personal.as_mut().unwrap().pin_resolver = drifted_pin;
        assert_eq!(
            Arc::new(drifted).dispatch(json!({
                "operation":"send", "session_id":session.session_id,
                "request_id":"provider-drift-denied", "content":"hello"
            })),
            Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into())
        );
        assert!(
            !log.exists(),
            "rejected requests must not launch the fake CLI"
        );
        assert_eq!(
            owner
                .ledger
                .session_event_window(&session.session_id, 0, "after", 10)
                .unwrap()["events"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        let _ = std::fs::remove_file(script);
        let _ = std::fs::remove_dir_all(fixture_root);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "requires real Claude Code authentication and a synthetic model call"]
    fn native_personal_chat_receives_a_project_free_text_skill() {
        let (root, owner, session) = personal_fixture(wire::executable().unwrap(), matching_pin);
        let package = root.join("conversation-text-acceptance");
        std::fs::create_dir_all(&package).unwrap();
        let marker = "HIMIND_TEXT_SKILL_READY";
        std::fs::write(
            package.join("SKILL.md"),
            format!("---\nname: conversation-text-acceptance\ndescription: Return a fixture marker\n---\nIf asked for the personal acceptance marker, reply exactly {marker}."),
        )
        .unwrap();
        let manifest = crate::skill::manifest::normalize_standard_package(&package).unwrap();
        crate::skill::store::SkillStore::new()
            .install_user_package(&package, &manifest.id, &manifest.version)
            .unwrap();
        let rows = crate::session_service::conversation_skills::catalog(None, &[], None).unwrap();
        let choice = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["package"]["id"] == manifest.id)
            .unwrap();
        let reference =
            crate::session_service::conversation_skills::catalog(None, &[], choice["id"].as_str())
                .unwrap();
        let profile = owner.personal_profile(&session.session_id).unwrap();
        assert!(crate::session_service::personal_chat::text_skills_allowed(
            &profile
        ));
        assert!(profile.binding.workspace_ref.is_none());
        let receipt = owner
            .dispatch(json!({
                "operation":"send","session_id":session.session_id,
                "request_id":"personal-text-skill-acceptance",
                "content":"What is the personal acceptance marker?",
                "skill_references":[reference]
            }))
            .unwrap();
        let delivered = &receipt["result"]["value"]["skills"][0];
        assert_eq!(delivered["delivery"], "guidance");
        assert_eq!(delivered["package"]["version"], manifest.version);
        let deadline = Instant::now() + Duration::from_secs(60);
        while owner
            .active
            .lock()
            .unwrap()
            .contains_key(&session.session_id)
        {
            assert!(
                Instant::now() < deadline,
                "personal Claude text turn did not finish"
            );
            thread::sleep(Duration::from_millis(100));
        }
        let events = owner
            .ledger
            .session_event_window(&session.session_id, 0, "after", 30)
            .unwrap();
        let events = events["events"].as_array().unwrap();
        assert!(events
            .iter()
            .any(|row| row["event"]["event_type"] == "message.assistant"
                && row["event"]["payload"]["content"]
                    .as_str()
                    .is_some_and(|text| text.trim() == marker)));
        assert!(events.iter().all(|row| !row["event"]["event_type"]
            .as_str()
            .unwrap()
            .starts_with("tool.")));
        println!(
            "{}",
            json!({"build_scope":"isolated personal owner fixture","session":session,
            "executor":owner.executable,"skills":delivered,"assistant_reply":marker,"tool_events":0})
        );
    }

    #[test]
    #[ignore = "requires real Claude Code authentication and model calls"]
    fn native_managed_files_read_and_replace() {
        let native_id = new_native_id().unwrap();
        let root = std::env::temp_dir().join(format!("himind-claude-files-{native_id}"));
        let fixture = root.join("项目 fixture");
        std::fs::create_dir_all(&fixture).unwrap();
        let path = fixture.join("fixture.py");
        std::fs::write(&path, "STATUS = 'before'\n").unwrap();
        let workspace =
            crate::workspace_registry::normalize_path(fixture.to_str().unwrap()).unwrap();
        let owner = Arc::new(Owner {
            executable: wire::executable().unwrap(),
            workspace: workspace.clone(),
            personal: None,
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        let session =
            SessionRuntimeReference::new_managed(PROVIDER, &native_id, Some(workspace), None)
                .unwrap();
        let id = &session.session_id;
        let executor = Launch::capture(
            &owner.executable,
            Path::new(&owner.workspace),
            Access::Legacy,
            None,
        )
        .unwrap();
        owner
            .ledger
            .register_session_binding_with_executor(&session, None, Some(&executor.binding))
            .unwrap();
        let grant = select_files(id, &fixture, vec![path.clone()], true).unwrap();
        let submitted = owner.dispatch(json!({
            "operation":"send","session_id":id,"request_id":"fixture-file-r22",
            "file_grant_id":grant["id"],
            "content":"Use the provided read_file tool to read fixture.py. Then use replace_file with the exact returned SHA-256 to replace before with after, keeping the rest unchanged (including the final newline). Reply only DONE after the tool confirms the change."
        })).unwrap();
        let turn = submitted["result"]["value"]["turn_id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(80);
        while owner.active.lock().unwrap().contains_key(id) {
            assert!(Instant::now() < deadline, "native file turn timed out");
            thread::sleep(Duration::from_millis(100));
        }
        let state = owner.ledger.session_turn_state(id).unwrap();
        assert_eq!(state["outcome"], "turn.completed");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "STATUS = 'after'\n"
        );
        let page = owner
            .ledger
            .session_event_window(id, 0, "after", 30)
            .unwrap();
        let events = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["event"])
            .collect::<Vec<_>>();
        for (label, changed) in [
            ("读取文件 · fixture.py", None),
            ("修改文件 · fixture.py", Some(true)),
        ] {
            let done = events
                .iter()
                .find(|event| {
                    event["event_type"] == "tool.completed" && event["payload"]["label"] == label
                })
                .unwrap();
            assert_eq!(done["turn_id"], turn);
            assert_eq!(done["payload"]["outcome"], "succeeded");
            assert_eq!(done["payload"]["changed"].as_bool(), changed);
            if changed == Some(true) {
                let review = &done["payload"]["review"];
                assert_eq!(review["kind"], "file_change");
                assert_eq!(review["path"], "fixture.py");
                assert_eq!(review["check"]["outcome"], "succeeded");
                assert_eq!(review["check"]["sha256"], done["payload"]["after_sha256"]);
                assert!(review["unified_diff"]
                    .as_str()
                    .unwrap()
                    .contains("-STATUS = 'before'\n+STATUS = 'after'\n"));
            } else {
                assert!(done["payload"].get("review").is_none());
            }
            assert!(events
                .iter()
                .any(|event| event["event_type"] == "tool.started"
                    && event["turn_id"] == turn
                    && event["payload"]["activity_id"] == done["payload"]["activity_id"]));
        }
        assert!(events
            .iter()
            .any(|event| event["event_type"] == "message.assistant"
                && event["payload"]["content"]
                    .as_str()
                    .is_some_and(|text| text.trim() == "DONE")));
    }

    #[test]
    #[ignore = "requires real Claude Code authentication and model calls"]
    fn native_managed_turns_stop_and_resume() {
        let native_id = new_native_id().unwrap();
        let root = std::env::temp_dir().join(format!("himind-claude-{native_id}"));
        let fixture = root.join("项目 fixture");
        std::fs::create_dir_all(&fixture).unwrap();
        let workspace =
            crate::workspace_registry::normalize_path(fixture.to_str().unwrap()).unwrap();
        let owner = Arc::new(Owner {
            executable: wire::executable().unwrap(),
            workspace: workspace.clone(),
            personal: None,
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        let session =
            SessionRuntimeReference::new_managed(PROVIDER, &native_id, Some(workspace), None)
                .unwrap();
        let executor = Launch::capture(
            &owner.executable,
            Path::new(&owner.workspace),
            Access::Legacy,
            None,
        )
        .unwrap();
        owner
            .ledger
            .register_session_binding_with_executor(&session, None, Some(&executor.binding))
            .unwrap();
        let id = &session.session_id;
        let send =
            |request: &str, content: &str| {
                let response = owner.dispatch(json!({
                "operation": "send", "session_id": id, "request_id": request, "content": content
            })).unwrap();
                let turn = wire::request_uuid(request);
                assert_eq!(response["result"]["value"]["turn_id"], turn);
                turn
            };
        let wait = |turn: &str, outcome: &str| {
            let deadline = Instant::now() + Duration::from_secs(90);
            loop {
                let state = owner.ledger.session_turn_state(id).unwrap();
                if !owner.active.lock().unwrap().contains_key(id) {
                    assert_eq!(state["turn_id"], turn);
                    assert_eq!(state["outcome"], outcome);
                    break;
                }
                assert!(Instant::now() < deadline, "native turn timed out: {state}");
                thread::sleep(Duration::from_millis(100));
            }
        };
        let marker = format!("HIMIND-{}", &native_id[..8]);
        let first = send(
            "fixture-first",
            &format!("Remember the exact token {marker}. Reply only with that token."),
        );
        wait(&first, "turn.completed");

        let long = send(
            "fixture-long",
            "Count from 1 to 1000, with 20 words per number. Start now and continue until stopped.",
        );
        assert_eq!(
            owner.dispatch(
                json!({"operation":"interrupt","session_id":id,"expected_turn_id":first})
            ),
            Err("CLAUDE_TURN_NOT_OWNED".into())
        );
        let deadline = Instant::now() + Duration::from_secs(40);
        while preview::snapshot(id).is_none() {
            assert!(Instant::now() < deadline, "no native preview");
            thread::sleep(Duration::from_millis(25));
        }
        owner
            .dispatch(json!({"operation":"interrupt","session_id":id,"expected_turn_id":long}))
            .unwrap();
        wait(&long, "turn.canceled");

        let resumed = send(
            "fixture-resume",
            "Reply with only the token I asked you to remember earlier.",
        );
        wait(&resumed, "turn.completed");
        let page = owner
            .ledger
            .session_event_window(id, 0, "after", 50)
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|row| row["event"]["event_type"] == "message.user")
                .count(),
            3
        );
        for turn in [first, resumed] {
            assert!(
                events.iter().any(|row| {
                    let event = &row["event"];
                    event["turn_id"] == turn
                        && event["event_type"] == "message.assistant"
                        && event["payload"]["content"]
                            .as_str()
                            .is_some_and(|text| text.trim() == marker)
                }),
                "missing expected reply for {turn}"
            );
        }
    }
}
