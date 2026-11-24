//! Host-side coordination for one completed Weixin poll, with no network or execution.

use std::fmt;

use sha2::{Digest, Sha256};

use super::contracts::{require_identifier, ChannelInstance, ChannelRealm, EndpointBinding};
use super::credentials::{ChannelSecretStore, SecretError, SecretPurpose};
use super::providers::weixin::{UpdateBatch, WeixinContextToken};
use super::providers::weixin_mapping::{map_message, CursorEnvelope, WeixinDisposition};
use crate::store::local_runs::channel_records::{
    ChannelBatchResult, ChannelCursor, ChannelIngressItem, ChannelReceiverLease,
    ChannelSkippedEvent, ChannelSkippedKind,
};
use crate::store::local_runs::weixin_provisioning::WeixinActiveRoute;
use crate::store::local_runs::LocalRunLedger;

const WEIXIN_PROVIDER_ID: &str = "weixin";
const SENDER_PROOF_REASON: &str = "WEIXIN_SENDER_PROOF_CONSUMED";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeixinIntakeError {
    InstanceMismatch,
    CursorSnapshotMismatch,
    LeaseMismatch,
    ClockRegression,
    Mapping(&'static str),
    CursorEnvelope(&'static str),
    ProofMarkerInvalid,
    ActiveRouteMismatch,
    Broker(SecretError),
    LedgerReadFailed,
    LedgerPreflightFailed,
    LedgerCommitFailed,
}

impl fmt::Display for WeixinIntakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = match self {
            Self::InstanceMismatch => "WEIXIN_INTAKE_INSTANCE_MISMATCH",
            Self::CursorSnapshotMismatch => "WEIXIN_INTAKE_CURSOR_SNAPSHOT_MISMATCH",
            Self::LeaseMismatch => "WEIXIN_INTAKE_LEASE_MISMATCH",
            Self::ClockRegression => "WEIXIN_INTAKE_CLOCK_REGRESSION",
            Self::Mapping(code) | Self::CursorEnvelope(code) => code,
            Self::ProofMarkerInvalid => "WEIXIN_INTAKE_PROOF_MARKER_INVALID",
            Self::ActiveRouteMismatch => "WEIXIN_INTAKE_ACTIVE_ROUTE_MISMATCH",
            Self::Broker(error) => return fmt::Display::fmt(error, f),
            Self::LedgerReadFailed => "WEIXIN_INTAKE_LEDGER_READ_FAILED",
            Self::LedgerPreflightFailed => "WEIXIN_INTAKE_LEDGER_PREFLIGHT_FAILED",
            Self::LedgerCommitFailed => "WEIXIN_INTAKE_LEDGER_COMMIT_FAILED",
        };
        f.write_str(code)
    }
}

impl std::error::Error for WeixinIntakeError {}

/// Build the skip fact for the verified event ID read by the host activation
/// transaction. The transport payload has no input to this record.
pub(crate) fn sender_proof_skip(
    instance: &ChannelInstance,
    external_event_id: &str,
) -> Result<ChannelSkippedEvent, WeixinIntakeError> {
    if instance.provider_id != WEIXIN_PROVIDER_ID
        || instance.realm != ChannelRealm::Personal
        || instance.generation == 0
        || require_identifier("INSTANCE_ID", &instance.instance_id).is_err()
        || require_identifier("EVENT_ID", external_event_id).is_err()
    {
        return Err(WeixinIntakeError::ProofMarkerInvalid);
    }
    let mut fingerprint = Sha256::new();
    fingerprint.update(b"himind.weixin.sender-proof-skip.v1\0");
    fingerprint.update(instance.instance_id.as_bytes());
    fingerprint.update(b"\0");
    fingerprint.update(external_event_id.as_bytes());
    Ok(ChannelSkippedEvent {
        instance_id: instance.instance_id.clone(),
        generation: instance.generation,
        external_event_id: external_event_id.into(),
        kind: ChannelSkippedKind::Ignored,
        reason_code: SENDER_PROOF_REASON.into(),
        payload_fingerprint: format!("{:x}", fingerprint.finalize()),
    })
}

/// The exact ledger snapshot used for the poll and its resolved opaque value.
/// Deliberately neither Debug nor Serialize. Fields stay private so the caller
/// cannot supply arbitrary cursor bytes under a committed handle.
pub(crate) struct WeixinIntakeCursor {
    instance: ChannelInstance,
    committed: Option<ChannelCursor>,
    envelope: CursorEnvelope,
}

impl WeixinIntakeCursor {
    pub(crate) fn transport_value(&self) -> &str {
        self.envelope.transport_value()
    }
}

pub(crate) struct WeixinIntake<'a> {
    ledger: &'a LocalRunLedger,
    secrets: &'a ChannelSecretStore,
}

impl<'a> WeixinIntake<'a> {
    pub(crate) fn new(ledger: &'a LocalRunLedger, secrets: &'a ChannelSecretStore) -> Self {
        Self { ledger, secrets }
    }

    /// Call before polling, then retain this snapshot until the batch commits.
    /// A missing ledger cursor means an initial poll even if broker staging moved its head.
    pub(crate) fn load_cursor(
        &self,
        instance: &ChannelInstance,
    ) -> Result<WeixinIntakeCursor, WeixinIntakeError> {
        self.require_instance(instance)?;
        let committed = self
            .ledger
            .channel_cursor(&instance.instance_id)
            .map_err(|_| WeixinIntakeError::LedgerReadFailed)?;
        let envelope = match &committed {
            Some(cursor) => {
                // A prior generation on this immutable account can resume its last
                // position. A cursor from a future generation implies this snapshot is stale.
                if cursor.generation > instance.generation {
                    return Err(WeixinIntakeError::CursorSnapshotMismatch);
                }
                let sealed = self
                    .secrets
                    .resolve(
                        instance,
                        &SecretPurpose::ReceiveCursor,
                        &cursor.cursor_handle,
                    )
                    .map_err(WeixinIntakeError::Broker)?;
                CursorEnvelope::decode_after_resolve(sealed.expose_secret())
                    .map_err(WeixinIntakeError::CursorEnvelope)?
            }
            None => CursorEnvelope::initial(),
        };
        Ok(WeixinIntakeCursor {
            instance: instance.clone(),
            committed,
            envelope,
        })
    }

    /// Store admitted-to-inbox and skipped facts together with the receive position.
    /// None is an idle poll with an unchanged position. No application work is routed here.
    /// The clock is sampled again at the final SQLite commit after any DPAPI work.
    pub(crate) fn commit_batch(
        &self,
        instance: &ChannelInstance,
        lease: &ChannelReceiverLease,
        cursor: &WeixinIntakeCursor,
        batch: UpdateBatch,
        now: impl FnMut() -> i64,
    ) -> Result<Option<ChannelBatchResult>, WeixinIntakeError> {
        self.commit(instance, lease, cursor, None, batch, now)
    }

    /// Production entry for a fresh, owner-verified route snapshot. Unbound
    /// messages consume a receive disposition without storing the message body.
    pub(crate) fn commit_active_batch(
        &self,
        instance: &ChannelInstance,
        lease: &ChannelReceiverLease,
        cursor: &WeixinIntakeCursor,
        route: &WeixinActiveRoute,
        batch: UpdateBatch,
        now: impl FnMut() -> i64,
    ) -> Result<Option<ChannelBatchResult>, WeixinIntakeError> {
        if route.activation.instance_id != instance.instance_id
            || route.activation.generation != instance.generation
            || route.endpoint.instance_id != instance.instance_id
            || route.endpoint.realm != ChannelRealm::Personal
            || route.endpoint.managed_session_id != route.activation.managed_session_id
            || route.endpoint.workspace_ref.is_some()
            || route.endpoint.external_thread_id.is_some()
        {
            return Err(WeixinIntakeError::ActiveRouteMismatch);
        }
        self.commit(instance, lease, cursor, Some(&route.endpoint), batch, now)
    }

    fn commit(
        &self,
        instance: &ChannelInstance,
        lease: &ChannelReceiverLease,
        cursor: &WeixinIntakeCursor,
        endpoint: Option<&EndpointBinding>,
        batch: UpdateBatch,
        mut now: impl FnMut() -> i64,
    ) -> Result<Option<ChannelBatchResult>, WeixinIntakeError> {
        if cursor.instance != *instance {
            return Err(WeixinIntakeError::CursorSnapshotMismatch);
        }
        if lease.instance_id != instance.instance_id
            || lease.provider_id != instance.provider_id
            || lease.external_account_id != instance.external_account_id
            || lease.generation != instance.generation
        {
            return Err(WeixinIntakeError::LeaseMismatch);
        }
        self.require_instance(instance)?;

        let UpdateBatch {
            next_cursor,
            messages,
            ..
        } = batch;
        let mut items = Vec::with_capacity(messages.len());
        let mut contexts = Vec::with_capacity(messages.len());
        for message in messages {
            let item = if let Some(skip) =
                self.replayed_sender_proof(instance, &message.message_id)?
            {
                (ChannelIngressItem::Skipped(skip), None)
            } else if endpoint.is_some_and(|endpoint| {
                endpoint.external_sender_id != message.from_user_id
                    || endpoint.external_conversation_id
                        != message
                            .session_id
                            .as_deref()
                            .unwrap_or(&message.from_user_id)
                    || message
                        .to_user_id
                        .as_ref()
                        .is_some_and(|recipient| recipient != &instance.external_account_id)
            }) {
                // This uses only the already validated event ID. The unbound sender,
                // conversation, text and context do not enter local storage.
                let mut skip = sender_proof_skip(instance, &message.message_id)?;
                skip.reason_code = "WEIXIN_UNBOUND_ROUTE".into();
                (ChannelIngressItem::Skipped(skip), None)
            } else {
                let mapped = map_message(instance, message).map_err(WeixinIntakeError::Mapping)?;
                match mapped.disposition {
                    WeixinDisposition::Event(event) => (
                        ChannelIngressItem::Event(event),
                        if endpoint.is_some() {
                            mapped.context
                        } else {
                            None
                        },
                    ),
                    disposition => {
                        let (kind, reason) = match disposition {
                            WeixinDisposition::Unsupported(reason) => {
                                (ChannelSkippedKind::Unsupported, reason.code())
                            }
                            WeixinDisposition::Ignored(reason) => {
                                (ChannelSkippedKind::Ignored, reason.code())
                            }
                            WeixinDisposition::Event(_) => unreachable!(),
                        };
                        (
                            ChannelIngressItem::Skipped(ChannelSkippedEvent {
                                instance_id: mapped.identity.instance_id,
                                generation: mapped.identity.generation,
                                external_event_id: mapped.identity.external_event_id,
                                kind,
                                reason_code: reason.to_owned(),
                                payload_fingerprint: mapped.payload_fingerprint,
                            }),
                            None,
                        )
                    }
                }
            };
            items.push(item.0);
            contexts.push(item.1);
        }
        // The wire treats an omitted or empty platform candidate as no replacement.
        let candidate = next_cursor.as_deref().filter(|value| !value.is_empty());
        let unchanged = candidate.is_none_or(|value| value == cursor.transport_value());
        let started_at = now();
        let replays = self
            .ledger
            .preflight_channel_ingress(lease, cursor.committed.as_ref(), &items, started_at)
            .map_err(|_| WeixinIntakeError::LedgerPreflightFailed)?;
        if items.is_empty() && unchanged {
            return Ok(None);
        }

        let staged_handle;
        let handle = match cursor.committed.as_ref().filter(|_| unchanged) {
            Some(previous) => &previous.cursor_handle,
            None => {
                let encoded = cursor
                    .envelope
                    .with_candidate(candidate)
                    .and_then(|envelope| envelope.encode_for_sealing())
                    .map_err(WeixinIntakeError::CursorEnvelope)?;
                staged_handle = self.stage_cursor(instance, &encoded)?;
                &staged_handle
            }
        };
        let items = items
            .into_iter()
            .zip(contexts)
            .zip(replays)
            .map(|((item, context), replay)| match (item, context, replay) {
                (ChannelIngressItem::Event(event), Some(context), false) => {
                    let handle =
                        self.seal_reply_context(instance, &event.external_sender_id, &context)?;
                    Ok(ChannelIngressItem::EventWithReplyContext(event, handle))
                }
                (item, _, _) => Ok(item),
            })
            .collect::<Result<Vec<_>, WeixinIntakeError>>()?;
        let committed_at = now();
        if committed_at < started_at {
            return Err(WeixinIntakeError::ClockRegression);
        }
        // Preflight and final commit are separate. A post-staging race or storage
        // failure may leave an orphan secret, but only SQLite advances the position.
        let committed = if let Some(endpoint) = endpoint {
            self.ledger.commit_active_channel_ingress(
                lease,
                cursor.committed.as_ref(),
                handle,
                &items,
                endpoint,
                committed_at,
            )
        } else {
            self.ledger.commit_channel_ingress(
                lease,
                cursor.committed.as_ref(),
                handle,
                &items,
                committed_at,
            )
        };
        committed
            .map(Some)
            .map_err(|_| WeixinIntakeError::LedgerCommitFailed)
    }

    fn seal_reply_context(
        &self,
        instance: &ChannelInstance,
        sender: &str,
        context: &WeixinContextToken,
    ) -> Result<String, WeixinIntakeError> {
        let purpose = SecretPurpose::SendContext {
            external_sender_id: sender.to_owned(),
        };
        let head = self
            .secrets
            .head(instance, &purpose)
            .map_err(WeixinIntakeError::Broker)?;
        if let Some(head) = head.as_ref().filter(|head| !head.revoked) {
            let value = self
                .secrets
                .resolve(instance, &purpose, &head.handle)
                .map_err(WeixinIntakeError::Broker)?;
            if value.expose_secret() == context.expose_secret() {
                return Ok(head.handle.clone());
            }
        }
        self.secrets
            .put(
                instance,
                &purpose,
                head.map(|head| head.revision),
                context.expose_secret(),
            )
            .map(|record| record.handle)
            .map_err(WeixinIntakeError::Broker)
    }

    fn replayed_sender_proof(
        &self,
        instance: &ChannelInstance,
        external_event_id: &str,
    ) -> Result<Option<ChannelSkippedEvent>, WeixinIntakeError> {
        // The mapper uses the same validated raw provider ID. Check the durable
        // proof marker before the mapper can inspect message content or context.
        require_identifier("EVENT_ID", external_event_id)
            .map_err(|_| WeixinIntakeError::Mapping("WEIXIN_MAPPING_EVENT_ID_INVALID"))?;
        let Some(stored) = self
            .ledger
            .channel_skipped_event(&instance.instance_id, external_event_id)
            .map_err(|_| WeixinIntakeError::LedgerReadFailed)?
            .filter(|skip| skip.reason_code == SENDER_PROOF_REASON)
        else {
            return Ok(None);
        };
        let current = sender_proof_skip(instance, external_event_id)?;
        if stored.instance_id != current.instance_id
            || stored.external_event_id != current.external_event_id
            || stored.kind != current.kind
            || stored.payload_fingerprint != current.payload_fingerprint
            || !(1..=current.generation).contains(&stored.generation)
        {
            return Err(WeixinIntakeError::ProofMarkerInvalid);
        }
        Ok(Some(current))
    }

    fn require_instance(&self, instance: &ChannelInstance) -> Result<(), WeixinIntakeError> {
        if !instance.enabled || instance.provider_id != WEIXIN_PROVIDER_ID {
            return Err(WeixinIntakeError::InstanceMismatch);
        }
        let current = self
            .ledger
            .channel_instance(&instance.instance_id)
            .map_err(|_| WeixinIntakeError::LedgerReadFailed)?;
        if current.as_ref() != Some(instance) {
            return Err(WeixinIntakeError::InstanceMismatch);
        }
        Ok(())
    }

    fn stage_cursor(
        &self,
        instance: &ChannelInstance,
        encoded: &str,
    ) -> Result<String, WeixinIntakeError> {
        let purpose = SecretPurpose::ReceiveCursor;
        // The head's revision is only for the broker's atomic put. Its value
        // could belong to a batch rejected by SQLite and is never resolved here.
        let head = self
            .secrets
            .head(instance, &purpose)
            .map_err(WeixinIntakeError::Broker)?;
        self.secrets
            .put(instance, &purpose, head.map(|head| head.revision), encoded)
            .map(|sealed| sealed.handle)
            .map_err(WeixinIntakeError::Broker)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::channels::contracts::{ChannelAction, PrincipalBinding};
    use crate::channels::providers::weixin::{WeixinContextToken, WeixinItem, WeixinMessage};
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use crate::store::local_runs::channel_bindings::TrustedChannelSessionOwnership;
    use crate::store::local_runs::weixin_provisioning::WeixinActivation;

    struct Fixture {
        root: PathBuf,
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
        instance: ChannelInstance,
        lease: ChannelReceiverLease,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-weixin-intake-{}-{:032x}",
                std::process::id(),
                rand::random::<u128>()
            ));
            fs::create_dir(&root).unwrap();
            let ledger = LocalRunLedger::new(root.join("local-runs.db"));
            let secrets = ChannelSecretStore::at(root.join("channel-secrets.json"));
            let instance = ChannelInstance {
                instance_id: "personal-weixin".into(),
                installation_id: "personal-installation".into(),
                provider_id: WEIXIN_PROVIDER_ID.into(),
                external_account_id: "bot@im.weixin".into(),
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            };
            assert!(ledger.register_channel_instance(&instance).unwrap());
            let lease = ledger
                .acquire_channel_receiver(&instance.instance_id, 1, "test-owner", 100, 10)
                .unwrap();
            Self {
                root,
                ledger,
                secrets,
                instance,
                lease,
            }
        }

        fn intake(&self) -> WeixinIntake<'_> {
            WeixinIntake::new(&self.ledger, &self.secrets)
        }

        fn cursor(&self) -> WeixinIntakeCursor {
            self.intake().load_cursor(&self.instance).unwrap()
        }

        fn commit(
            &self,
            cursor: &WeixinIntakeCursor,
            batch: UpdateBatch,
        ) -> Result<Option<ChannelBatchResult>, WeixinIntakeError> {
            self.intake()
                .commit_batch(&self.instance, &self.lease, cursor, batch, || 101)
        }

        fn inbox_has(&self, id: &str) -> bool {
            self.ledger
                .channel_inbox_record(&self.instance.instance_id, id)
                .unwrap()
                .is_some()
        }

        fn secret_count(&self) -> usize {
            self.secrets.list(&self.instance).unwrap().len()
        }

        fn active_route(&self) -> (WeixinActiveRoute, PrincipalBinding) {
            let sender = "sender@im.weixin".to_owned();
            let session =
                SessionRuntimeReference::new_managed("fixture", "native-intake", None, None)
                    .unwrap();
            self.ledger.register_session_binding(&session).unwrap();
            let principal = PrincipalBinding {
                binding_id: "verified-binding".into(),
                instance_id: self.instance.instance_id.clone(),
                external_sender_id: sender.clone(),
                local_principal_id: "local-owner".into(),
                delegated_user_id: None,
                realm: ChannelRealm::Personal,
                permitted_workspaces: vec![],
                allowed_actions: vec![ChannelAction::Chat],
                revision: 1,
                expires_at: None,
                revoked: false,
            };
            let endpoint = EndpointBinding {
                instance_id: self.instance.instance_id.clone(),
                external_conversation_id: sender.clone(),
                external_thread_id: None,
                external_sender_id: sender,
                principal_binding_id: principal.binding_id.clone(),
                principal_binding_revision: 1,
                revision: 1,
                realm: ChannelRealm::Personal,
                managed_session_id: session.session_id.clone(),
                workspace_ref: None,
            };
            let proof = TrustedChannelSessionOwnership::from_verified_host_operation(
                &self.instance,
                &principal,
                &endpoint,
                "fixture:verified-owner",
            )
            .unwrap();
            self.ledger
                .put_channel_principal_binding(&principal, None)
                .unwrap();
            self.ledger
                .put_channel_endpoint_binding(&endpoint, None, &proof)
                .unwrap();
            let activation = WeixinActivation {
                instance_id: self.instance.instance_id.clone(),
                generation: self.instance.generation,
                managed_session_id: session.session_id,
            };
            (
                WeixinActiveRoute {
                    activation,
                    endpoint,
                },
                principal,
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let (Ok(root), Ok(temp)) = (
                self.root.canonicalize(),
                std::env::temp_dir().canonicalize(),
            ) {
                if root.parent() == Some(temp.as_path())
                    && root.file_name().is_some_and(|name| {
                        name.to_string_lossy().starts_with("himind-weixin-intake-")
                    })
                {
                    let _ = fs::remove_dir_all(root);
                }
            }
        }
    }

    fn text_message(id: &str) -> WeixinMessage {
        WeixinMessage {
            message_id: id.to_owned(),
            sequence: None,
            from_user_id: "sender@im.weixin".into(),
            to_user_id: Some("bot@im.weixin".into()),
            session_id: None,
            create_time_ms: None,
            message_type: 1,
            items: vec![WeixinItem {
                item_type: 1,
                text: Some("a message".into()),
            }],
            context_token: Some(WeixinContextToken::new("fixture-private-context".into()).unwrap()),
        }
    }

    fn batch(next: Option<&str>, messages: Vec<WeixinMessage>) -> UpdateBatch {
        UpdateBatch {
            next_cursor: next.map(str::to_owned),
            long_poll_timeout_ms: 35_000,
            messages,
        }
    }

    #[test]
    fn empty_idle_batch_leaves_initial_state_unwritten() {
        let fixture = Fixture::new();
        let cursor = fixture.cursor();
        assert!(fixture
            .commit(&cursor, batch(None, vec![]))
            .unwrap()
            .is_none());
        assert!(fixture.cursor().committed.is_none());
        assert_eq!(fixture.secret_count(), 0);
    }

    #[test]
    fn active_intake_keeps_first_exact_context_and_discards_unbound_bodies() {
        let fixture = Fixture::new();
        let (route, _) = fixture.active_route();
        let mut stranger = text_message("stranger");
        stranger.from_user_id = "outside@im.weixin".into();
        let mut other_thread = text_message("other-thread");
        other_thread.session_id = Some("outside-direct-route".into());
        let intake = fixture.intake();
        let first = intake
            .commit_active_batch(
                &fixture.instance,
                &fixture.lease,
                &fixture.cursor(),
                &route,
                batch(
                    Some("active-position"),
                    vec![text_message("message-1"), stranger, other_thread],
                ),
                || 101,
            )
            .unwrap()
            .unwrap();
        assert_eq!((first.inserted, first.skipped), (1, 2));
        assert!(!fixture.inbox_has("stranger"));
        assert!(!fixture.inbox_has("other-thread"));
        let read = || {
            fixture
                .ledger
                .channel_inbox_record(&fixture.instance.instance_id, "message-1")
                .unwrap()
                .unwrap()
        };
        let persisted = read();
        let handle = persisted.reply_context_handle.as_deref().unwrap();
        let purpose = SecretPurpose::SendContext {
            external_sender_id: "sender@im.weixin".into(),
        };
        assert_eq!(
            fixture
                .secrets
                .resolve(&fixture.instance, &purpose, handle)
                .unwrap()
                .expose_secret(),
            "fixture-private-context"
        );
        let mut replay = text_message("message-1");
        replay.context_token =
            Some(WeixinContextToken::new("stale-replay-context".into()).unwrap());
        let result = intake
            .commit_active_batch(
                &fixture.instance,
                &fixture.lease,
                &fixture.cursor(),
                &route,
                batch(None, vec![replay]),
                || 102,
            )
            .unwrap()
            .unwrap();
        assert_eq!(result.replayed, 1);
        assert_eq!(read().reply_context_handle, persisted.reply_context_handle);
        assert_eq!(fixture.secret_count(), 2);
    }

    #[test]
    fn active_intake_revocation_at_final_commit_leaves_no_inbox_or_cursor() {
        let fixture = Fixture::new();
        let (route, mut principal) = fixture.active_route();
        let mut samples = 0;
        let error = fixture
            .intake()
            .commit_active_batch(
                &fixture.instance,
                &fixture.lease,
                &fixture.cursor(),
                &route,
                batch(Some("uncommitted-position"), vec![text_message("message")]),
                || {
                    samples += 1;
                    if samples == 2 {
                        principal.revision += 1;
                        principal.revoked = true;
                        fixture
                            .ledger
                            .put_channel_principal_binding(&principal, Some(1))
                            .unwrap();
                    }
                    101
                },
            )
            .err();
        assert_eq!(error, Some(WeixinIntakeError::LedgerCommitFailed));
        assert!(!fixture.inbox_has("message"));
        assert!(fixture.cursor().committed.is_none());
    }

    #[test]
    fn first_message_without_candidate_commits_an_empty_cursor_and_replay_reuses_the_handle() {
        let fixture = Fixture::new();
        let first = fixture
            .commit(
                &fixture.cursor(),
                batch(None, vec![text_message("event-1")]),
            )
            .unwrap()
            .unwrap();
        assert_eq!((first.inserted, first.skipped, first.replayed), (1, 0, 0));
        let cursor = fixture.cursor();
        assert_eq!(cursor.transport_value(), "");
        let replay = fixture
            .commit(&cursor, batch(None, vec![text_message("event-1")]))
            .unwrap()
            .unwrap();
        assert_eq!(
            (replay.inserted, replay.skipped, replay.replayed),
            (0, 0, 1)
        );
        assert_eq!(first.cursor.cursor_handle, replay.cursor.cursor_handle);
        assert_eq!(fixture.secret_count(), 1);
    }

    #[test]
    fn text_and_skipped_dispositions_commit_in_one_batch_with_no_active_context() {
        let fixture = Fixture::new();
        let mut unsupported = text_message("media-2");
        unsupported.items.push(WeixinItem {
            item_type: 2,
            text: None,
        });
        let mut system = text_message("system-3");
        system.message_type = 2;
        let result = fixture
            .commit(
                &fixture.cursor(),
                batch(
                    Some("position-1"),
                    vec![text_message("event-1"), unsupported, system],
                ),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (result.inserted, result.skipped, result.replayed),
            (1, 2, 0)
        );
        assert_eq!(fixture.cursor().transport_value(), "position-1");
        let record = fixture
            .ledger
            .channel_inbox_record(&fixture.instance.instance_id, "event-1")
            .unwrap()
            .unwrap();
        assert_eq!(record.event.text, "a message");
        assert!(!serde_json::to_string(&record.event)
            .unwrap()
            .contains("fixture-private-context"));
        for (id, kind, code) in [
            (
                "media-2",
                ChannelSkippedKind::Unsupported,
                "WEIXIN_CONTENT_UNSUPPORTED",
            ),
            (
                "system-3",
                ChannelSkippedKind::Ignored,
                "WEIXIN_NON_USER_MESSAGE",
            ),
        ] {
            assert!(!fixture.inbox_has(id));
            let skipped = fixture
                .ledger
                .channel_skipped_event(&fixture.instance.instance_id, id)
                .unwrap()
                .unwrap();
            assert_eq!(skipped.kind, kind);
            assert_eq!(skipped.reason_code, code);
        }
        let summaries = fixture.secrets.list(&fixture.instance).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].purpose, SecretPurpose::ReceiveCursor);
    }

    #[test]
    fn verified_sender_event_is_quarantined_by_id_even_if_repolled_with_changed_content() {
        let fixture = Fixture::new();
        let proof_id = "verified-proof-event";
        let marker = sender_proof_skip(&fixture.instance, proof_id).unwrap();
        let cursor = fixture.cursor();
        let initial_cursor = cursor.envelope.encode_for_sealing().unwrap();
        let handle = fixture
            .intake()
            .stage_cursor(&fixture.instance, &initial_cursor)
            .unwrap();
        fixture
            .ledger
            .commit_channel_ingress(
                &fixture.lease,
                None,
                &handle,
                &[ChannelIngressItem::Skipped(marker.clone())],
                101,
            )
            .unwrap();

        let mut changed = text_message(proof_id);
        changed.items[0].text = Some("changed proof body".into());
        let exact_replay = text_message(proof_id);
        let mut same_text_different_id = text_message("ordinary-next-event");
        same_text_different_id.items[0].text = exact_replay.items[0].text.clone();
        let cursor = fixture.cursor();
        let result = fixture
            .commit(
                &cursor,
                batch(
                    Some("after-proof"),
                    vec![exact_replay, changed, same_text_different_id],
                ),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (result.inserted, result.skipped, result.replayed),
            (1, 0, 2)
        );
        assert_eq!(fixture.cursor().transport_value(), "after-proof");
        assert!(!fixture.inbox_has(proof_id));
        let stored = fixture
            .ledger
            .channel_skipped_event(&fixture.instance.instance_id, proof_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored, marker);
        let serialized = serde_json::to_string(&stored).unwrap();
        for private in ["a message", "changed proof body", "fixture-private-context"] {
            assert!(!serialized.contains(private));
        }
        let ordinary = fixture
            .ledger
            .channel_inbox_record(&fixture.instance.instance_id, "ordinary-next-event")
            .unwrap()
            .unwrap();
        assert_eq!(ordinary.event.text, "a message");
    }

    #[test]
    fn idle_nonempty_candidate_advances_position_and_equal_candidates_reuse_the_handle() {
        let fixture = Fixture::new();
        let first = fixture
            .commit(&fixture.cursor(), batch(Some("opaque-value"), vec![]))
            .unwrap()
            .unwrap();
        let cursor = fixture.cursor();
        assert_eq!(cursor.transport_value(), "opaque-value");
        assert!(fixture
            .commit(&cursor, batch(Some("opaque-value"), vec![]))
            .unwrap()
            .is_none());
        assert!(fixture
            .commit(&cursor, batch(Some(""), vec![]))
            .unwrap()
            .is_none());
        let next = fixture
            .commit(
                &cursor,
                batch(Some("opaque-value"), vec![text_message("event-2")]),
            )
            .unwrap()
            .unwrap();
        assert_eq!(first.cursor.cursor_handle, next.cursor.cursor_handle);
        assert_eq!(fixture.cursor().transport_value(), "opaque-value");
        assert_eq!(fixture.secret_count(), 1);
    }

    #[test]
    fn bad_message_or_bad_cursor_prevents_staging_and_partial_inbox_writes() {
        let fixture = Fixture::new();
        let mut invalid = text_message("event-2");
        invalid.message_id.clear();
        assert_eq!(
            fixture
                .commit(
                    &fixture.cursor(),
                    batch(Some("next"), vec![text_message("event-1"), invalid])
                )
                .err(),
            Some(WeixinIntakeError::Mapping(
                "WEIXIN_MAPPING_EVENT_ID_INVALID"
            ))
        );
        assert_eq!(
            fixture
                .commit(
                    &fixture.cursor(),
                    batch(Some("invalid\0cursor"), vec![text_message("event-1")])
                )
                .err(),
            Some(WeixinIntakeError::CursorEnvelope(
                "WEIXIN_CURSOR_VALUE_INVALID"
            ))
        );
        assert!(!fixture.inbox_has("event-1"));
        assert!(fixture.cursor().committed.is_none());
        assert_eq!(fixture.secret_count(), 0);
    }

    #[test]
    fn preflight_rejects_stale_cursor_and_conflicting_event_before_sealing() {
        let fixture = Fixture::new();
        let stale = fixture.cursor();
        fixture
            .commit(
                &stale,
                batch(Some("position-1"), vec![text_message("same-id")]),
            )
            .unwrap();
        assert_eq!(
            fixture
                .commit(
                    &stale,
                    batch(Some("position-2"), vec![text_message("new-event")])
                )
                .err(),
            Some(WeixinIntakeError::LedgerPreflightFailed)
        );
        let mut conflict = text_message("same-id");
        conflict.items[0].text = Some("changed text".into());
        assert_eq!(
            fixture
                .commit(
                    &fixture.cursor(),
                    batch(
                        Some("position-2"),
                        vec![text_message("new-event"), conflict]
                    )
                )
                .err(),
            Some(WeixinIntakeError::LedgerPreflightFailed)
        );
        assert_eq!(fixture.cursor().transport_value(), "position-1");
        assert!(!fixture.inbox_has("new-event"));
        assert_eq!(fixture.secret_count(), 1);
    }

    #[test]
    fn initially_expired_lease_cannot_write_a_cursor() {
        let fixture = Fixture::new();
        let result = fixture.intake().commit_batch(
            &fixture.instance,
            &fixture.lease,
            &fixture.cursor(),
            batch(Some("new-position"), vec![text_message("event-1")]),
            || 110,
        );
        assert_eq!(result.err(), Some(WeixinIntakeError::LedgerPreflightFailed));
        assert_eq!(fixture.secret_count(), 0);
        assert!(!fixture.inbox_has("event-1"));
    }

    #[test]
    fn post_stage_lease_expiry_leaves_only_an_orphan_and_load_resumes_committed_cursor() {
        let fixture = Fixture::new();
        fixture
            .commit(&fixture.cursor(), batch(Some("committed-position"), vec![]))
            .unwrap();
        let committed = fixture.cursor();
        let mut times = [101, 110].into_iter();
        let result = fixture.intake().commit_batch(
            &fixture.instance,
            &fixture.lease,
            &committed,
            batch(Some("orphan-position"), vec![text_message("pending-event")]),
            || times.next().unwrap(),
        );
        assert_eq!(result.err(), Some(WeixinIntakeError::LedgerCommitFailed));
        assert_eq!(fixture.secret_count(), 2);
        assert!(!fixture.inbox_has("pending-event"));
        let reopened = fixture.cursor();
        assert_eq!(reopened.committed, committed.committed);
        assert_eq!(reopened.transport_value(), "committed-position");
        let head = fixture
            .secrets
            .head(&fixture.instance, &SecretPurpose::ReceiveCursor)
            .unwrap()
            .unwrap();
        assert_ne!(head.handle, reopened.committed.unwrap().cursor_handle);
    }

    #[test]
    fn a_staged_only_head_is_never_used_as_the_initial_receive_position() {
        let fixture = Fixture::new();
        let orphan = CursorEnvelope::from_value("uncommitted-only".into()).unwrap();
        fixture
            .secrets
            .put(
                &fixture.instance,
                &SecretPurpose::ReceiveCursor,
                None,
                &orphan.encode_for_sealing().unwrap(),
            )
            .unwrap();
        let cursor = fixture.cursor();
        assert_eq!(cursor.transport_value(), "");
        assert!(cursor.committed.is_none());
        let result = fixture
            .commit(&cursor, batch(None, vec![text_message("initial-event")]))
            .unwrap()
            .unwrap();
        assert_eq!(result.cursor.revision, 1);
        assert_eq!(fixture.cursor().transport_value(), "");
        assert_eq!(fixture.secret_count(), 2);
    }

    #[test]
    fn new_generation_resumes_older_committed_position_but_requires_a_fresh_poll_snapshot() {
        let fixture = Fixture::new();
        fixture
            .commit(
                &fixture.cursor(),
                batch(Some("position-1"), vec![text_message("event-1")]),
            )
            .unwrap();
        let old = fixture.cursor();
        let mut current = fixture.instance.clone();
        current.generation = 2;
        fixture.ledger.update_channel_instance(1, &current).unwrap();
        let lease = fixture
            .ledger
            .acquire_channel_receiver(&current.instance_id, 2, "new-owner", 110, 10)
            .unwrap();
        let intake = fixture.intake();
        assert!(matches!(
            intake.load_cursor(&fixture.instance),
            Err(WeixinIntakeError::InstanceMismatch)
        ));
        assert_eq!(
            intake
                .commit_batch(&current, &lease, &old, batch(None, vec![]), || 111)
                .err(),
            Some(WeixinIntakeError::CursorSnapshotMismatch)
        );
        let resumed = intake.load_cursor(&current).unwrap();
        assert_eq!(resumed.transport_value(), "position-1");
        let replay = intake
            .commit_batch(
                &current,
                &lease,
                &resumed,
                batch(None, vec![text_message("event-1")]),
                || 111,
            )
            .unwrap()
            .unwrap();
        assert_eq!((replay.inserted, replay.replayed), (0, 1));
        assert_eq!(replay.cursor.generation, 2);
        assert_eq!(fixture.secret_count(), 1);
    }
}
