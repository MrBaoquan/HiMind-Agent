//! Freeze chat control and context replies and reauthorize their exact outbound intent.

use super::channel_records::{
    require_live_lease, ChannelDeliveryAuthorization, ChannelDeliveryIntent, ChannelDeliveryRecord,
    ChannelReceiverLease,
};
use super::channel_session_profiles::{
    read_owned_profile, PersonalChatChannelRoutePin, PersonalChatExecutionScope,
};
use super::channel_workspace_grants::{WorkspaceGrantRef, WorkspaceOperationClass};
use super::personal_chat_selection::{
    require_selectable_profile, resolve_workspace_scope, save_selection, select_by_short_id,
    selected_profile_before, workspace_scope_is_current,
};
use super::personal_turn_control::{
    admit_control, check_stop_reference, control_command, denied_control, exact_terminal,
    live_control, parse_new_command, parse_switch_command, persisted_event, read_ref,
    NewChatProvider, PersonalControlCommand, PersonalStopStatus, CONTROL_UNAVAILABLE,
};
use super::LocalRunLedger;
use crate::channels::contracts::{inbound_request_id, AdmittedRequest, ChannelAction};
use crate::channels::registry::ProviderRegistry;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub(crate) const DELIVERY_PREFIX: &str = "imturn-";
pub(crate) const DELIVERY_STILL_AUTHORIZED: &str = "CHANNEL_TURN_DELIVERY_STILL_AUTHORIZED";
const OTHER_SESSIONS_LIMIT: usize = 4;
const WORKSPACE_UNAVAILABLE: &str = "工作区授权已失效或不可用。请在桌面个人微信设置重新确认授权。";

pub(super) fn migrate(cx: &Connection) -> Result<()> {
    cx.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_turn_replies (
            request_id TEXT PRIMARY KEY REFERENCES channel_admissions(request_id),
            text TEXT NOT NULL CHECK(length(text) BETWEEN 1 AND 256)
         );",
    )?;
    Ok(())
}

pub(crate) enum PersonalTurnReply {
    Active(String),
    NoActive,
    Stop,
}

pub(crate) struct WeixinChatCreation {
    pub request_id: String,
    pub installation_id: String,
    pub local_principal_id: String,
    pub route: PersonalChatChannelRoutePin,
    pub provider_id: String,
    pub scope: Option<PersonalChatExecutionScope>,
}

pub(crate) enum WeixinChatCreationOutcome<'a> {
    Created(&'a str),
    WorkspaceUnavailable,
    ModelSourceRequired,
    Unavailable,
    Unconfirmed,
}

fn weixin_chat_create_request_id(request: &AdmittedRequest) -> String {
    format!(
        "personal-weixin-new-{:x}",
        Sha256::digest(request.request_id.as_bytes())
    )
}

impl PersonalTurnReply {
    fn text(&self, status: PersonalStopStatus, can_stop: bool) -> String {
        match self {
            Self::Active(reference) if can_stop => active_stop_text(reference),
            Self::Active(_) => {
                "对话正在生成。要从微信停止，请在桌面个人微信设置中允许停止，再发送 /turn。".into()
            }
            Self::NoActive => "当前没有运行中的对话轮次。".into(),
            Self::Stop => match status {
                PersonalStopStatus::Stopped => "这一轮已停止。".into(),
                PersonalStopStatus::Ended => "这一轮已经结束。".into(),
                PersonalStopStatus::Unconfirmed => "停止结果待确认。".into(),
            },
        }
    }
}

fn active_stop_text(reference: &str) -> String {
    format!("停止当前这一轮可发送 /stop {reference}，5 分钟内有效。")
}

impl LocalRunLedger {
    pub(crate) fn prepare_weixin_chat_creation(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<Option<WeixinChatCreation>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (request, paired_profile) = admit_control(
            self,
            &tx,
            providers,
            lease,
            event_id,
            PersonalControlCommand::New,
            now,
        )?;
        if request.provider_id != "weixin" {
            return Err(CONTROL_UNAVAILABLE.into());
        }
        let event = persisted_event(&tx, &lease.instance_id, event_id)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_replies WHERE request_id=?1)",
            [&request.request_id],
            |row| row.get(0),
        )?;
        let creation = if existing {
            None
        } else {
            let command = parse_new_command(&event.text).ok_or(CONTROL_UNAVAILABLE)?;
            let provider_id = match command.provider {
                NewChatProvider::Current => {
                    selected_profile_before(self, &tx, &request)?
                        .unwrap_or(paired_profile)
                        .binding
                        .runtime_provider
                }
                NewChatProvider::Explicit(provider) => provider.to_owned(),
            };
            let scope = match command.workspace_grant {
                None => Some(PersonalChatExecutionScope::ChatOnlyNoWorkspace),
                Some(grant_id) => match resolve_workspace_scope(
                    self,
                    &tx,
                    &request,
                    WorkspaceGrantRef {
                        grant_id: grant_id.into(),
                        revision: 1,
                    },
                    now,
                ) {
                    Ok(scope) => Some(scope),
                    Err(error)
                        if crate::channels::weixin_work::denied_workspace_request(
                            &error.to_string(),
                        ) =>
                    {
                        None
                    }
                    Err(error) => return Err(error),
                },
            };
            Some(WeixinChatCreation {
                request_id: weixin_chat_create_request_id(&request),
                installation_id: request.installation_id,
                local_principal_id: request.local_principal_id,
                route: PersonalChatChannelRoutePin {
                    instance_id: request.instance_id,
                    generation: request.instance_generation,
                },
                provider_id,
                scope,
            })
        };
        tx.commit()?;
        Ok(creation)
    }

    pub(crate) fn finish_weixin_chat_creation(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        outcome: WeixinChatCreationOutcome<'_>,
        now: i64,
    ) -> Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let (request, event) = source_on(&tx, lease, event_id, now)?;
        if request.provider_id != "weixin"
            || control_command(&event.text) != Some(PersonalControlCommand::New)
        {
            return Err(CONTROL_UNAVAILABLE.into());
        }
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_replies WHERE request_id=?1)",
            [&request.request_id],
            |row| row.get(0),
        )?;
        if existing {
            return Ok(());
        }
        let text = match outcome {
            WeixinChatCreationOutcome::Created(session_id) => {
                let profile = require_selectable_profile(self, &tx, &request, session_id)?;
                if profile.create_request_id != weixin_chat_create_request_id(&request) {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
                let scope = &profile.create_binding.scope;
                let expected = parse_new_command(&event.text).ok_or(CONTROL_UNAVAILABLE)?;
                if expected.workspace_grant != workspace_grant_id(scope) {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
                if workspace_scope_is_current(self, &tx, &request, scope, now)? {
                    save_selection(&tx, &request, session_id)?;
                    format!(
                        "已新建并切换到会话 {}（{}）。",
                        session_suffix(session_id),
                        provider_label(&profile.binding.runtime_provider),
                    )
                } else {
                    WORKSPACE_UNAVAILABLE.into()
                }
            }
            WeixinChatCreationOutcome::WorkspaceUnavailable => WORKSPACE_UNAVAILABLE.into(),
            WeixinChatCreationOutcome::ModelSourceRequired => {
                "DeepSeek Harness 的模型来源未就绪。请在此 Agent 的「AI 连接」中检查或登记模型来源，再发 /new deepseek。可用 /context 查看当前会话。".into()
            }
            WeixinChatCreationOutcome::Unavailable => {
                "无法新建会话。请在 Agent 中检查执行器。".into()
            }
            WeixinChatCreationOutcome::Unconfirmed => {
                "会话创建结果待确认。当前会话仍可通过 /context 查看。".into()
            }
        };
        tx.execute(
            "INSERT INTO channel_personal_turn_replies(request_id,text) VALUES(?1,?2)",
            params![request.request_id, text],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn has_personal_turn_reply(&self, request_id: &str) -> Result<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_replies WHERE request_id=?1)",
            [request_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn freeze_personal_turn_reply(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        reply: PersonalTurnReply,
        now: i64,
    ) -> Result<()> {
        let mut cx = self.connection()?;
        let tx = cx.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let (request, event) = source_on(&tx, lease, event_id, now)?;
        let mut status = PersonalStopStatus::Unconfirmed;
        let mut can_stop = false;
        match (&reply, control_command(&event.text)) {
            (PersonalTurnReply::Active(key), Some(PersonalControlCommand::Turn)) => {
                let reference = read_ref(&tx, "query_request_id", &request.request_id)?
                    .ok_or(CONTROL_UNAVAILABLE)?;
                if reference.turn_ref != *key || now >= reference.expires_at {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
                can_stop = request.provider_id != "weixin"
                    || super::weixin_interrupt_grants::can_stop_from_query(&tx, &request)?;
            }
            (PersonalTurnReply::NoActive, Some(PersonalControlCommand::Turn)) => {
                if read_ref(&tx, "query_request_id", &request.request_id)?.is_some() {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
            }
            (PersonalTurnReply::Stop, Some(PersonalControlCommand::Stop)) => {
                let (reference, profile) =
                    check_stop_reference(self, &tx, &request, &event.text, now)?;
                status = exact_terminal(&tx, &reference, &profile)?
                    .unwrap_or(PersonalStopStatus::Unconfirmed);
            }
            _ => return Err(CONTROL_UNAVAILABLE.into()),
        }
        tx.execute(
            "INSERT OR IGNORE INTO channel_personal_turn_replies(request_id,text) VALUES(?1,?2)",
            params![request.request_id, reply.text(status, can_stop)],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn freeze_personal_context_reply(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<()> {
        let mut cx = self.connection()?;
        let tx = cx.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let event = persisted_event(&tx, &lease.instance_id, event_id)?;
        let command = control_command(&event.text)
            .filter(|command| {
                matches!(
                    command,
                    PersonalControlCommand::Context
                        | PersonalControlCommand::List
                        | PersonalControlCommand::Switch
                )
            })
            .ok_or(CONTROL_UNAVAILABLE)?;
        let (request, default_profile) =
            admit_control(self, &tx, providers, lease, event_id, command, now)?;
        let already_frozen: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_replies WHERE request_id=?1)",
            [&request.request_id],
            |row| row.get(0),
        )?;
        if already_frozen {
            tx.commit()?;
            return Ok(());
        }
        let text = if command == PersonalControlCommand::Switch {
            let suffix = parse_switch_command(&event.text).ok_or(CONTROL_UNAVAILABLE)?;
            match select_by_short_id(self, &tx, &request, suffix, now)? {
                Some(target) => format!(
                    "已切换到会话 {suffix}（{}）。之后的新消息会进入此会话。",
                    provider_label(&target.binding.runtime_provider)
                ),
                None => "无法确定该会话或工作区授权已失效。请发送 /list 查看会话。".into(),
            }
        } else {
            let profile = selected_profile_before(self, &tx, &request)?.unwrap_or(default_profile);
            let active_id = &profile.binding.session_id;
            let provider = provider_label(&profile.binding.runtime_provider);
            if command == PersonalControlCommand::List {
                context_list(self, &tx, &request, active_id, provider)?
            } else {
                let suffix = session_suffix(active_id);
                let scope = &profile.create_binding.scope;
                let workspace = match scope {
                    PersonalChatExecutionScope::ChatOnlyNoWorkspace => "未绑定".into(),
                    PersonalChatExecutionScope::Workspace {
                        canonical_root,
                        access,
                        ..
                    } if workspace_scope_is_current(self, &tx, &request, scope, now)? => {
                        let name = std::path::Path::new(canonical_root)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("已授权工作区")
                            .chars()
                            .filter(|character| !character.is_control())
                            .take(40)
                            .collect::<String>();
                        let access = match access {
                            WorkspaceOperationClass::ReadOnly => "只读任务",
                            WorkspaceOperationClass::CandidateOnly => "仅写入候选副本",
                        };
                        format!("{name}（{access}）")
                    }
                    PersonalChatExecutionScope::Workspace { .. } => "授权已失效".into(),
                };
                format!(
                    "会话：个人微信对话（{suffix}）\n执行器：{provider}\n工作区：{workspace}\n会话权限：仅聊天"
                )
            }
        };
        tx.execute(
            "INSERT OR IGNORE INTO channel_personal_turn_replies(request_id,text) VALUES(?1,?2)",
            params![request.request_id, text],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn reserve_personal_turn_reply(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<()> {
        let mut cx = self.connection()?;
        let tx = cx.transaction()?;
        require_live_lease(&tx, lease, now)?;
        let intent = reply_intent_on(self, &tx, lease, event_id, now)?;
        tx.commit()?;
        self.reserve_channel_delivery(&intent)?;
        Ok(())
    }

    pub(crate) fn begin_personal_turn_delivery(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        stamp: i64,
        only_reject: bool,
    ) -> Result<ChannelDeliveryRecord> {
        self.begin_channel_delivery_checked(
            lease,
            stamp,
            &pending.intent.delivery_id,
            pending.attempts,
            |tx, record| {
                let expected =
                    reply_intent_on(self, tx, lease, &record.intent.source_event_id, stamp);
                match expected {
                    Ok(intent) if intent == record.intent && only_reject => {
                        Err(DELIVERY_STILL_AUTHORIZED.into())
                    }
                    Ok(intent) if intent == record.intent => {
                        Ok(ChannelDeliveryAuthorization::Submit)
                    }
                    Ok(_) => Ok(ChannelDeliveryAuthorization::NoLongerAuthorized),
                    Err(error) if denied_control(error.to_string().as_str()) => {
                        Ok(ChannelDeliveryAuthorization::NoLongerAuthorized)
                    }
                    Err(error) => Err(error),
                }
            },
        )
    }
}

fn provider_label(provider_id: &str) -> &'static str {
    crate::session_service::personal_chat::supported_execution_providers()
        .into_iter()
        .find_map(|(id, label)| (id == provider_id).then_some(label))
        .unwrap_or("未知执行器")
}

fn workspace_grant_id(scope: &PersonalChatExecutionScope) -> Option<&str> {
    match scope {
        PersonalChatExecutionScope::Workspace { grant, .. } => Some(&grant.grant_id),
        PersonalChatExecutionScope::ChatOnlyNoWorkspace => None,
    }
}

fn session_suffix(session_id: &str) -> &str {
    session_id.rsplit('-').next().unwrap_or("")
}

fn context_list(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    request: &AdmittedRequest,
    active_session_id: &str,
    active_provider_label: &str,
) -> Result<String> {
    let mut statement = tx.prepare(
        "SELECT p.session_id FROM managed_personal_chat_profiles p
         JOIN managed_sessions s ON s.session_id=p.session_id
         WHERE p.installation_id=?1 AND p.local_principal_id=?2
           AND (p.session_id=?5 OR (p.channel_instance_id=?3 AND p.channel_route_generation=?4))
           AND p.session_id<>?6
         ORDER BY s.updated_at DESC, s.session_id
         LIMIT ?7",
    )?;
    let rows = statement.query_map(
        params![
            request.installation_id,
            request.local_principal_id,
            request.instance_id,
            request.instance_generation,
            request.managed_session_id,
            active_session_id,
            OTHER_SESSIONS_LIMIT
        ],
        |row| row.get::<_, String>(0),
    )?;
    let mut lines = vec![format!(
        "微信会话\n{}  {}（当前）",
        session_suffix(active_session_id),
        active_provider_label
    )];
    for row in rows {
        let id = row?;
        let profile = read_owned_profile(
            ledger,
            tx,
            &id,
            &request.installation_id,
            &request.local_principal_id,
        )?
        .ok_or(CONTROL_UNAVAILABLE)?;
        lines.push(format!(
            "{}  {}",
            session_suffix(&id),
            provider_label(&profile.binding.runtime_provider)
        ));
    }
    Ok(lines.join("\n"))
}

fn source_on(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    event_id: &str,
    now: i64,
) -> Result<(
    crate::channels::contracts::AdmittedRequest,
    crate::channels::contracts::InboundEvent,
)> {
    let event = persisted_event(tx, &lease.instance_id, event_id)?;
    let action = control_command(&event.text)
        .ok_or(CONTROL_UNAVAILABLE)?
        .action();
    let request_id = inbound_request_id(&lease.instance_id, event_id)?;
    let source = live_control(tx, &request_id, action, now)?;
    if source.instance_id != lease.instance_id
        || source.instance_generation != lease.generation
        || source.external_event_id != event_id
        || event.instance_id != lease.instance_id
        || event.generation != lease.generation
        || event.external_event_id != event_id
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    Ok((source, event))
}

fn reply_intent_on(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    event_id: &str,
    now: i64,
) -> Result<ChannelDeliveryIntent> {
    let (request, event) = source_on(tx, lease, event_id, now)?;
    if request.action == ChannelAction::Interrupt {
        check_stop_reference(ledger, tx, &request, &event.text, now)?;
    }
    let (text, context): (String, Option<String>) = tx
        .query_row(
            "SELECT r.text,c.context_handle FROM channel_personal_turn_replies r
         JOIN channel_inbox i ON i.request_id=r.request_id
         LEFT JOIN channel_inbox_reply_contexts c USING(instance_id,external_event_id)
         WHERE r.request_id=?1",
            [&request.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(CONTROL_UNAVAILABLE)?;
    if control_command(&event.text) == Some(PersonalControlCommand::Context)
        && !text.ends_with("\n工作区：授权已失效\n会话权限：仅聊天")
    {
        if let Some(profile) = selected_profile_before(ledger, tx, &request)? {
            if !workspace_scope_is_current(
                ledger,
                tx,
                &request,
                &profile.create_binding.scope,
                now,
            )? {
                return Err(CONTROL_UNAVAILABLE.into());
            }
        }
    }
    if let Some(reference) = read_ref(tx, "query_request_id", &request.request_id)? {
        if now >= reference.expires_at
            || (request.provider_id == "weixin"
                && text == active_stop_text(&reference.turn_ref)
                && !super::weixin_interrupt_grants::can_stop_from_query(tx, &request)?)
        {
            return Err(CONTROL_UNAVAILABLE.into());
        }
    }
    let context = context.ok_or(CONTROL_UNAVAILABLE)?;
    let id = format!(
        "{DELIVERY_PREFIX}{:x}",
        Sha256::digest(request.request_id.as_bytes())
    );
    Ok(ChannelDeliveryIntent {
        delivery_id: id.clone(),
        client_message_id: id,
        source_event_id: request.external_event_id,
        part_index: 0,
        instance_generation: request.instance_generation,
        target: request.reply_target,
        text,
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(context),
    })
}
