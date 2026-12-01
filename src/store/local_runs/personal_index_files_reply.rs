//! Durable reply parts for the explicit personal index file request.
use sha2::{Digest, Sha256};

use super::{
    channel_records::{
        require_live_lease, ChannelDeliveryAuthorization, ChannelDeliveryIntent,
        ChannelDeliveryRecord, ChannelInboxRecord, ChannelReceiverLease,
    },
    channel_work_queue::INDEX_FILES_DELIVERY_PREFIX,
    personal_markdown_index::PersonalIndexArtifactKind,
    LocalRunLedger,
};
use crate::{
    channels::{
        contracts::{inbound_request_id, AdmittedRequest, ContentKind},
        local_identity::LocalChannelIdentity,
        presentation::{render_reply, ReplyBody, ReplyTextLimit},
        registry::ProviderRegistry,
    },
    mission::MissionStore,
    workspace_registry::Registry,
};

pub(crate) const FILES_UNAVAILABLE: &str = "CHANNEL_PERSONAL_INDEX_FILES_UNAVAILABLE";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) enum PersonalIndexReplyBody {
    Text,
    File {
        filename: &'static str,
        bytes: Vec<u8>,
    },
}

impl LocalRunLedger {
    pub(crate) fn reserve_personal_index_files(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        providers: &ProviderRegistry,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> Result<()> {
        let parts = self.personal_index_files_parts(
            lease, inbox, owner, workspaces, providers, text_limit, now,
        )?;
        for (intent, _) in parts {
            self.reserve_channel_delivery(&intent)?;
        }
        Ok(())
    }

    pub(crate) fn recheck_personal_index_file_part(
        &self,
        lease: &ChannelReceiverLease,
        intent: &ChannelDeliveryIntent,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        providers: &ProviderRegistry,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> Result<PersonalIndexReplyBody> {
        let inbox = self
            .channel_inbox_record(&lease.instance_id, &intent.source_event_id)?
            .ok_or(FILES_UNAVAILABLE)?;
        self.personal_index_files_parts(
            lease, &inbox, owner, workspaces, providers, text_limit, now,
        )?
        .into_iter()
        .find_map(|(expected, body)| (expected == *intent).then_some(body))
        .ok_or_else(|| FILES_UNAVAILABLE.into())
    }

    pub(crate) fn claim_personal_index_file_part(
        &self,
        lease: &ChannelReceiverLease,
        record: &ChannelDeliveryRecord,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        bytes_authorized: bool,
        now: i64,
    ) -> Result<ChannelDeliveryRecord> {
        self.begin_channel_delivery_checked(
            lease,
            now,
            &record.intent.delivery_id,
            record.attempts,
            |tx, current| {
                let request_id =
                    inbound_request_id(&lease.instance_id, &current.intent.source_event_id)?;
                if !bytes_authorized || current.intent != record.intent {
                    return Ok(ChannelDeliveryAuthorization::NoLongerAuthorized);
                }
                match self.resolve_personal_mission_files_request_on(
                    tx,
                    owner,
                    registry,
                    &request_id,
                    now,
                ) {
                    Ok((admission, _)) if admission.reply_target == current.intent.target => {
                        Ok(ChannelDeliveryAuthorization::Submit)
                    }
                    Err(error) if error.downcast_ref::<rusqlite::Error>().is_some() => Err(error),
                    _ => Ok(ChannelDeliveryAuthorization::NoLongerAuthorized),
                }
            },
        )
    }

    fn personal_index_files_parts(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        providers: &ProviderRegistry,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> Result<Vec<(ChannelDeliveryIntent, PersonalIndexReplyBody)>> {
        let event = &inbox.event;
        if event.instance_id != lease.instance_id
            || event.generation != lease.generation
            || self
                .channel_inbox_record(&lease.instance_id, &event.external_event_id)?
                .as_ref()
                != Some(inbox)
            || inbox.reply_context_handle.is_none()
        {
            return Err(FILES_UNAVAILABLE.into());
        }
        let read_scope = || {
            let mut con = self.connection()?;
            let tx = con.transaction()?;
            require_live_lease(&tx, lease, now)?;
            let bound = self
                .resolve_personal_mission_files_request_on(
                    &tx,
                    owner,
                    registry,
                    &inbox.request_id,
                    now,
                )
                .map_err(|error| {
                    if error.downcast_ref::<rusqlite::Error>().is_some() {
                        error
                    } else {
                        FILES_UNAVAILABLE.into()
                    }
                })?;
            tx.commit()?;
            Ok::<_, Box<dyn std::error::Error>>(bound)
        };
        let (admission, source) = read_scope()?;
        let mission_id = source.mission_id.as_deref().ok_or(FILES_UNAVAILABLE)?;
        let artifacts = self
            .read_verified_personal_markdown_index(
                &MissionStore::open_default()?,
                owner,
                registry,
                mission_id,
            )
            .map_err(|_| FILES_UNAVAILABLE)?;
        let (fresh, linked) = read_scope()?;
        if fresh != admission
            || linked.mission_id != source.mission_id
            || linked.grant != source.grant
        {
            return Err(FILES_UNAVAILABLE.into());
        }
        let provider = providers
            .get(&admission.provider_id)
            .ok_or(FILES_UNAVAILABLE)?;
        let summary = artifacts
            .iter()
            .find(|a| a.kind == PersonalIndexArtifactKind::MarkdownSummary)
            .ok_or(FILES_UNAVAILABLE)?;
        let text = std::str::from_utf8(&summary.bytes).map_err(|_| FILES_UNAVAILABLE)?;
        let mut out = Vec::new();
        for part in render_reply(provider, text_limit, ReplyBody::Text(text))? {
            let intent = build_intent(
                &admission,
                inbox,
                out.len(),
                part.text.to_owned(),
                Vec::new(),
            )?;
            out.push((intent, PersonalIndexReplyBody::Text));
        }
        if !provider
            .capabilities
            .content_kinds
            .contains(&ContentKind::File)
        {
            return Ok(out);
        }
        for file in artifacts {
            if file.bytes.len() as u64 > u64::from(provider.capabilities.max_attachment_bytes) {
                return Err(FILES_UNAVAILABLE.into());
            }
            let filename = match file.kind {
                PersonalIndexArtifactKind::CsvIndex => "index.csv",
                PersonalIndexArtifactKind::MarkdownSummary => "summary.md",
            };
            let attachment = format!("{}.{}", file.artifact_ref, file.sha256);
            let intent = build_intent(
                &admission,
                inbox,
                out.len(),
                String::new(),
                vec![attachment],
            )?;
            out.push((
                intent,
                PersonalIndexReplyBody::File {
                    filename,
                    bytes: file.bytes,
                },
            ));
        }
        Ok(out)
    }
}

fn build_intent(
    admission: &AdmittedRequest,
    inbox: &ChannelInboxRecord,
    part: usize,
    text: String,
    attachment_handles: Vec<String>,
) -> Result<ChannelDeliveryIntent> {
    let part_index = u32::try_from(part)?;
    let body = serde_json::to_vec(&(&inbox.request_id, &admission.reply_target, part_index))?;
    let delivery_id = format!("{INDEX_FILES_DELIVERY_PREFIX}{:x}", Sha256::digest(body));
    Ok(ChannelDeliveryIntent {
        client_message_id: delivery_id.clone(),
        delivery_id,
        source_event_id: admission.external_event_id.clone(),
        part_index,
        instance_generation: admission.instance_generation,
        target: admission.reply_target.clone(),
        text,
        attachment_handles,
        sealed_context_handle: inbox.reply_context_handle.clone(),
    })
}
