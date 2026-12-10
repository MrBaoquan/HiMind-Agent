//! Desktop-only projection of messages admitted by an approved stream.
use super::{reply_drafts, subscriptions, subscriptions_path, Scope, Subscription, ENTRY};
use crate::capability::plugin::{self, PluginRegistryItem};
use crate::store::local_runs::desktop_im_inbox::{
    InboxScope, OutcomeRef, StreamNotice, UnreadSummary,
};
use crate::store::local_runs::LocalRunLedger;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PAGE_SIZE: usize = 50;

pub(super) fn scope<'a>(record: &'a Subscription, scope: &'a Scope) -> Result<InboxScope<'a>> {
    Ok(InboxScope {
        instance_id: &record.id,
        provider: &record.contract.connector_id,
        account: scope.account_key()?,
        kind: scope.kind,
        routes: &scope.routes,
    })
}

fn current_records() -> Result<BTreeMap<String, Subscription>> {
    Ok(subscriptions(&subscriptions_path())?
        .into_iter()
        .filter(|(_, record)| {
            (record.contract.reply_drafts || record.contract.scopes.iter().any(Scope::account_wide))
                && record.approved().is_ok()
        })
        .collect())
}

fn scopes(records: &BTreeMap<String, Subscription>) -> Result<Vec<InboxScope<'_>>> {
    records
        .values()
        .flat_map(|record| {
            record
                .contract
                .scopes
                .iter()
                .map(move |route| scope(record, route))
        })
        .collect()
}

pub(crate) fn unread() -> Result<UnreadSummary> {
    let records = current_records()?;
    LocalRunLedger::open_default_best_effort()?.desktop_im_unread(&scopes(&records)?)
}

#[derive(Serialize)]
pub(crate) struct MessagePage {
    messages: Vec<StreamNotice>,
    next_before: Option<i64>,
}

pub(crate) fn page(before: Option<i64>) -> Result<MessagePage> {
    let records = current_records()?;
    let mut messages = LocalRunLedger::open_default_best_effort()?.desktop_im_page(
        &scopes(&records)?,
        before,
        PAGE_SIZE + 1,
    )?;
    let more = messages.len() > PAGE_SIZE;
    messages.truncate(PAGE_SIZE);
    let next_before = messages.last().filter(|_| more).map(|notice| notice.row_id);
    Ok(MessagePage {
        messages,
        next_before,
    })
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Destination {
    Message,
    Pending,
    Reply,
    WorkItem,
}

#[derive(Deserialize)]
struct BusinessOutcome {
    #[serde(flatten)]
    source: OutcomeRef,
    #[serde(default)]
    feedback_id: Option<String>,
    #[serde(default)]
    work_item_id: Option<String>,
    #[serde(default)]
    pending: bool,
    #[serde(default)]
    reply: bool,
}

#[derive(Serialize)]
struct MessageOutcome {
    #[serde(flatten)]
    message: StreamNotice,
    pending: bool,
    reply: bool,
    work_item: bool,
}

#[derive(Serialize)]
pub(crate) struct Outcomes {
    outcomes: Vec<MessageOutcome>,
    partial: bool,
}

fn status_capability(record: &Subscription, plugin: &PluginRegistryItem) -> Option<String> {
    let id = format!("{}.status", record.contract.organizer.as_ref()?);
    plugin
        .capabilities
        .iter()
        .any(|cap| {
            cap.id == id
                && cap.risk_level == "read_only"
                && cap.availability == "local"
                && !cap.broker_export
                && cap.broker_write_scope.is_none()
                && cap.timeout_seconds <= 10
        })
        .then_some(id)
}

fn owner_ids(record: &Subscription) -> Result<(&str, &str)> {
    Ok(record
        .owner
        .split_once('/')
        .ok_or("CHANNEL_STREAM_OWNER_INVALID")?)
}

fn status(record: &Subscription, ids: &[&str]) -> Result<Option<Vec<BusinessOutcome>>> {
    let (owner, view) = owner_ids(record)?;
    let (plugin, view, _) =
        plugin::plugin_view_entry(owner, view)?.ok_or("CHANNEL_STREAM_OWNER_UNAVAILABLE")?;
    if !view.external_capabilities.iter().any(|cap| cap == ENTRY)
        || !plugin
            .permissions
            .iter()
            .any(|cap| cap == super::ORGANIZE_PERMISSION)
    {
        return Err("CHANNEL_STREAM_OWNER_UNAVAILABLE".into());
    }
    let Some(capability) = status_capability(record, &plugin) else {
        return Ok(None);
    };
    let check = || super::ensure_current(&subscriptions_path(), record);
    let result = plugin::invoke_plugin_capability_checked(
        &plugin,
        &capability,
        json!({"subscription_ids":ids}),
        None,
        &[("HIMIND_CHANNEL_ORGANIZER".into(), capability.clone())],
        false,
        Some(&check),
    )?;
    let rows: Vec<BusinessOutcome> = serde_json::from_value(result)?;
    Ok(Some(rows))
}

pub(crate) fn outcomes() -> Result<Outcomes> {
    let records = current_records()?;
    let scoped = scopes(&records)?;
    let ledger = LocalRunLedger::open_default_best_effort()?;
    let mut result = Outcomes {
        outcomes: Vec::new(),
        partial: false,
    };
    let mut by_owner = BTreeMap::<_, Vec<&str>>::new();
    for record in records
        .values()
        .filter(|record| !record.contract.reply_drafts)
    {
        by_owner
            .entry((&record.owner, &record.contract.organizer))
            .or_default()
            .push(&record.id);
    }
    let mut draft_sources = Vec::new();
    for record in records.values() {
        for route in &record.contract.scopes {
            if !record.contract.reply_drafts && !route.account_mentions {
                continue;
            }
            for message in ledger.list_channel_stream_entries(&record.id, route, PAGE_SIZE)? {
                if reply_drafts::projection(
                    &ledger,
                    &record.owner,
                    &record.contract.connector_id,
                    &record.id,
                    route,
                    &message,
                )?
                .is_some_and(|draft| draft.needs_review())
                {
                    draft_sources.push(OutcomeRef {
                        subscription_id: record.id.clone(),
                        request_id: message.request_id,
                    });
                }
            }
        }
    }
    let mut outcomes: HashMap<_, _> = ledger
        .desktop_im_find(&scoped, &draft_sources)?
        .into_iter()
        .map(|message| {
            (
                message.row_id,
                MessageOutcome {
                    message,
                    pending: false,
                    reply: true,
                    work_item: false,
                },
            )
        })
        .collect();
    for ids in by_owner.values() {
        let Some(record) = records.get(ids[0]) else {
            continue;
        };
        let rows = match status(record, ids) {
            Ok(Some(rows)) => rows,
            _ => {
                result.partial = true;
                continue;
            }
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|row| ids.contains(&row.source.subscription_id.as_str()))
            .collect();
        let sources: Vec<_> = rows.iter().map(|row| row.source.clone()).collect();
        let messages: HashMap<_, _> = ledger
            .desktop_im_find(&scoped, &sources)?
            .into_iter()
            .map(|message| (message.request_id.clone(), message))
            .collect();
        for row in rows {
            if let Some(message) = messages
                .get(&row.source.request_id)
                .filter(|message| message.instance_id == row.source.subscription_id)
            {
                let outcome = outcomes
                    .entry(message.row_id)
                    .or_insert_with(|| MessageOutcome {
                        message: message.clone(),
                        pending: false,
                        reply: false,
                        work_item: false,
                    });
                outcome.pending |= row.pending && row.feedback_id.is_some();
                outcome.reply |= row.reply && row.feedback_id.is_some();
                outcome.work_item |= row.work_item_id.is_some();
            }
        }
    }
    result.outcomes = outcomes.into_values().collect();
    result
        .outcomes
        .sort_by_key(|row| std::cmp::Reverse(row.message.row_id));
    Ok(result)
}

#[derive(Clone, Serialize)]
pub(crate) struct Location {
    pub subscription_id: String,
    pub request_id: String,
    pub destination: Destination,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

pub(crate) fn locate(
    request_id: &str,
    destination: Destination,
) -> Result<(String, String, Location)> {
    crate::channels::contracts::require_identifier("REQUEST_ID", request_id)?;
    let records = current_records()?;
    let ledger = LocalRunLedger::open_default_best_effort()?;
    let message = ledger
        .desktop_im_source(&scopes(&records)?, request_id)?
        .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
    let record = &records[&message.instance_id];
    let (owner, view) = owner_ids(record)?;
    let draft_needs_review = if destination == Destination::Reply
        && (record.contract.reply_drafts
            || record
                .contract
                .scopes
                .iter()
                .any(|scope| scope.account_mentions))
    {
        let (kind, entry) = ledger
            .channel_stream_entry(&record.id, request_id)?
            .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
        let draft = record
            .contract
            .scopes
            .iter()
            .find(|route| {
                (record.contract.reply_drafts || route.account_mentions)
                    && route.kind == kind
                    && route.allows(&entry.conversation_id, &entry.sender_id)
            })
            .map(|route| {
                reply_drafts::projection(
                    &ledger,
                    &record.owner,
                    &record.contract.connector_id,
                    &record.id,
                    route,
                    &entry,
                )
            })
            .transpose()?
            .flatten();
        draft.is_some_and(|draft| draft.needs_review())
    } else {
        false
    };
    if destination == Destination::Reply && record.contract.reply_drafts && !draft_needs_review {
        return Err("CHANNEL_STREAM_OUTCOME_CHANGED".into());
    }
    let reference = if draft_needs_review || destination == Destination::Message {
        None
    } else {
        let matched = status(record, &[&record.id])?
            .unwrap_or_default()
            .into_iter()
            .find(|row| {
                row.source.request_id == request_id && row.source.subscription_id == record.id
            })
            .ok_or("CHANNEL_STREAM_OUTCOME_CHANGED")?;
        let reference = match destination {
            Destination::Pending if matched.pending => matched.feedback_id,
            Destination::Reply if matched.reply => matched.feedback_id,
            Destination::WorkItem => matched.work_item_id,
            _ => None,
        }
        .ok_or("CHANNEL_STREAM_OUTCOME_CHANGED")?;
        crate::channels::contracts::require_identifier("OUTCOME_REFERENCE", &reference)?;
        Some(reference)
    };
    super::ensure_current(&subscriptions_path(), record)?;
    Ok((
        owner.into(),
        view.into(),
        Location {
            subscription_id: record.id.clone(),
            request_id: request_id.into(),
            destination,
            reference,
        },
    ))
}

// The receiver and desktop may run in separate processes. A brief, read-only
// summary poll can reconcile both a missed wake-up and a restarted desktop.
pub(crate) const UI_REFRESH_EVENT: &str = "desktop-im-inbox-changed";
