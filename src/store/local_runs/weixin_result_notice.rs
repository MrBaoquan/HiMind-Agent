//! Deliver the host's published Mission result to its original Weixin route.
use super::{
    ChannelDeliveryIntent, ChannelDeliveryRecord, ChannelDeliveryState, ChannelReceiverLease,
    DeliveryLane, StoreResult,
};
use crate::channels::{contracts::ChannelRealm, local_identity::LocalChannelIdentity};
use crate::mission::MissionStore;
use crate::scheduler::scheduled_mission::{self, WeixinNotice};
use crate::store::local_runs::{
    personal_mission_request_store::{
        revalidate_personal_mission_request_on, NATIVE_SOURCE_CLIENT,
    },
    LocalRunLedger,
};
use crate::workspace_registry::Registry;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) const DELIVERY_PREFIX: &str = "imtaskresult-v1-";
const PAGE_SIZE: usize = 12;
const SCHEDULE_PREFIX: &str = "schedule-notice:";

impl LocalRunLedger {
    pub(crate) fn enqueue_weixin_candidate_results(
        &self,
        lease: &ChannelReceiverLease,
        owner: &LocalChannelIdentity,
        cursor: &mut i64,
        now: i64,
    ) -> StoreResult<bool> {
        self.validate_channel_receiver(lease, now)?;
        let connection = self.connection()?;
        let mut scan = connection.prepare(
            "SELECT a.rowid,a.request_id FROM channel_admissions a
             JOIN channel_personal_mission_requests m ON m.request_id=a.request_id
             JOIN channel_personal_workspace_grants g ON g.grant_id=m.grant_id
             WHERE a.instance_id=?1 AND a.rowid>?2 AND m.mission_id IS NOT NULL
               AND g.revoked_at IS NULL AND g.revision=m.grant_revision
               AND json_extract(a.record_json,'$.instance_generation')=?3
               AND json_extract(m.intent_json,'$.source_client')=?4
             ORDER BY a.rowid LIMIT ?5",
        )?;
        let candidates = scan
            .query_map(
                params![
                    lease.instance_id,
                    *cursor,
                    lease.generation,
                    NATIVE_SOURCE_CLIENT,
                    PAGE_SIZE
                ],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if candidates.is_empty() {
            *cursor = 0;
            return Ok(false);
        }
        let missions = MissionStore::open_default()?;
        let registry = Registry::load()?;
        let mut queued = false;
        for (row, request_id) in &candidates {
            *cursor = *row;
            if let Some(intent) =
                reconstruct(self, &missions, &registry, lease, owner, request_id, now)?
            {
                queued |= self
                    .reserve_channel_delivery_for(&intent, DeliveryLane::MissionResult)?
                    .0;
            }
        }
        if candidates.len() < PAGE_SIZE {
            *cursor = 0;
        }
        Ok(queued)
    }

    pub(crate) fn pending_weixin_result_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<Option<ChannelDeliveryRecord>> {
        self.pending_host_notice_delivery(lease, now, DELIVERY_PREFIX)
    }

    pub(crate) fn enqueue_weixin_schedule_results(
        &self,
        lease: &ChannelReceiverLease,
        owner: &LocalChannelIdentity,
        cursor: &mut i64,
        now: i64,
    ) -> StoreResult<bool> {
        self.validate_channel_receiver(lease, now)?;
        let batch =
            scheduled_mission::weixin_notices(&lease.instance_id, lease.generation, *cursor)?;
        let mut queued = false;
        for (row, item) in &batch {
            *cursor = *row;
            let Some(notice) = item else { continue };
            if self
                .channel_delivery(&scheduled_delivery_id(&notice.notice_id))?
                .is_some()
            {
                continue;
            }
            if let Some(intent) = scheduled_intent(self, lease, owner, notice, None, now)? {
                queued |= self
                    .reserve_channel_delivery_for(&intent, DeliveryLane::MissionResult)?
                    .0;
            }
        }
        if batch.len() < PAGE_SIZE {
            *cursor = 0;
        }
        Ok(queued)
    }
}

pub(crate) fn authorize(
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    pending: &ChannelDeliveryRecord,
    now: i64,
) -> StoreResult<Option<ChannelDeliveryIntent>> {
    if let Some(notice_id) = pending.intent.source_event_id.strip_prefix(SCHEDULE_PREFIX) {
        let Some(notice) = scheduled_mission::weixin_notice(notice_id)? else {
            return Ok(None);
        };
        return scheduled_intent(
            ledger,
            lease,
            owner,
            &notice,
            pending.intent.sealed_context_handle.as_deref(),
            now,
        );
    }
    reconstruct(
        ledger,
        &MissionStore::open_default()?,
        &Registry::load()?,
        lease,
        owner,
        &pending.intent.source_event_id,
        now,
    )
}

fn scheduled_delivery_id(notice_id: &str) -> String {
    format!(
        "{DELIVERY_PREFIX}{:x}",
        Sha256::digest(notice_id.as_bytes())
    )
}

/// Provider evidence for schedule history. Keep the route and payload private.
#[derive(serde::Serialize)]
pub(crate) struct ScheduledDeliveryStatus {
    delivery_id: String,
    pub(crate) state: ChannelDeliveryState,
    attempts: u64,
    failure_code: Option<String>,
}

pub(crate) fn scheduled_delivery_status(
    ledger_path: &Path,
    notice_id: &str,
) -> StoreResult<Option<ScheduledDeliveryStatus>> {
    if !ledger_path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(ledger_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='channel_deliveries' AND type='table')",
        [],
        |row| row.get(0),
    )?;
    if !installed {
        return Ok(None);
    }
    let delivery_id = scheduled_delivery_id(notice_id);
    let Some(record) = super::read_delivery(&db, &delivery_id)? else {
        return Ok(None);
    };
    if record.intent.delivery_id != delivery_id
        || record.intent.source_event_id.strip_prefix(SCHEDULE_PREFIX) != Some(notice_id)
    {
        return Err("WEIXIN_SCHEDULE_DELIVERY_IDENTITY_MISMATCH".into());
    }
    Ok(Some(ScheduledDeliveryStatus {
        delivery_id,
        state: record.state,
        attempts: record.attempts,
        failure_code: record.failure_code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{ChannelInstance, ChannelRealm, ReplyTarget};
    use crate::store::local_runs::channel_records::ChannelDeliveryOutcome;
    use std::fs;

    #[test]
    fn scheduled_delivery_projection_tracks_the_stable_attempt_without_exposing_route() {
        let root = std::env::temp_dir().join(format!(
            "himind-scheduled-delivery-status-{}-{}",
            std::process::id(),
            rand::random::<u128>()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("local-runs.sqlite3");
        let ledger = LocalRunLedger::new(&path);
        let instance = ChannelInstance {
            instance_id: "status-instance".into(),
            installation_id: "status-installation".into(),
            provider_id: "weixin".into(),
            external_account_id: "status-account".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: true,
            credential_handle: Some("sealed-status-credential".into()),
        };
        ledger.register_channel_instance(&instance).unwrap();
        let notice_id = "scheduled-weixin-status-fixture";
        let delivery_id = scheduled_delivery_id(notice_id);
        let intent = ChannelDeliveryIntent {
            delivery_id: delivery_id.clone(),
            client_message_id: delivery_id.clone(),
            source_event_id: format!("{SCHEDULE_PREFIX}{notice_id}"),
            part_index: 0,
            instance_generation: 1,
            target: ReplyTarget {
                instance_id: instance.instance_id.clone(),
                external_conversation_id: "private-conversation".into(),
                external_thread_id: None,
                external_recipient_id: "private-recipient".into(),
            },
            text: "private notification body".into(),
            attachment_handles: Vec::new(),
            sealed_context_handle: Some("sealed-private-context".into()),
        };
        assert!(scheduled_delivery_status(&path, notice_id)
            .unwrap()
            .is_none());
        assert!(
            ledger
                .reserve_channel_delivery_for(&intent, DeliveryLane::MissionResult)
                .unwrap()
                .0
        );
        let pending = scheduled_delivery_status(&path, notice_id)
            .unwrap()
            .unwrap();
        assert_eq!(pending.state, ChannelDeliveryState::Pending);
        assert_eq!(pending.attempts, 0);

        let lease = ledger
            .acquire_channel_receiver(&instance.instance_id, 1, "status-receiver", 100, 30)
            .unwrap();
        let claim = ledger
            .begin_weixin_result_delivery(
                &lease,
                101,
                &ledger.channel_delivery(&delivery_id).unwrap().unwrap(),
                true,
            )
            .unwrap();
        assert_eq!(claim.state, ChannelDeliveryState::Sending);
        assert_eq!(
            scheduled_delivery_status(&path, notice_id)
                .unwrap()
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
        ledger
            .finish_channel_delivery(
                &delivery_id,
                claim.attempts,
                &ChannelDeliveryOutcome::Unknown {
                    code: "WEIXIN_SEND_RATE_LIMIT_UNCONFIRMED".into(),
                },
                102,
            )
            .unwrap();
        let recovered = scheduled_delivery_status(&path, notice_id)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.state, ChannelDeliveryState::Unknown);
        assert_eq!(recovered.attempts, 1);
        assert_eq!(
            recovered.failure_code.as_deref(),
            Some("WEIXIN_SEND_RATE_LIMIT_UNCONFIRMED")
        );
        let projection = serde_json::to_string(&recovered).unwrap();
        for private in [
            "private-conversation",
            "private-recipient",
            "private notification body",
        ] {
            assert!(!projection.contains(private));
        }
        assert_eq!(
            ledger
                .channel_delivery(&delivery_id)
                .unwrap()
                .unwrap()
                .intent,
            intent
        );
    }
}

pub(in crate::store::local_runs) fn scheduled_intent(
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    notice: &WeixinNotice,
    context: Option<&str>,
    now: i64,
) -> StoreResult<Option<ChannelDeliveryIntent>> {
    if notice.instance_id != lease.instance_id || notice.generation != lease.generation {
        return Ok(None);
    }
    let mut connection = ledger.connection()?;
    let tx = connection.transaction()?;
    super::require_live_lease(&tx, lease, now)?;
    let bound: Option<(String, String)> = tx
        .query_row(
            "SELECT a.request_id,c.context_handle FROM channel_admissions a
         JOIN channel_inbox i ON i.request_id=a.request_id
         JOIN channel_inbox_reply_contexts c ON c.instance_id=i.instance_id
            AND c.external_event_id=i.external_event_id
         WHERE a.instance_id=?1 AND json_extract(a.record_json,'$.instance_generation')=?2
           AND json_extract(a.record_json,'$.installation_id')=?3
           AND json_extract(a.record_json,'$.local_principal_id')=?4
           AND (?5 IS NULL OR c.context_handle=?5)
           AND json_extract(a.record_json,'$.action') IN ('chat','query')
         ORDER BY i.rowid DESC LIMIT 1",
            params![
                lease.instance_id,
                lease.generation,
                owner.installation_id,
                owner.local_principal_id,
                context
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((request_id, context)) = bound else {
        return Ok(None);
    };
    let route = match super::super::channel_bindings::revalidate_channel_admission_on(
        &tx,
        &request_id,
        now,
    ) {
        Ok(route) => route,
        Err(error)
            if crate::channels::weixin_work::denied_workspace_request(&error.to_string()) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    if route.provider_id != "weixin"
        || route.realm != ChannelRealm::Personal
        || route.instance_id != lease.instance_id
        || route.instance_generation != lease.generation
        || route.reply_target.external_thread_id.is_some()
        || route.delegated_user_id.is_some()
        || route.workspace_ref.is_some()
    {
        return Ok(None);
    }
    let current_endpoint = super::super::channel_bindings::read_endpoint(
        &tx,
        &lease.instance_id,
        &route.reply_target.external_conversation_id,
        None,
        &route.reply_target.external_recipient_id,
    )?;
    let Some(endpoint) = current_endpoint else {
        return Ok(None);
    };
    // A selected chat can change independently of the verified sender's endpoint.
    if endpoint.instance_id != route.reply_target.instance_id
        || endpoint.revision != route.endpoint_revision
        || endpoint.principal_binding_id != route.principal_binding_id
        || endpoint.principal_binding_revision != route.principal_binding_revision
        || endpoint.realm != route.realm
        || endpoint.workspace_ref != route.workspace_ref
    {
        return Ok(None);
    }
    let id = scheduled_delivery_id(&notice.notice_id);
    let (summary, next_step) = if notice.read_only {
        (
            "定时只读检查已完成，复核结果已发布。",
            "请在桌面任务详情查看验收记录。",
        )
    } else {
        (
            "定时任务已验收，候选结果已发布。",
            "请在桌面任务详情查看差异、检查和产物。",
        )
    };
    Ok(Some(ChannelDeliveryIntent {
        client_message_id: id.clone(),
        delivery_id: id,
        source_event_id: format!("{SCHEDULE_PREFIX}{}", notice.notice_id),
        part_index: 0,
        instance_generation: lease.generation,
        target: route.reply_target,
        text: format!(
            "{summary}\n任务 {}\n触发 {}\n{next_step}",
            notice.mission_id, notice.occurrence_id
        ),
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(context),
    }))
}

fn reconstruct(
    ledger: &LocalRunLedger,
    missions: &MissionStore,
    registry: &Registry,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    request_id: &str,
    now: i64,
) -> StoreResult<Option<ChannelDeliveryIntent>> {
    let mut connection = ledger.connection()?;
    let tx = connection.transaction()?;
    super::require_live_lease(&tx, lease, now)?;
    let (request, route) =
        match revalidate_personal_mission_request_on(ledger, &tx, owner, registry, request_id, now)
        {
            Ok(pair) => pair,
            Err(error)
                if crate::channels::weixin_work::denied_workspace_request(&error.to_string()) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        };
    if route.provider_id != "weixin"
        || route.realm != ChannelRealm::Personal
        || route.instance_id != lease.instance_id
        || route.instance_generation != lease.generation
        || route.reply_target.external_thread_id.is_some()
        || request
            .frozen_intent()?
            .is_none_or(|intent| intent.source_client != NATIVE_SOURCE_CLIENT)
    {
        return Ok(None);
    }
    let Some(mission_id) = request.mission_id.as_deref() else {
        return Ok(None);
    };
    let Some((event_id, result)) = missions.personal_candidate_publication(mission_id)? else {
        return Ok(None);
    };
    if result["schema_version"] != "scheduled_mission_result.v1"
        || result["mission_status"] != "completed"
        || result["mission_id"] != mission_id
        || result["occurrence_id"] != request_id
    {
        return Err("verified Mission result identity mismatch".into());
    }
    let context: Option<String> = tx
        .query_row(
            "SELECT context_handle FROM channel_inbox_reply_contexts
         WHERE instance_id=?1 AND external_event_id=?2",
            params![lease.instance_id, route.external_event_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(context) = context else {
        return Ok(None);
    };
    let identity = serde_json::to_vec(&(
        request_id,
        mission_id,
        &event_id,
        &request.grant.grant_id,
        request.grant.revision,
        route.principal_binding_revision,
        route.endpoint_revision,
        lease.generation,
        0u32,
    ))?;
    let id = format!("{DELIVERY_PREFIX}{:x}", Sha256::digest(identity));
    let checks = result["checks"]
        .as_array()
        .ok_or("verified Mission result has no checks")?;
    let artifacts = result["artifacts"]
        .as_array()
        .ok_or("verified Mission result has no artifacts")?;
    if checks.is_empty() || artifacts.is_empty() {
        return Err("verified Mission result has incomplete delivery evidence".into());
    }
    Ok(Some(ChannelDeliveryIntent {
        client_message_id: id.clone(),
        delivery_id: id,
        source_event_id: request_id.to_owned(),
        part_index: 0,
        instance_generation: lease.generation,
        target: route.reply_target,
        text: format!(
            "开发任务已验收，候选结果已发布。{} 项任务通过独立复核，桌面可查看 {} 个产物和检查记录。\n查询：/status {}",
            checks.len(), artifacts.len(), request.managed_ref,
        ),
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(context),
    }))
}
