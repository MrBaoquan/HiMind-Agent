//! One authenticated receive step for an owner-verified personal Weixin route.

use std::fmt;

use super::contracts::{ChannelInstance, ChannelRealm};
use super::credentials::{ChannelSecretStore, SecretPurpose};
use super::local_identity::LocalChannelIdentity;
use super::providers::weixin::{UpdateBatch, WeixinError, WeixinToken};
use super::weixin_intake::{WeixinIntake, WeixinIntakeError};
use crate::store::local_runs::channel_records::{ChannelBatchResult, ChannelReceiverLease};
use crate::store::local_runs::weixin_provisioning::WeixinActiveRoute;
use crate::store::local_runs::LocalRunLedger;

const LONG_POLL_MS: u32 = 60_000;
const ACTIVE_POLL_MS: u32 = 1_000;
// get_updates adds five seconds to the wire timeout. Keep two seconds beyond
// that deadline for the local handoff and require a full extra second because
// the stored lease and the clock are in whole seconds.
const MIN_WIRE_LEASE_SECONDS: i64 = 68;

#[derive(Debug)]
pub(crate) enum WeixinReceiveError {
    RouteUnavailable,
    InstanceUnavailable,
    LeaseUnavailable,
    LeaseTooShort,
    AccountUnavailable,
    AuthorizationExpired,
    ClockRegression,
    Transport(WeixinError),
    Intake(WeixinIntakeError),
}

impl fmt::Display for WeixinReceiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RouteUnavailable => f.write_str("WEIXIN_RECEIVE_ROUTE_UNAVAILABLE"),
            Self::InstanceUnavailable => f.write_str("WEIXIN_RECEIVE_INSTANCE_UNAVAILABLE"),
            Self::LeaseUnavailable => f.write_str("WEIXIN_RECEIVE_LEASE_UNAVAILABLE"),
            Self::LeaseTooShort => f.write_str("WEIXIN_RECEIVE_LEASE_TOO_SHORT"),
            Self::AccountUnavailable => f.write_str("WEIXIN_RECEIVE_ACCOUNT_UNAVAILABLE"),
            Self::AuthorizationExpired => f.write_str("WEIXIN_RECEIVE_AUTHORIZATION_EXPIRED"),
            Self::ClockRegression => f.write_str("WEIXIN_RECEIVE_CLOCK_REGRESSION"),
            Self::Transport(error) => fmt::Display::fmt(error, f),
            Self::Intake(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for WeixinReceiveError {}

pub(crate) struct WeixinReceiver<'a> {
    ledger: &'a LocalRunLedger,
    secrets: &'a ChannelSecretStore,
}

impl<'a> WeixinReceiver<'a> {
    pub(crate) fn new(ledger: &'a LocalRunLedger, secrets: &'a ChannelSecretStore) -> Self {
        Self { ledger, secrets }
    }

    /// The caller owns the lease and serializes its renewal, receive, and release.
    /// This synchronous step uses the same snapshot from cursor load to commit.
    /// Surprise renewal invalidates the snapshot even when the fence is unchanged.
    pub(crate) fn poll_once(
        &self,
        identity: &LocalChannelIdentity,
        lease: &ChannelReceiverLease,
        now: impl FnMut() -> i64,
        pending_work: bool,
        receive: impl FnOnce(WeixinToken, &str, u32) -> Result<Option<UpdateBatch>, WeixinError>,
    ) -> Result<Option<ChannelBatchResult>, WeixinReceiveError> {
        self.poll_with(identity, lease, now, Ok, |token, cursor, timeout| {
            receive(
                token,
                cursor,
                if pending_work {
                    ACTIVE_POLL_MS
                } else {
                    timeout
                },
            )
        })
    }

    fn poll_with<T>(
        &self,
        identity: &LocalChannelIdentity,
        lease: &ChannelReceiverLease,
        mut now: impl FnMut() -> i64,
        prepare: impl FnOnce(WeixinToken) -> Result<T, WeixinError>,
        receive: impl FnOnce(T, &str, u32) -> Result<Option<UpdateBatch>, WeixinError>,
    ) -> Result<Option<ChannelBatchResult>, WeixinReceiveError> {
        let mut observed_at = 0;
        let mut sample_clock = || {
            let current = now();
            if current < observed_at {
                return Err(WeixinReceiveError::ClockRegression);
            }
            observed_at = current;
            Ok(current)
        };

        let started_at = sample_clock()?;
        self.require_lease(lease, started_at)?;
        require_wire_budget(lease, started_at)?;
        let route = self.load_route(identity, lease)?;
        let instance = self.load_instance(identity, lease)?;
        let intake = WeixinIntake::new(self.ledger, self.secrets);
        let cursor = intake
            .load_cursor(&instance)
            .map_err(WeixinReceiveError::Intake)?;
        let token = self.resolve_token(&instance)?;
        let transport = prepare(token).map_err(WeixinReceiveError::Transport)?;

        self.require_route(identity, lease, &route)?;
        self.require_lease(lease, sample_clock()?)?;
        require_wire_budget(lease, sample_clock()?)?;
        let result = match receive(transport, cursor.transport_value(), LONG_POLL_MS) {
            // The request was canceled before yielding a batch. Leave both the
            // durable cursor and inbox alone so the next worker can resume.
            Ok(None) => return Ok(None),
            Ok(Some(batch)) => Ok(batch),
            Err(error) => Err(error),
        };

        // Both checks use the original snapshot. Never refresh it against a
        // late response, even when renewal preserved the receiver's owner/fence.
        self.require_lease(lease, sample_clock()?)?;
        self.require_route(identity, lease, &route)?;
        self.require_lease(lease, sample_clock()?)?;
        let batch = match result {
            Err(error) if error.requires_reconnect_after_getupdates() => {
                self.secrets
                    .revoke_account_token(&instance)
                    .map_err(|_| WeixinReceiveError::AccountUnavailable)?;
                return Err(WeixinReceiveError::AuthorizationExpired);
            }
            Err(error) => return Err(WeixinReceiveError::Transport(error)),
            Ok(batch) => batch,
        };
        let mut clock_regressed = false;
        let committed =
            intake.commit_active_batch(&instance, lease, &cursor, &route, batch, || {
                sample_clock().unwrap_or_else(|_| {
                    clock_regressed = true;
                    // The intake ledger rejects a negative sample before writing.
                    -1
                })
            });
        if clock_regressed {
            return Err(WeixinReceiveError::ClockRegression);
        }
        committed.map_err(WeixinReceiveError::Intake)
    }

    fn load_route(
        &self,
        identity: &LocalChannelIdentity,
        lease: &ChannelReceiverLease,
    ) -> Result<WeixinActiveRoute, WeixinReceiveError> {
        self.ledger
            .weixin_active_route(
                &lease.instance_id,
                &identity.installation_id,
                &identity.local_principal_id,
                lease.generation,
                self.secrets,
            )
            .map_err(|_| WeixinReceiveError::RouteUnavailable)?
            .ok_or(WeixinReceiveError::RouteUnavailable)
    }

    fn require_route(
        &self,
        identity: &LocalChannelIdentity,
        lease: &ChannelReceiverLease,
        expected: &WeixinActiveRoute,
    ) -> Result<(), WeixinReceiveError> {
        let route = self.load_route(identity, lease)?;
        if route.activation != expected.activation || route.endpoint != expected.endpoint {
            return Err(WeixinReceiveError::RouteUnavailable);
        }
        Ok(())
    }

    fn load_instance(
        &self,
        identity: &LocalChannelIdentity,
        lease: &ChannelReceiverLease,
    ) -> Result<ChannelInstance, WeixinReceiveError> {
        self.ledger
            .channel_instance(&lease.instance_id)
            .map_err(|_| WeixinReceiveError::InstanceUnavailable)?
            .filter(|instance| {
                instance.enabled
                    && instance.realm == ChannelRealm::Personal
                    && instance.installation_id == identity.installation_id
                    && instance.provider_id == "weixin"
                    && instance.provider_id == lease.provider_id
                    && instance.external_account_id == lease.external_account_id
                    && instance.generation == lease.generation
            })
            .ok_or(WeixinReceiveError::InstanceUnavailable)
    }

    fn require_lease(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> Result<(), WeixinReceiveError> {
        self.ledger
            .validate_channel_receiver(lease, now)
            .map_err(|_| WeixinReceiveError::LeaseUnavailable)
    }

    fn resolve_token(&self, instance: &ChannelInstance) -> Result<WeixinToken, WeixinReceiveError> {
        let handle = instance
            .credential_handle
            .as_deref()
            .ok_or(WeixinReceiveError::AccountUnavailable)?;
        let value = self
            .secrets
            .resolve(instance, &SecretPurpose::AccountToken, handle)
            .map_err(|_| WeixinReceiveError::AccountUnavailable)?;
        WeixinToken::new(value.expose_secret().to_owned())
            .map_err(|_| WeixinReceiveError::AccountUnavailable)
    }
}

fn require_wire_budget(lease: &ChannelReceiverLease, now: i64) -> Result<(), WeixinReceiveError> {
    if lease.expires_at.saturating_sub(now) < MIN_WIRE_LEASE_SECONDS {
        return Err(WeixinReceiveError::LeaseTooShort);
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use super::*;
    use crate::channels::providers::weixin::{WeixinContextToken, WeixinItem, WeixinMessage};
    use crate::channels::weixin_self_proof::WeixinSelfProof;
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;

    const TOKEN: &str = "fixture-account-credential";
    const INSTANCE: &str = "weixin-receive-test";
    const ACCOUNT: &str = "bot@fixture";
    const SENDER: &str = "sender@fixture";
    const SESSION: &str = "managed:10000000-0000-4000-8000-000000000001";

    struct Fixture {
        dir: PathBuf,
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
        identity: LocalChannelIdentity,
        lease: ChannelReceiverLease,
    }

    impl Fixture {
        fn new(ttl: i64) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "himind-weixin-receive-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&dir).unwrap();
            let ledger = LocalRunLedger::new(dir.join("ledger.sqlite3"));
            let secrets = ChannelSecretStore::at(dir.join("secrets.json"));
            let identity = LocalChannelIdentity {
                installation_id: "fixture-installation".into(),
                local_principal_id: "fixture-owner".into(),
            };
            let mut instance = ChannelInstance {
                instance_id: INSTANCE.into(),
                installation_id: identity.installation_id.clone(),
                provider_id: "weixin".into(),
                external_account_id: ACCOUNT.into(),
                realm: ChannelRealm::Personal,
                enabled: false,
                generation: 1,
                credential_handle: None,
            };
            instance.credential_handle = Some(
                secrets
                    .put(&instance, &SecretPurpose::AccountToken, None, TOKEN)
                    .unwrap()
                    .handle,
            );
            let staged = ledger
                .stage_weixin_provisioning(
                    &instance,
                    &identity.local_principal_id,
                    SENDER,
                    &secrets,
                )
                .unwrap();
            let mut proof = WeixinSelfProof::begin(&instance, SENDER).unwrap();
            let proof_batch = UpdateBatch {
                messages: vec![message("verified-event", proof.display_text().unwrap())],
                next_cursor: None,
                long_poll_timeout_ms: LONG_POLL_MS,
            };
            let verified = proof.verify_authenticated_batch(&proof_batch).unwrap();
            let verified = ledger
                .verify_weixin_provisioning(
                    INSTANCE,
                    &identity.installation_id,
                    &identity.local_principal_id,
                    staged.revision,
                    &verified,
                )
                .unwrap();

            let intent = PersonalChatCreateIntent {
                managed_session_id: SESSION.into(),
                installation_id: identity.installation_id.clone(),
                local_principal_id: identity.local_principal_id.clone(),
                policy_version: 1,
                policy_sha256: "c".repeat(64),
                create_binding:
                    crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
            };
            ledger
                .reserve_personal_chat_session_create("fixture-create", &intent)
                .unwrap();
            ledger
                .mark_personal_chat_native_created(
                    "fixture-create",
                    &identity.installation_id,
                    &identity.local_principal_id,
                    "fixture-native-session",
                )
                .unwrap();
            ledger
                .finish_personal_chat_session_create(
                    "fixture-create",
                    &identity.installation_id,
                    &identity.local_principal_id,
                )
                .unwrap();
            let active = ledger
                .activate_weixin_provisioning(
                    INSTANCE,
                    &identity.installation_id,
                    &identity.local_principal_id,
                    verified.revision,
                    SESSION,
                    30,
                    &secrets,
                )
                .unwrap();
            let lease = ledger
                .acquire_channel_receiver(INSTANCE, active.generation, "fixture-worker", 100, ttl)
                .unwrap();
            Self {
                dir,
                ledger,
                secrets,
                identity,
                lease,
            }
        }

        fn receiver(&self) -> WeixinReceiver<'_> {
            WeixinReceiver::new(&self.ledger, &self.secrets)
        }

        fn assert_not_committed(&self) {
            assert!(self.ledger.channel_cursor(INSTANCE).unwrap().is_none());
            assert!(self
                .ledger
                .channel_inbox_record(INSTANCE, "chat-event")
                .unwrap()
                .is_none());
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn message(id: &str, text: &str) -> WeixinMessage {
        WeixinMessage {
            message_id: id.into(),
            sequence: None,
            from_user_id: SENDER.into(),
            to_user_id: Some(ACCOUNT.into()),
            session_id: None,
            create_time_ms: None,
            message_type: 1,
            items: vec![WeixinItem {
                item_type: 1,
                text: Some(text.into()),
            }],
            context_token: Some(WeixinContextToken::new("fixture-reply-context".into()).unwrap()),
        }
    }

    fn batch() -> UpdateBatch {
        UpdateBatch {
            next_cursor: Some("fixture-next-cursor".into()),
            long_poll_timeout_ms: LONG_POLL_MS,
            messages: vec![message("chat-event", "Hi from the verified owner")],
        }
    }

    #[test]
    fn exact_owner_one_poll_atomically_advances_cursor_and_resumes_it() {
        let f = Fixture::new(90);
        let result = f
            .receiver()
            .poll_with(
                &f.identity,
                &f.lease,
                || 100,
                Ok,
                |token, cursor, timeout| {
                    assert_eq!(token.expose_secret(), TOKEN);
                    assert!(cursor.is_empty());
                    assert_eq!(timeout, LONG_POLL_MS);
                    Ok(Some(batch()))
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!((result.inserted, result.replayed), (1, 0));
        assert_eq!(
            f.ledger.channel_cursor(INSTANCE).unwrap(),
            Some(result.cursor)
        );
        assert!(f
            .ledger
            .channel_inbox_record(INSTANCE, "chat-event")
            .unwrap()
            .is_some());

        let next = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || 101,
            Ok,
            |_, cursor, _| {
                assert_eq!(cursor, "fixture-next-cursor");
                Ok(Some(UpdateBatch {
                    next_cursor: None,
                    long_poll_timeout_ms: LONG_POLL_MS,
                    messages: Vec::new(),
                }))
            },
        );
        assert!(next.unwrap().is_none());
    }

    #[test]
    fn canceled_poll_preserves_cursor_and_only_worker_release_allows_takeover() {
        let f = Fixture::new(90);
        let canceled = f.receiver().poll_once(
            &f.identity,
            &f.lease,
            || 100,
            false,
            |_, cursor, timeout| {
                assert!(cursor.is_empty());
                assert_eq!(timeout, LONG_POLL_MS);
                Ok(None)
            },
        );
        assert!(canceled.unwrap().is_none());
        f.assert_not_committed();
        assert!(f
            .ledger
            .acquire_channel_receiver(INSTANCE, f.lease.generation, "successor", 101, 90)
            .is_err());
        assert!(f.ledger.release_channel_receiver(&f.lease, 101).unwrap());

        let successor = f
            .ledger
            .acquire_channel_receiver(INSTANCE, f.lease.generation, "successor", 101, 90)
            .unwrap();
        assert_eq!(successor.fence, f.lease.fence + 1);
        let resumed = f
            .receiver()
            .poll_once(
                &f.identity,
                &successor,
                || 101,
                false,
                |_, cursor, _| {
                    assert!(cursor.is_empty());
                    Ok(Some(batch()))
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!((resumed.inserted, resumed.replayed), (1, 0));
    }

    #[test]
    fn transient_transport_failure_preserves_cursor_and_route_for_recovery() {
        use crate::channels::providers::weixin::WeixinErrorKind;

        let f = Fixture::new(90);
        let failed = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || 100,
            Ok,
            |_, cursor, _| {
                assert!(cursor.is_empty());
                Err(WeixinError {
                    kind: WeixinErrorKind::Transport,
                    http_status: Some(503),
                    api_code: None,
                    reason: "fixture transient receive outage",
                })
            },
        );
        assert!(matches!(failed, Err(WeixinReceiveError::Transport(_))));
        f.assert_not_committed();
        assert!(f
            .ledger
            .weixin_active_route(
                INSTANCE,
                &f.identity.installation_id,
                &f.identity.local_principal_id,
                f.lease.generation,
                &f.secrets,
            )
            .unwrap()
            .is_some());

        let recovered = f
            .receiver()
            .poll_with(
                &f.identity,
                &f.lease,
                || 101,
                Ok,
                |_, cursor, _| {
                    assert!(cursor.is_empty());
                    Ok(Some(batch()))
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!((recovered.inserted, recovered.replayed), (1, 0));
        assert_eq!(
            f.ledger.channel_cursor(INSTANCE).unwrap(),
            Some(recovered.cursor)
        );

        let replay = f
            .receiver()
            .poll_with(
                &f.identity,
                &f.lease,
                || 102,
                Ok,
                |_, cursor, _| {
                    assert_eq!(cursor, "fixture-next-cursor");
                    Ok(Some(batch()))
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!((replay.inserted, replay.replayed), (0, 1));
        assert!(f
            .ledger
            .channel_inbox_record(INSTANCE, "chat-event")
            .unwrap()
            .is_some());
    }

    #[test]
    fn poll_expiry_stops_reuse_without_forgetting_the_association() {
        use crate::channels::providers::weixin::WeixinErrorKind;
        let f = Fixture::new(90);
        let received = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || 100,
            Ok,
            |_, _, _| {
                Err(WeixinError {
                    kind: WeixinErrorKind::Transport,
                    http_status: Some(403),
                    api_code: None,
                    reason: "fixture intermediary response",
                })
            },
        );
        assert!(matches!(received, Err(WeixinReceiveError::Transport(_))));

        let received = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || 101,
            Ok,
            |_, _, _| {
                Err(WeixinError {
                    kind: WeixinErrorKind::GetUpdatesAuthorizationExpired,
                    http_status: None,
                    api_code: Some(-14),
                    reason: "fixture paired session expired",
                })
            },
        );
        assert!(matches!(
            received,
            Err(WeixinReceiveError::AuthorizationExpired)
        ));
        f.assert_not_committed();
        assert_eq!(
            f.ledger
                .list_weixin_configured(
                    &f.identity.installation_id,
                    &f.identity.local_principal_id,
                    1
                )
                .unwrap()[0]
                .managed_session_id,
            SESSION
        );
        let retry = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || 102,
            |_| panic!("expired token prepared another authenticated poll"),
            |(), _, _| panic!("expired token polled again"),
        );
        assert!(matches!(retry, Err(WeixinReceiveError::RouteUnavailable)));
    }

    #[test]
    fn foreign_owner_and_budget_spent_in_preparation_never_poll() {
        let f = Fixture::new(90);
        let foreign = LocalChannelIdentity {
            local_principal_id: "foreign-owner".into(),
            ..f.identity.clone()
        };
        let result = f.receiver().poll_with(
            &foreign,
            &f.lease,
            || 100,
            |_: WeixinToken| panic!("foreign identity prepared an authenticated client"),
            |(), _, _| panic!("foreign identity polled"),
        );
        assert!(matches!(result, Err(WeixinReceiveError::RouteUnavailable)));

        let clock = Cell::new(100);
        let result = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || clock.get(),
            |_| {
                clock.set(f.lease.expires_at - MIN_WIRE_LEASE_SECONDS + 1);
                Ok(())
            },
            |(), _, _| panic!("short lease polled"),
        );
        assert!(matches!(result, Err(WeixinReceiveError::LeaseTooShort)));
        f.assert_not_committed();
    }

    #[test]
    fn stale_snapshots_never_commit_late_batches() {
        let f = Fixture::new(90);
        let clock = Cell::new(100);
        let result = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || clock.get(),
            Ok,
            |_, _, _| {
                clock.set(101);
                let renewed = f.ledger.renew_channel_receiver(&f.lease, 101, 100).unwrap();
                assert_eq!(renewed.fence, f.lease.fence);
                assert!(renewed.expires_at > f.lease.expires_at);
                Ok(Some(batch()))
            },
        );
        assert!(matches!(result, Err(WeixinReceiveError::LeaseUnavailable)));
        f.assert_not_committed();

        let f = Fixture::new(90);
        clock.set(100);
        let result = f.receiver().poll_with(
            &f.identity,
            &f.lease,
            || clock.get(),
            Ok,
            |_, _, _| {
                clock.set(f.lease.expires_at);
                let successor = f
                    .ledger
                    .acquire_channel_receiver(
                        INSTANCE,
                        f.lease.generation,
                        "successor-worker",
                        clock.get(),
                        90,
                    )
                    .unwrap();
                assert!(successor.fence > f.lease.fence);
                Ok(Some(batch()))
            },
        );
        assert!(matches!(result, Err(WeixinReceiveError::LeaseUnavailable)));
        f.assert_not_committed();
    }
}
