//! Bridge the durable personal IM queues to the existing local Gateway and session owner.

use serde_json::json;

use super::{
    contracts::{
        ChannelCapabilities, ContentKind, ProactiveSend, ProviderDefinition, ReceiptCapability,
        CHANNEL_PROTOCOL_VERSION,
    },
    credentials::ChannelSecretStore,
    local_identity::LocalChannelIdentity,
    personal_text_dispatch::{self, PersonalText},
    provider_settings::{ProviderSettings, SettingsSetup},
    providers::weixin_mapping::MAX_INBOUND_TEXT_CHARS,
    registry::ProviderRegistry,
    weixin_delivery::{WeixinDelivery, WEIXIN_QUERY_TEXT_LIMIT},
    weixin_reply_parts::freeze_direct_reply,
};
use crate::{
    capability::{service::CapabilityGateway, types::InvocationContext},
    mission::MissionStore,
    session_service::{
        personal_chat,
        personal_chat_reply::{self, PersonalChatReply},
    },
    store::local_runs::{
        channel_records::{weixin_question_notice, ChannelInboxRecord, ChannelReceiverLease},
        channel_work_queue::{ChannelInboxOutcome, INDEX_FILES_DELIVERY_PREFIX},
        channel_workspace_grants::{WorkspaceGrantRef, WorkspaceOperationClass},
        personal_index_files_reply::FILES_UNAVAILABLE,
        personal_mission_query::QUERY_UNAVAILABLE,
        personal_mission_request_store::PersonalInboxPurpose,
        personal_mission_response::{self, PersonalMissionResponses, RESPONSE_UNAVAILABLE},
        personal_turn_control::{self, PersonalStopClaim, CONTROL_UNAVAILABLE},
        personal_turn_control_reply::{
            PersonalTurnReply, WeixinChatCreationOutcome, DELIVERY_PREFIX,
        },
        LocalRunLedger,
    },
    workflow::WorkflowStore,
    workspace_registry::Registry,
};

const CAPABILITY: &str = "workspace.session.managed.send";
const MIN_SEND_LEASE_SECONDS: i64 = 48;
const MIN_FILES_LEASE_SECONDS: i64 = 115;
const MIN_CREATE_LEASE_SECONDS: i64 = 115;
type WorkResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) fn process_mission_answer(
    responses: &PersonalMissionResponses<'_>,
    providers: &ProviderRegistry,
    lease: &ChannelReceiverLease,
    inbox: &ChannelInboxRecord,
    now: i64,
) -> WorkResult<Option<ChannelInboxOutcome>> {
    let event_id = &inbox.event.external_event_id;
    if responses
        .ledger
        .channel_inbox_record(&lease.instance_id, event_id)?
        .as_ref()
        != Some(inbox)
    {
        return Err("CHANNEL_PERSONAL_TEXT_SOURCE_INVALID".into());
    }
    if let Some(outcome) = responses
        .ledger
        .channel_inbox_outcome(lease, now, event_id)?
    {
        return Ok(Some(outcome));
    }
    let result = (|| -> WorkResult<()> {
        if personal_mission_response::parse_answer(&inbox.event.text).is_none() {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let admitted = responses.admit(providers, lease, event_id, now)?;
        crate::app::mission_dispatch::apply_personal_mission_response(
            responses, &admitted, lease, event_id, now,
        )?;
        Ok(())
    })();
    let outcome = match result {
        Ok(()) => return Ok(Some(ChannelInboxOutcome::Completed)),
        Err(ref error) if error.to_string() == "MISSION_DISPATCH_BUSY" => return Ok(None),
        Err(ref error) if personal_mission_response::denied_answer(&error.to_string()) => {
            ChannelInboxOutcome::Ignored
        }
        Err(error) => return Err(error),
    };
    responses.ignore_with_feedback(providers, lease, event_id, now)?;
    Ok(Some(outcome))
}

pub(crate) fn personal_provider_registry() -> Result<ProviderRegistry, String> {
    let mut registry = ProviderRegistry::new();
    registry.register_with_settings(
        ProviderDefinition {
            provider_id: "weixin".into(),
            adapter_version: "1.0.0".into(),
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            capabilities: ChannelCapabilities {
                direct_messages: true,
                groups: false,
                topics: false,
                content_kinds: vec![ContentKind::Text, ContentKind::File],
                native_actions: false,
                editing: false,
                streaming: false,
                proactive_send: ProactiveSend::RequiresContext,
                receipts: ReceiptCapability::Accepted,
                max_text_chars: u32::try_from(MAX_INBOUND_TEXT_CHARS)
                    .map_err(|_| "WEIXIN_TEXT_LIMIT_INVALID")?,
                max_attachment_bytes: 64 * 1024,
            },
        },
        ProviderSettings {
            display_name: "个人微信",
            setup: SettingsSetup::Managed,
        },
    )?;
    Ok(registry)
}

pub(crate) struct WeixinWork<'a> {
    ledger: &'a LocalRunLedger,
    secrets: &'a ChannelSecretStore,
    gateway: &'a CapabilityGateway,
    owner: &'a LocalChannelIdentity,
    registry: ProviderRegistry,
    question_cursor: std::cell::Cell<i64>,
    result_cursor: std::cell::Cell<i64>,
    schedule_result_cursor: std::cell::Cell<i64>,
}

impl<'a> WeixinWork<'a> {
    pub(crate) fn new(
        ledger: &'a LocalRunLedger,
        secrets: &'a ChannelSecretStore,
        gateway: &'a CapabilityGateway,
        owner: &'a LocalChannelIdentity,
    ) -> WorkResult<Self> {
        let registry = personal_provider_registry()?;
        Ok(Self {
            ledger,
            secrets,
            gateway,
            owner,
            registry,
            question_cursor: std::cell::Cell::new(0),
            result_cursor: std::cell::Cell::new(0),
            schedule_result_cursor: std::cell::Cell::new(0),
        })
    }

    /// The receiver owns its lease and serializes each pass with polling and renewal.
    /// A control event can advance while the oldest normal prompt is in flight.
    pub(crate) fn step(
        &self,
        lease: &ChannelReceiverLease,
        mut now: impl FnMut() -> i64,
        stopping: impl Fn() -> bool,
    ) -> WorkResult<bool> {
        let mut had_work = false;
        if stopping() {
            return Ok(false);
        }
        if let Some(pending) = self.ledger.pending_personal_turn_command(lease, now())? {
            had_work = true;
            self.process_turn_control(lease, &pending.record, &mut now)?;
        }
        if stopping() {
            return Ok(had_work);
        }
        if let Some(pending) = self.ledger.pending_personal_mission_answer(lease, now())? {
            let missions = MissionStore::open_default()?;
            let registry = Registry::load()?;
            let responses = PersonalMissionResponses {
                ledger: self.ledger,
                missions: &missions,
                owner: self.owner,
                workspaces: &registry,
            };
            process_mission_answer(&responses, &self.registry, lease, &pending.record, now())?;
            had_work = true;
        }
        if stopping() {
            return Ok(had_work);
        }
        if let Some(pending) = self
            .ledger
            .pending_channel_inbox(lease, now(), None, 1)?
            .pop()
        {
            had_work = true;
            if !personal_turn_control::is_turn_control_word(&pending.record.event.text)
                && !personal_mission_response::is_answer_command_word(&pending.record.event.text)
            {
                self.process(lease, &pending.record, &mut now)?;
            }
        }
        let stamp = now();
        if stopping() || lease.expires_at.saturating_sub(stamp) < MIN_SEND_LEASE_SECONDS {
            return Ok(had_work);
        }
        let mut cursor = self.question_cursor.get();
        had_work |= weixin_question_notice::enqueue_waiting_questions(
            self.ledger,
            lease,
            self.owner,
            &mut cursor,
            stamp,
        )?;
        self.question_cursor.set(cursor);
        if let Some(pending) = self.ledger.pending_weixin_question_delivery(lease, stamp)? {
            WeixinDelivery::new(self.ledger, self.secrets)
                .send_weixin_question_notice(lease, &pending, self.owner, now)?;
            return Ok(true);
        }
        let mut cursor = self.result_cursor.get();
        had_work |=
            self.ledger
                .enqueue_weixin_candidate_results(lease, self.owner, &mut cursor, stamp)?;
        self.result_cursor.set(cursor);
        let mut cursor = self.schedule_result_cursor.get();
        had_work |=
            self.ledger
                .enqueue_weixin_schedule_results(lease, self.owner, &mut cursor, stamp)?;
        self.schedule_result_cursor.set(cursor);
        if let Some(pending) = self.ledger.pending_weixin_result_delivery(lease, stamp)? {
            WeixinDelivery::new(self.ledger, self.secrets)
                .send_weixin_result_notice(lease, &pending, self.owner, now)?;
            return Ok(true);
        }
        if let Some(pending) = self.ledger.pending_channel_outbox(lease, stamp, 1)?.pop() {
            had_work = true;
            let delivery = WeixinDelivery::new(self.ledger, self.secrets);
            let request_id = super::contracts::inbound_request_id(
                &lease.instance_id,
                &pending.intent.source_event_id,
            )?;
            if pending
                .intent
                .delivery_id
                .starts_with(INDEX_FILES_DELIVERY_PREFIX)
            {
                if lease.expires_at.saturating_sub(stamp) >= MIN_FILES_LEASE_SECONDS {
                    delivery.send_index_files_part(
                        lease,
                        &pending,
                        self.owner,
                        &self.registry,
                        now,
                    )?;
                }
                return Ok(had_work);
            }
            if pending.intent.delivery_id.starts_with(DELIVERY_PREFIX) {
                delivery.send_personal_turn_control(lease, &pending, &request_id, now)?;
                return Ok(had_work);
            }
            let grant = delivery.authorize_direct_reply(
                lease,
                &pending.intent.delivery_id,
                &request_id,
                now(),
            )?;
            if matches!(
                self.ledger.personal_inbox_purpose(&request_id)?,
                Some(PersonalInboxPurpose::MissionQuery | PersonalInboxPurpose::PersonalMission)
            ) {
                delivery.send_mission_authorized(lease, &grant, self.owner, &self.registry, now)?;
            } else {
                delivery.send_authorized(lease, &grant, now)?;
            }
        }
        Ok(had_work)
    }

    fn process_turn_control(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        now: &mut impl FnMut() -> i64,
    ) -> WorkResult<()> {
        let event = &inbox.event;
        let event_id = &event.external_event_id;
        let result = (|| -> WorkResult<()> {
            if inbox.reply_context_handle.is_none() {
                return Err(CONTROL_UNAVAILABLE.into());
            }
            if personal_turn_control::parse_new_command(&event.text).is_some() {
                self.create_chat(lease, event_id, now)?;
            } else if personal_turn_control::is_context_command(&event.text)
                || personal_turn_control::is_list_command(&event.text)
                || personal_turn_control::parse_switch_command(&event.text).is_some()
            {
                self.ledger.freeze_personal_context_reply(
                    &self.registry,
                    lease,
                    event_id,
                    now(),
                )?;
            } else if !self.ledger.has_personal_turn_reply(&inbox.request_id)? {
                let reply = if personal_turn_control::is_turn_command(&event.text) {
                    self.ledger
                        .issue_personal_turn_ref(&self.registry, lease, event_id, now())?
                        .map_or(PersonalTurnReply::NoActive, PersonalTurnReply::Active)
                } else {
                    if personal_turn_control::parse_stop_command(&event.text).is_none() {
                        return Err(CONTROL_UNAVAILABLE.into());
                    }
                    // Reserve lease headroom before the durable stop claim. On
                    // renewal this same incoming event is still eligible.
                    if lease.expires_at.saturating_sub(now()) < MIN_SEND_LEASE_SECONDS {
                        return Err("CHANNEL_TURN_STOP_RENEWAL_NEEDED".into());
                    }
                    if let PersonalStopClaim::Invoke { profile, turn_id } = self
                        .ledger
                        .claim_personal_turn_stop(&self.registry, lease, event_id, now())?
                    {
                        self.ledger.validate_channel_receiver(lease, now())?;
                        let started = std::time::Instant::now();
                        let result = personal_chat::interrupt_from_channel(
                            self.ledger,
                            &profile,
                            &turn_id,
                            lease,
                            event_id,
                            &mut *now,
                        );
                        let (level, outcome) = match result.as_ref().map_err(String::as_str) {
                            Ok(_) => ("info", "executor_acknowledged"),
                            Err("PERSONAL_CHAT_SESSION_UNAVAILABLE") => {
                                ("warn", "owner_unavailable")
                            }
                            Err(CONTROL_UNAVAILABLE) => ("warn", "dispatch_guard_denied"),
                            Err("CODEX_RPC_WRITER_UNAVAILABLE" | "CODEX_RPC_DISCONNECTED") => {
                                ("warn", "transport_unavailable")
                            }
                            Err("CODEX_RPC_REJECTED") => ("warn", "provider_rejected"),
                            Err(
                                "SESSION_CONTROLLER_UNAVAILABLE" | "CODEX_RPC_OUTCOME_UNCERTAIN",
                            ) => ("warn", "acknowledgement_unknown"),
                            Err(_) => ("warn", "unconfirmed"),
                        };
                        crate::approval::manager::append_event_log(
                            level,
                            &format!(
                                "weixin_turn_stop request={} outcome={} elapsed_ms={}",
                                inbox.request_id,
                                outcome,
                                started.elapsed().as_millis(),
                            ),
                        );
                    }
                    // Reconstruct the outward status exclusively from the
                    // exact native evidence, even if the API call timed out.
                    PersonalTurnReply::Stop
                };
                self.ledger
                    .freeze_personal_turn_reply(lease, event_id, reply, now())?;
            }
            self.ledger
                .reserve_personal_turn_reply(lease, event_id, now())
        })();
        let outcome = match result {
            Ok(()) => ChannelInboxOutcome::Completed,
            Err(ref error) if personal_turn_control::denied_control(&error.to_string()) => {
                ChannelInboxOutcome::Ignored
            }
            Err(error) => return Err(error),
        };
        self.ledger
            .finish_channel_inbox(lease, now(), event_id, outcome)?;
        Ok(())
    }

    fn create_chat(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: &mut impl FnMut() -> i64,
    ) -> WorkResult<()> {
        use crate::runtime::acp::deepseek_chat_only;

        let stamp = now();
        let Some(creation) =
            self.ledger
                .prepare_weixin_chat_creation(&self.registry, lease, event_id, stamp)?
        else {
            return Ok(());
        };
        let Some(scope) = creation.scope else {
            return self.ledger.finish_weixin_chat_creation(
                lease,
                event_id,
                WeixinChatCreationOutcome::WorkspaceUnavailable,
                now(),
            );
        };
        if lease.expires_at.saturating_sub(stamp) < MIN_CREATE_LEASE_SECONDS {
            return Err("CHANNEL_CHAT_CREATE_RENEWAL_NEEDED".into());
        }
        let created = personal_chat::create_for_provider(
            self.ledger,
            &creation.installation_id,
            &creation.local_principal_id,
            &creation.request_id,
            creation.route,
            deepseek_chat_only::POLICY_VERSION,
            &deepseek_chat_only::policy_hash(),
            &creation.provider_id,
            scope,
        );
        let outcome = match &created {
            Ok(session) => WeixinChatCreationOutcome::Created(
                session["session"]["session_id"]
                    .as_str()
                    .ok_or("PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?,
            ),
            Err(error) if error == "PERSONAL_CHAT_CREATE_STORE_UNAVAILABLE" => {
                return Err("PERSONAL_CHAT_CREATE_STORE_UNAVAILABLE".into());
            }
            Err(error) if error == "PERSONAL_CHAT_CREATE_INDETERMINATE" => {
                WeixinChatCreationOutcome::Unconfirmed
            }
            Err(error)
                if matches!(
                    error.as_str(),
                    "DEEPSEEK_CHAT_ONLY_MODEL_SOURCE_REQUIRED"
                        | "DEEPSEEK_HARNESS_SOURCE_UNAVAILABLE"
                ) =>
            {
                WeixinChatCreationOutcome::ModelSourceRequired
            }
            Err(_) => WeixinChatCreationOutcome::Unavailable,
        };
        self.ledger
            .finish_weixin_chat_creation(lease, event_id, outcome, now())
    }

    fn process(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        now: &mut impl FnMut() -> i64,
    ) -> WorkResult<()> {
        let event = &inbox.event;
        let finish = |stamp, outcome| {
            self.ledger
                .finish_channel_inbox(lease, stamp, &event.external_event_id, outcome)
                .map(|_| ())
        };
        let Some(handle) = inbox.reply_context_handle.as_deref() else {
            return finish(now(), ChannelInboxOutcome::Ignored);
        };
        let admitted = match personal_text_dispatch::admit(
            self.ledger,
            &self.registry,
            lease,
            inbox,
            now(),
        )? {
            PersonalText::Chat(admitted) => admitted,
            PersonalText::Ignore => return finish(now(), ChannelInboxOutcome::Ignored),
            PersonalText::Mission => return finish(now(), ChannelInboxOutcome::Ignored),
            PersonalText::WorkspaceSelection => {
                let outcome = self.reply_workspace_selection(lease, inbox, now())?;
                return finish(now(), outcome);
            }
            PersonalText::Develop { grant_id } => {
                let workspaces = Registry::load()?;
                let result: WorkResult<()> = (|| {
                    let request = self.ledger.queue_personal_mission_event(
                        &self.registry,
                        lease,
                        &event.external_event_id,
                        self.owner,
                        &workspaces,
                        &WorkspaceGrantRef {
                            grant_id,
                            revision: 1,
                        },
                        WorkspaceOperationClass::CandidateOnly,
                        now(),
                    )?;
                    self.ledger.create_native_weixin_mission(
                        self.owner,
                        &workspaces,
                        &request.request_id,
                        now(),
                    )?;
                    self.ledger.reserve_personal_mission_reply(
                        lease,
                        inbox,
                        self.owner,
                        &workspaces,
                        &self.registry,
                        WEIXIN_QUERY_TEXT_LIMIT,
                        now(),
                    )?;
                    Ok(())
                })();
                return match result {
                    Ok(()) => finish(now(), ChannelInboxOutcome::Completed),
                    Err(error) if denied_workspace_request(&error.to_string()) => {
                        let outcome = self.reply_workspace_selection(lease, inbox, now())?;
                        finish(now(), outcome)
                    }
                    Err(error) => Err(error),
                };
            }
            instruction @ (PersonalText::Index { .. } | PersonalText::Check { .. }) => {
                let (grant_id, check) = match instruction {
                    PersonalText::Index { grant_id } => (grant_id, false),
                    PersonalText::Check { grant_id } => (grant_id, true),
                    _ => unreachable!(),
                };
                let workspaces = Registry::load()?;
                let request = match self.ledger.queue_personal_mission_event(
                    &self.registry,
                    lease,
                    &event.external_event_id,
                    self.owner,
                    &workspaces,
                    &WorkspaceGrantRef {
                        grant_id,
                        revision: 1,
                    },
                    WorkspaceOperationClass::ReadOnly,
                    now(),
                ) {
                    Ok(request) => request,
                    Err(error) if denied_workspace_request(&error.to_string()) => {
                        let outcome = self.reply_workspace_selection(lease, inbox, now())?;
                        return finish(now(), outcome);
                    }
                    Err(error) => return Err(error),
                };
                let result: WorkResult<()> = (|| {
                    let missions = MissionStore::open_default()?;
                    let workflows = WorkflowStore::open_default()?;
                    if check {
                        self.ledger.create_from_check_request(
                            &missions,
                            &workflows,
                            self.owner,
                            &workspaces,
                            &request.request_id,
                            now(),
                        )?;
                    } else {
                        self.ledger.create_from_index_request(
                            &missions,
                            &workflows,
                            self.owner,
                            &workspaces,
                            &request.request_id,
                            now(),
                        )?;
                    }
                    self.ledger.reserve_personal_mission_reply(
                        lease,
                        inbox,
                        self.owner,
                        &workspaces,
                        &self.registry,
                        WEIXIN_QUERY_TEXT_LIMIT,
                        now(),
                    )?;
                    Ok(())
                })();
                return match result {
                    Ok(()) => finish(now(), ChannelInboxOutcome::Completed),
                    Err(error) if denied_workspace_request(&error.to_string()) => {
                        finish(now(), ChannelInboxOutcome::Ignored)
                    }
                    Err(error) => Err(error),
                };
            }
            PersonalText::Files {
                admission,
                mission_ref: _,
            } => {
                if admission.request_id != inbox.request_id {
                    return finish(now(), ChannelInboxOutcome::Ignored);
                }
                match self.ledger.reserve_personal_index_files(
                    lease,
                    inbox,
                    self.owner,
                    &Registry::load()?,
                    &self.registry,
                    WEIXIN_QUERY_TEXT_LIMIT,
                    now(),
                ) {
                    Ok(()) => return finish(now(), ChannelInboxOutcome::Completed),
                    Err(error) if error.to_string() == FILES_UNAVAILABLE => {
                        return finish(now(), ChannelInboxOutcome::Ignored);
                    }
                    Err(error) => return Err(error),
                }
            }
            PersonalText::Status {
                admission,
                mission_ref,
            } => {
                let missions = MissionStore::open_default()?;
                let workspaces = Registry::load()?;
                let result = self.ledger.query_personal_mission_status(
                    &missions,
                    self.owner,
                    &workspaces,
                    &admission.request_id,
                    &mission_ref,
                    &mut *now,
                );
                if let Err(error) = result {
                    if error.to_string() == QUERY_UNAVAILABLE {
                        return finish(now(), ChannelInboxOutcome::Ignored);
                    }
                    return Err(error);
                }
                match self.ledger.reserve_personal_mission_reply(
                    lease,
                    inbox,
                    self.owner,
                    &workspaces,
                    &self.registry,
                    WEIXIN_QUERY_TEXT_LIMIT,
                    now(),
                ) {
                    Ok(_) => return finish(now(), ChannelInboxOutcome::Completed),
                    Err(error) if error.to_string() == QUERY_UNAVAILABLE => {
                        return finish(now(), ChannelInboxOutcome::Ignored);
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let profile = self
            .ledger
            .personal_chat_session_profile(
                &admitted.managed_session_id,
                &admitted.installation_id,
                &admitted.local_principal_id,
            )?
            .ok_or("CHANNEL_CHAT_PROFILE_UNAVAILABLE")?;
        let context = InvocationContext::from_channel_admission(&admitted)?;
        let input = json!({"session_id":admitted.managed_session_id,"content":event.text,"request_id":admitted.request_id});
        let accepted = match self.gateway.invoke(&context, CAPABILITY, input) {
            Ok(value) => value,
            Err(error) if error.to_string() == "PERSONAL_CHAT_RETRY_BUSY" => return Ok(()),
            Err(error) => {
                let reason = error.to_string();
                if matches!(
                    reason.as_str(),
                    "CHANNEL_CHAT_SEND_FAILED"
                        | "CHANNEL_SEND_ALREADY_TERMINAL"
                        | "CHANNEL_ADMISSION_DENIED"
                ) {
                    return finish(now(), ChannelInboxOutcome::Ignored);
                }
                return Err(error);
            }
        };
        let provider_request_id = accepted["provider_request_id"]
            .as_str()
            .ok_or("CHANNEL_SEND_RECEIPT_INVALID")?;
        let native_turn_id = accepted["turn_id"]
            .as_str()
            .ok_or("CHANNEL_SEND_RECEIPT_INVALID")?;
        let read = || {
            personal_chat_reply::read(
                self.ledger,
                &profile,
                &admitted.request_id,
                provider_request_id,
                native_turn_id,
            )
        };
        let mut reply = read()?;
        if reply == PersonalChatReply::Pending {
            personal_chat::reconcile(self.ledger, &profile)?;
            reply = read()?;
        }
        match reply {
            PersonalChatReply::Pending => Ok(()),
            PersonalChatReply::TerminalWithoutReply => finish(now(), ChannelInboxOutcome::Ignored),
            PersonalChatReply::Completed(reply) => {
                let fresh = self
                    .ledger
                    .revalidate_channel_admission(&admitted.request_id, now())?;
                if fresh != admitted {
                    return finish(now(), ChannelInboxOutcome::Ignored);
                }
                let provider = self
                    .registry
                    .get(&fresh.provider_id)
                    .ok_or("CHANNEL_REPLY_PROVIDER_UNAVAILABLE")?;
                for part in freeze_direct_reply(provider, &fresh, inbox, handle, &reply)? {
                    self.ledger.validate_channel_receiver(lease, now())?;
                    self.ledger.reserve_channel_delivery(&part)?;
                }
                finish(now(), ChannelInboxOutcome::Completed)
            }
        }
    }
    fn reply_workspace_selection(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        now: i64,
    ) -> WorkResult<ChannelInboxOutcome> {
        use super::contracts::ConversationKind;

        let event = &inbox.event;
        let Some(route) = self.ledger.weixin_active_route(
            &lease.instance_id,
            &self.owner.installation_id,
            &self.owner.local_principal_id,
            lease.generation,
            self.secrets,
        )?
        else {
            return Ok(ChannelInboxOutcome::Ignored);
        };
        if event.conversation_kind != ConversationKind::Direct
            || event.external_thread_id.is_some()
            || !event.attachment_handles.is_empty()
            || event.external_sender_id != route.endpoint.external_sender_id
            || event.external_conversation_id != route.endpoint.external_conversation_id
        {
            return Ok(ChannelInboxOutcome::Ignored);
        }
        let result = (|| -> WorkResult<()> {
            self.ledger.admit_personal_mission_query_event(
                &self.registry,
                lease,
                &event.external_event_id,
                now,
            )?;
            self.ledger.reserve_personal_mission_reply(
                lease,
                inbox,
                self.owner,
                &Registry::default(),
                &self.registry,
                WEIXIN_QUERY_TEXT_LIMIT,
                now,
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(ChannelInboxOutcome::Completed),
            Err(error) if denied_workspace_request(&error.to_string()) => {
                Ok(ChannelInboxOutcome::Ignored)
            }
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn denied_workspace_request(code: &str) -> bool {
    matches!(
        code,
        QUERY_UNAVAILABLE
            | "CHANNEL_ACTION_DENIED"
            | "CHANNEL_ADMISSION_DENIED"
            | "CHANNEL_ADMISSION_STALE"
            | "CHANNEL_ENDPOINT_BINDING_NOT_FOUND"
            | "CHANNEL_ENDPOINT_BINDING_MISMATCH"
            | "CHANNEL_PRINCIPAL_BINDING_NOT_FOUND"
            | "CHANNEL_PRINCIPAL_BINDING_DENIED"
            | "PERSONAL_MISSION_OWNER_MISMATCH"
            | "PERSONAL_MISSION_SOURCE_INVALID"
            | "PERSONAL_WORKSPACE_CHECK_INVALID"
            | "CHANNEL_WORKSPACE_GRANT_UNAVAILABLE"
            | "CHANNEL_WORKSPACE_GRANT_STALE"
            | "CHANNEL_WORKSPACE_GRANT_ROUTE_CHANGED"
            | "CHANNEL_WORKSPACE_GRANT_EXPIRED_OR_CLOCK_CHANGED"
            | "CHANNEL_WORKSPACE_GRANT_REGISTRATION_CHANGED"
            | "CHANNEL_WORKSPACE_GRANT_REGISTRATION_UNAVAILABLE"
            | "CHANNEL_WORKSPACE_GRANT_ROOT_UNAVAILABLE"
            | "CHANNEL_WORKSPACE_GRANT_ROOT_INVALID"
    )
}
