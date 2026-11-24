//! Admit persisted personal text to the host's chat or Mission query flow.

use super::{contracts::AdmittedRequest, registry::ProviderRegistry};
use crate::store::local_runs::{
    channel_records::{ChannelInboxRecord, ChannelReceiverLease},
    personal_mission_query::{parse_files_command, parse_status_command},
    personal_mission_request_store::PersonalInboxPurpose,
    LocalRunLedger,
};

#[derive(Debug)]
pub(crate) enum PersonalText {
    Chat(AdmittedRequest),
    Status {
        admission: AdmittedRequest,
        mission_ref: String,
    },
    Files {
        admission: AdmittedRequest,
        mission_ref: String,
    },
    /// A fixed operation using a separately granted, versioned workspace.
    Index {
        grant_id: String,
    },
    Mission,
    Ignore,
}

pub(crate) fn admit(
    ledger: &LocalRunLedger,
    providers: &ProviderRegistry,
    lease: &ChannelReceiverLease,
    inbox: &ChannelInboxRecord,
    now: i64,
) -> Result<PersonalText, Box<dyn std::error::Error>> {
    ledger.validate_channel_receiver(lease, now)?;
    let event = &inbox.event;
    if event.instance_id != lease.instance_id
        || event.generation != lease.generation
        || ledger
            .channel_inbox_record(&lease.instance_id, &event.external_event_id)?
            .as_ref()
            != Some(inbox)
    {
        return Err("CHANNEL_PERSONAL_TEXT_SOURCE_INVALID".into());
    }
    if crate::store::local_runs::personal_turn_control::is_turn_control_word(&event.text) {
        return Ok(PersonalText::Ignore);
    }
    let query = parse_status_command(&event.text)
        .map(|reference| (reference, false))
        .or_else(|| parse_files_command(&event.text).map(|reference| (reference, true)));
    let index = parse_index_command(&event.text).map(|grant_id| PersonalText::Index {
        grant_id: grant_id.to_owned(),
    });
    match ledger.personal_inbox_purpose(&inbox.request_id)? {
        Some(PersonalInboxPurpose::PersonalMission) => {
            return Ok(index.unwrap_or(PersonalText::Mission));
        }
        Some(PersonalInboxPurpose::Chat) => {}
        Some(PersonalInboxPurpose::MissionQuery) => {
            let (reference, files) = query.ok_or("CHANNEL_PERSONAL_TEXT_QUERY_SOURCE_INVALID")?;
            return admit_query(ledger, providers, lease, inbox, reference, files, now);
        }
        None => {
            if let Some((reference, files)) = query {
                return admit_query(ledger, providers, lease, inbox, reference, files, now);
            }
            if let Some(index) = index {
                return Ok(index);
            }
            // An invalid explicit command cannot become a model prompt.
            if matches!(
                event.text.split_ascii_whitespace().next(),
                Some("/status" | "/index" | "/files")
            ) {
                return Ok(PersonalText::Ignore);
            }
        }
    }
    ledger
        .admit_personal_chat_event(providers, lease, &event.external_event_id, now)
        .map(PersonalText::Chat)
}

fn admit_query(
    ledger: &LocalRunLedger,
    providers: &ProviderRegistry,
    lease: &ChannelReceiverLease,
    inbox: &ChannelInboxRecord,
    mission_ref: &str,
    files: bool,
    now: i64,
) -> Result<PersonalText, Box<dyn std::error::Error>> {
    match ledger.admit_personal_mission_query_event(
        providers,
        lease,
        &inbox.event.external_event_id,
        now,
    ) {
        Ok(admission) if files => Ok(PersonalText::Files {
            admission,
            mission_ref: mission_ref.to_owned(),
        }),
        Ok(admission) => Ok(PersonalText::Status {
            admission,
            mission_ref: mission_ref.to_owned(),
        }),
        Err(error) if error.to_string() == "CHANNEL_ACTION_DENIED" => Ok(PersonalText::Ignore),
        Err(error) => Err(error),
    }
}

pub(crate) fn parse_index_command(text: &str) -> Option<&str> {
    let mut parts = text.split_ascii_whitespace();
    let (Some("/index"), Some(id), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let hex = id.strip_prefix("workspace-grant-")?;
    (hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(id)
}
