//! Configuration compatibility is granted by live, pinned probes, never JSON.
use crate::runtime::codex_candidate::{self as candidate, ConfigMode, ProbedConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

const REJECTED: &str = "CODEX_PROPOSAL_CONFIG_QUALIFICATION_REJECTED";

/// Stored identity is compared with a new attestation on recovery. It cannot
/// create a Verified value and contains no user configuration or credentials.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    native_version: String,
    executable_sha256: String,
    mode: ConfigMode,
}

impl Identity {
    /// Diagnostic only: no configuration value leaves this comparison.
    pub(super) fn log_recovery_mismatch(&self, expected: &Self) {
        let message = if self.native_version != expected.native_version {
            "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=config_qualification reason=native_version"
        } else if self.executable_sha256 != expected.executable_sha256 {
            "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=config_qualification reason=executable_identity"
        } else if matches!(
            (&self.mode, &expected.mode),
            (
                ConfigMode::LegacyUserKeysVerified { .. },
                ConfigMode::LegacyUserKeysVerified { .. }
            )
        ) {
            "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=config_qualification reason=legacy_user_revision"
        } else {
            "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=config_qualification reason=validation_mode"
        };
        crate::approval::append_event_log("warn", message);
    }
}

#[derive(Clone)]
pub(super) struct Verified {
    identity: Identity,
}

impl Verified {
    #[cfg(test)]
    pub(super) fn test_strict(version: &str, executable_sha256: &str) -> Self {
        Self {
            identity: Identity {
                native_version: version.to_owned(),
                executable_sha256: executable_sha256.to_owned(),
                mode: ConfigMode::Strict,
            },
        }
    }

    #[cfg(test)]
    pub(super) fn test_legacy(user_revision: &str) -> Self {
        Self {
            identity: Identity {
                native_version: candidate::LEGACY_NATIVE_VERSION.into(),
                executable_sha256: candidate::LEGACY_NATIVE_SHA256.into(),
                mode: ConfigMode::LegacyUserKeysVerified {
                    user_revision: user_revision.into(),
                },
            },
        }
    }

    pub(super) fn attest(
        probes: &[&ProbedConfig],
        version: &str,
        executable_sha256: &str,
    ) -> Result<Self, &'static str> {
        if version.is_empty()
            || executable_sha256.len() != 64
            || !executable_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(REJECTED);
        }
        let mode = candidate::select_config_mode(probes, version, executable_sha256)
            .map_err(|_| REJECTED)?;
        for probe in probes {
            candidate::verify_probe_policy(probe, std::path::Path::new(""))
                .map_err(|_| REJECTED)?;
            super::policy::verify_skill_probe(probe).map_err(|_| REJECTED)?;
        }
        Ok(Self {
            identity: Identity {
                native_version: version.trim().to_owned(),
                executable_sha256: executable_sha256.to_owned(),
                mode,
            },
        })
    }

    pub(super) fn identity(&self) -> &Identity {
        &self.identity
    }

    pub(super) fn matches_source(&self, version: &str, executable_sha256: &str) -> bool {
        self.identity.native_version == version.trim()
            && self.identity.executable_sha256 == executable_sha256
    }

    pub(super) fn verify_origins(&self, value: &Value) -> Result<(), &'static str> {
        let origins = serde_json::from_value(value.clone()).map_err(|_| REJECTED)?;
        candidate::validate_config_origins(&self.identity.mode, &origins).map_err(|_| REJECTED)
    }
}

/// One state per actual transport, shared across every config/read and send.
/// Invalid or repeated notices poison the transport; text cannot grant a mode.
/// The pinned legacy server emits its one startup notice on two channels.
pub(super) struct Notices {
    mode: ConfigMode,
    legacy_seen: AtomicBool,
    startup_echo: Mutex<StartupEcho>,
    failed: AtomicBool,
    metadata_frames: AtomicUsize,
}

#[derive(Default)]
struct StartupEcho {
    summary_sha256: Option<[u8; 32]>,
    thread: Option<EchoThread>,
}

enum EchoThread {
    Starting { pending_id: Option<String> },
    Bound { id: String, seen: bool },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartupEchoParams {
    thread_id: String,
    message: String,
}

impl Notices {
    pub(super) fn new(qualification: Option<&Verified>) -> Self {
        Self {
            mode: qualification
                .map(|value| value.identity.mode.clone())
                .unwrap_or(ConfigMode::Strict),
            legacy_seen: AtomicBool::new(false),
            startup_echo: Mutex::new(StartupEcho::default()),
            failed: AtomicBool::new(false),
            metadata_frames: AtomicUsize::new(0),
        }
    }

    pub(super) fn check(&self) -> Result<(), &'static str> {
        if self.failed.load(Ordering::SeqCst) {
            Err(REJECTED)
        } else {
            Ok(())
        }
    }

    /// Only the first-delivery transport may expect the pinned server's echo.
    /// Readback transports never call this and continue rejecting generic warnings.
    pub(super) fn begin_thread_start(&self) -> Result<(), &'static str> {
        self.check()?;
        self.transition(|| {
            let mut echo = self.startup_echo.lock().map_err(|_| REJECTED)?;
            if echo.thread.is_some() {
                return Err(REJECTED);
            }
            echo.thread = Some(EchoThread::Starting { pending_id: None });
            Ok(())
        })
    }

    /// An echo can race the response; bind its pending ID before any send.
    pub(super) fn bind_started_thread(&self, id: &str) -> Result<(), &'static str> {
        self.check()?;
        self.transition(|| {
            if !super::super::bounded_id(id) {
                return Err(REJECTED);
            }
            let mut echo = self.startup_echo.lock().map_err(|_| REJECTED)?;
            let Some(EchoThread::Starting { pending_id }) = echo.thread.as_ref() else {
                return Err(REJECTED);
            };
            if pending_id.as_deref().is_some_and(|pending| pending != id) {
                return Err(REJECTED);
            }
            echo.thread = Some(EchoThread::Bound {
                id: id.to_owned(),
                seen: pending_id.is_some(),
            });
            Ok(())
        })
    }

    fn transition<T>(
        &self,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let result = operation();
        if result.is_err() {
            self.failed.store(true, Ordering::SeqCst);
        }
        result
    }

    /// true means consumed metadata; false means an ordinary thread event.
    pub(super) fn observe(&self, event: &Value) -> Result<bool, &'static str> {
        self.check()?;
        self.transition(|| {
            let consumed = self.accept(event)?;
            if consumed && self.metadata_frames.fetch_add(1, Ordering::SeqCst) >= super::MAX_PENDING
            {
                return Err(REJECTED);
            }
            Ok(consumed)
        })
    }

    fn accept(&self, event: &Value) -> Result<bool, &'static str> {
        if event.get("id").is_some()
            || event.get("result").is_some()
            || event.get("error").is_some()
        {
            return Err(REJECTED);
        }
        match event["method"].as_str() {
            Some("warning") => {
                if !matches!(self.mode, ConfigMode::LegacyUserKeysVerified { .. }) {
                    return Err(REJECTED);
                }
                let params = serde_json::from_value::<StartupEchoParams>(event["params"].clone())
                    .map_err(|_| REJECTED)?;
                if !super::super::bounded_id(&params.thread_id) {
                    return Err(REJECTED);
                }
                let digest: [u8; 32] = Sha256::digest(params.message.as_bytes()).into();
                let mut echo = self.startup_echo.lock().map_err(|_| REJECTED)?;
                if echo.summary_sha256 != Some(digest) {
                    return Err(REJECTED);
                }
                match echo.thread.as_mut() {
                    Some(EchoThread::Starting { pending_id }) if pending_id.is_none() => {
                        *pending_id = Some(params.thread_id);
                    }
                    Some(EchoThread::Bound { id, seen }) if *id == params.thread_id && !*seen => {
                        *seen = true;
                    }
                    _ => return Err(REJECTED),
                }
                Ok(true)
            }
            Some("deprecationNotice") => Err(REJECTED),
            Some("remoteControl/status/changed") => Ok(true),
            Some("configWarning") => {
                if !matches!(self.mode, ConfigMode::LegacyUserKeysVerified { .. }) {
                    return Err(REJECTED);
                }
                let params =
                    serde_json::from_value::<candidate::WarningParams>(event["params"].clone())
                        .map_err(|_| REJECTED)?;
                candidate::legacy_warning_paths(&params).map_err(|_| REJECTED)?;
                if self.legacy_seen.swap(true, Ordering::SeqCst) {
                    return Err(REJECTED);
                }
                let digest: [u8; 32] =
                    Sha256::digest(params.summary.as_deref().ok_or(REJECTED)?.as_bytes()).into();
                self.startup_echo
                    .lock()
                    .map_err(|_| REJECTED)?
                    .summary_sha256 = Some(digest);
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(REJECTED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn legacy() -> Verified {
        // Unit-only construction tests notice rules; production cannot mint
        // this qualification without three independent pinned native probes.
        Verified {
            identity: Identity {
                native_version: candidate::LEGACY_NATIVE_VERSION.into(),
                executable_sha256: candidate::LEGACY_NATIVE_SHA256.into(),
                mode: ConfigMode::LegacyUserKeysVerified {
                    user_revision: format!("sha256:{}", "a".repeat(64)),
                },
            },
        }
    }

    fn warning() -> Value {
        json!({"method":"configWarning","params":{"summary":format!("{}\n  user (fixture): `disable_response_storage` is ignored.\n  user (fixture): `preferred_auth_method` is ignored.",candidate::LEGACY_WARNING_HEADER),"details":null}})
    }

    fn echo(id: &str) -> Value {
        json!({"method":"warning","params":{"threadId":id,"message":warning()["params"]["summary"]}})
    }

    fn legacy_notices() -> Notices {
        let notices = Notices::new(Some(&legacy()));
        assert_eq!(notices.observe(&warning()), Ok(true));
        notices
    }

    #[test]
    fn legacy_startup_echo_accepts_one_exact_own_thread_before_or_after_response() {
        for before_response in [true, false] {
            let notices = legacy_notices();
            notices.begin_thread_start().unwrap();
            if before_response {
                assert_eq!(notices.observe(&echo("own-thread")), Ok(true));
            }
            notices.bind_started_thread("own-thread").unwrap();
            if !before_response {
                assert_eq!(notices.observe(&echo("own-thread")), Ok(true));
            }
            notices.check().unwrap();
            assert!(notices.observe(&echo("own-thread")).is_err());
            assert!(notices.check().is_err());
        }
        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        notices.bind_started_thread("own-thread").unwrap();
        notices.observe(&echo("own-thread")).unwrap();
        assert!(notices.observe(&warning()).is_err());
        assert!(notices.check().is_err());
    }

    #[test]
    fn legacy_startup_echo_cannot_enable_strict_probe_or_readback_compatibility() {
        let strict = Notices::new(None);
        strict.begin_thread_start().unwrap();
        strict.bind_started_thread("own-thread").unwrap();
        assert!(strict.observe(&echo("own-thread")).is_err());
        assert!(strict.check().is_err());

        // A valid origin probe need not produce a startup notice. That path
        // can start, but cannot accept an echo without its own configWarning.
        let silent = Notices::new(Some(&legacy()));
        silent.begin_thread_start().unwrap();
        silent.bind_started_thread("own-thread").unwrap();
        assert!(silent.observe(&echo("own-thread")).is_err());
        assert!(silent.check().is_err());

        // A readback/probe never opens a thread-start window, even after the
        // exact qualified configWarning has been accepted on its transport.
        let readback = legacy_notices();
        assert!(readback.observe(&echo("own-thread")).is_err());
        assert!(readback.check().is_err());
    }

    #[test]
    fn legacy_startup_echo_rejects_unknown_schema_and_never_recovers() {
        let valid = echo("own-thread");
        let mut invalid = vec![
            json!({"method":"warning","params":null}),
            json!({"method":"warning","params":{"threadId":"own-thread"}}),
            json!({"method":"warning","params":{"message":warning()["params"]["summary"]}}),
        ];
        for (key, value) in [
            ("threadId", Value::Null),
            ("threadId", json!("")),
            ("threadId", json!("x".repeat(4096))),
            ("message", Value::Null),
            ("message", json!("unknown startup warning")),
            ("turnId", Value::Null),
            ("details", Value::Null),
            ("summary", Value::Null),
            ("extra", json!(true)),
        ] {
            let mut event = valid.clone();
            event["params"][key] = value;
            invalid.push(event);
        }
        for key in ["id", "result", "error"] {
            let mut event = valid.clone();
            event[key] = Value::Null;
            invalid.push(event);
        }
        for event in invalid {
            let notices = legacy_notices();
            notices.begin_thread_start().unwrap();
            assert!(notices.observe(&event).is_err());
            assert!(notices.check().is_err());
            assert!(notices.observe(&valid).is_err());
            assert!(notices.bind_started_thread("own-thread").is_err());
        }
    }

    #[test]
    fn legacy_startup_echo_requires_identical_accepted_summary_bytes() {
        for message in [
            warning()["params"]["summary"]
                .as_str()
                .unwrap()
                .replace("fixture", "different-source"),
            format!("{}\n", warning()["params"]["summary"].as_str().unwrap()),
            candidate::LEGACY_WARNING_HEADER.to_owned(),
        ] {
            let notices = legacy_notices();
            notices.begin_thread_start().unwrap();
            let mut event = echo("own-thread");
            event["params"]["message"] = json!(message);
            assert!(notices.observe(&event).is_err());
            assert!(notices.check().is_err());
        }
    }

    #[test]
    fn legacy_startup_echo_requires_pending_and_bound_thread_identity() {
        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        notices.observe(&echo("other-thread")).unwrap();
        assert!(notices.bind_started_thread("own-thread").is_err());
        assert!(notices.check().is_err());

        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        notices.bind_started_thread("own-thread").unwrap();
        assert!(notices.observe(&echo("other-thread")).is_err());
        assert!(notices.check().is_err());

        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        notices.observe(&echo("own-thread")).unwrap();
        assert!(notices.observe(&echo("own-thread")).is_err());
        assert!(notices.check().is_err());
    }

    #[test]
    fn legacy_startup_window_is_one_use_and_requires_a_response() {
        let notices = legacy_notices();
        assert!(notices.bind_started_thread("own-thread").is_err());
        assert!(notices.check().is_err());

        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        assert!(notices.begin_thread_start().is_err());
        assert!(notices.check().is_err());

        let notices = legacy_notices();
        notices.begin_thread_start().unwrap();
        notices.bind_started_thread("own-thread").unwrap();
        assert!(notices.bind_started_thread("own-thread").is_err());
        assert!(notices.check().is_err());
    }

    #[test]
    fn strict_and_generic_notices_fail_closed_and_stay_poisoned() {
        for notice in [
            warning(),
            json!({"method":"warning","params":{}}),
            json!({"method":"deprecationNotice","params":{}}),
        ] {
            let strict = Notices::new(None);
            assert!(strict.observe(&notice).is_err());
            assert!(strict.check().is_err());
            assert!(strict
                .observe(&json!({"method":"remoteControl/status/changed"}))
                .is_err());
        }
    }

    #[test]
    fn verified_legacy_accepts_only_one_exact_notice_without_resetting() {
        let q = legacy();
        let notices = Notices::new(Some(&q));
        assert_eq!(
            notices.observe(&json!({"method":"thread/started"})),
            Ok(false)
        );
        assert_eq!(notices.observe(&warning()), Ok(true));
        notices.check().unwrap();
        assert!(notices.observe(&warning()).is_err());
        assert!(notices.check().is_err());
        for key in ["id", "result", "error"] {
            let mut event = warning();
            event[key] = Value::Null;
            assert!(Notices::new(Some(&q)).observe(&event).is_err());
        }
        for field in ["details", "extra"] {
            let mut event = warning();
            event["params"][field] = json!("unexpected");
            assert!(Notices::new(Some(&q)).observe(&event).is_err());
        }
        for method in ["warning", "deprecationNotice"] {
            assert!(Notices::new(Some(&q))
                .observe(&json!({"method":method}))
                .is_err());
        }
    }

    #[test]
    fn qualification_identity_and_origins_cannot_drift() {
        let q = legacy();
        assert!(q.matches_source(
            candidate::LEGACY_NATIVE_VERSION,
            candidate::LEGACY_NATIVE_SHA256
        ));
        assert!(!q.matches_source("other", candidate::LEGACY_NATIVE_SHA256));
        let mut origins = json!({});
        for key in candidate::LEGACY_KEYS {
            origins[key] =
                json!({"name":{"type":"user"},"version":format!("sha256:{}","a".repeat(64))});
        }
        q.verify_origins(&origins).unwrap();
        origins[candidate::LEGACY_KEYS[0]]["version"] = json!(format!("sha256:{}", "b".repeat(64)));
        assert!(q.verify_origins(&origins).is_err());
        let mut identity = serde_json::to_value(q.identity()).unwrap();
        identity["extra"] = json!(true);
        assert!(serde_json::from_value::<Identity>(identity).is_err());
    }

    #[test]
    fn normalized_metadata_is_bounded_across_config_reads() {
        let notices = Notices::new(None);
        let event = json!({"method":"remoteControl/status/changed","params":{}});
        for _ in 0..super::super::MAX_PENDING {
            assert_eq!(notices.observe(&event), Ok(true));
        }
        assert!(notices.observe(&event).is_err());
        assert!(notices.check().is_err());
    }
}
