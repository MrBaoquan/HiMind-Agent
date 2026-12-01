//! Admit persisted personal text to the host's chat or Mission query flow.

use super::{
    contracts::{AdmittedRequest, ChannelAction},
    registry::ProviderRegistry,
};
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
    Check {
        grant_id: String,
    },
    Develop {
        grant_id: String,
    },
    WorkspaceSelection,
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
    if event.text.split_whitespace().next() == Some("/instruct")
        || crate::store::local_runs::personal_turn_control::is_turn_control_word(&event.text)
    {
        return Ok(PersonalText::Ignore);
    }
    let purpose = ledger.personal_inbox_purpose(&inbox.request_id)?;
    if crate::store::local_runs::personal_mission_response::is_answer_command_word(&event.text) {
        // This word was ordinary chat before Mission answers were reserved.
        // Replay only an actual historical chat admission.
        if matches!(purpose, None | Some(PersonalInboxPurpose::Chat))
            && ledger
                .channel_admission(&inbox.request_id)?
                .is_some_and(|admission| admission.action == ChannelAction::Chat)
        {
            return ledger
                .admit_personal_chat_event(providers, lease, &event.external_event_id, now)
                .map(PersonalText::Chat);
        }
        return Ok(PersonalText::Ignore);
    }
    let query = parse_status_command(&event.text)
        .map(|reference| (reference, false))
        .or_else(|| parse_files_command(&event.text).map(|reference| (reference, true)));
    let request = parse_index_command(&event.text)
        .map(|grant_id| PersonalText::Index {
            grant_id: grant_id.to_owned(),
        })
        .or_else(|| {
            parse_check_command(&event.text).map(|grant_id| PersonalText::Check {
                grant_id: grant_id.to_owned(),
            })
        })
        .or_else(|| {
            parse_develop_command(&event.text).map(|(grant_id, _)| PersonalText::Develop {
                grant_id: grant_id.to_owned(),
            })
        });
    let workspace_command = is_workspace_command(&event.text);
    if workspace_command
        && (purpose == Some(PersonalInboxPurpose::Chat)
            || (purpose.is_none() && ledger.channel_admission(&inbox.request_id)?.is_some()))
    {
        // Old versions could classify a reserved word with non-ASCII spacing
        // as chat. Leave the earlier source admission intact.
        return Ok(PersonalText::Ignore);
    }
    match purpose {
        Some(PersonalInboxPurpose::PersonalMission) => {
            return Ok(request.unwrap_or(PersonalText::Mission));
        }
        Some(PersonalInboxPurpose::Chat) => {}
        Some(PersonalInboxPurpose::MissionQuery) => {
            if workspace_command && lease.provider_id == "weixin" {
                return Ok(PersonalText::WorkspaceSelection);
            }
            let (reference, files) = query.ok_or("CHANNEL_PERSONAL_TEXT_QUERY_SOURCE_INVALID")?;
            return admit_query(ledger, providers, lease, inbox, reference, files, now);
        }
        None => {
            if let Some((reference, files)) = query {
                return admit_query(ledger, providers, lease, inbox, reference, files, now);
            }
            if let Some(request) = request {
                return Ok(request);
            }
            if workspace_command {
                return Ok(if lease.provider_id == "weixin" {
                    PersonalText::WorkspaceSelection
                } else {
                    PersonalText::Ignore
                });
            }
            // An invalid explicit command cannot become a model prompt.
            if matches!(
                event.text.split_ascii_whitespace().next(),
                Some("/status" | "/files")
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
    parse_workspace_command(text, "/index")
}

pub(crate) fn parse_check_command(text: &str) -> Option<&str> {
    parse_workspace_command(text, "/check")
}

pub(crate) fn is_workspace_command(text: &str) -> bool {
    matches!(
        text.split_whitespace().next(),
        Some("/index" | "/check" | "/develop")
    )
}

pub(crate) fn parse_develop_command(text: &str) -> Option<(&str, &str)> {
    let (command, rest) = text.trim().split_once(char::is_whitespace)?;
    let (grant, objective) = rest.trim_start().split_once(char::is_whitespace)?;
    let objective = objective.trim();
    if command != "/develop" || objective.is_empty() || objective.chars().count() > 2000 {
        return None;
    }
    valid_grant(grant).then_some((grant, objective))
}

pub(crate) fn develop_needs_objective(text: &str) -> bool {
    parse_workspace_command(text, "/develop").is_some()
}

fn parse_workspace_command<'a>(text: &'a str, command: &str) -> Option<&'a str> {
    let mut parts = text.split_whitespace();
    if parts.next()? != command {
        return None;
    }
    let id = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    valid_grant(id).then_some(id)
}

pub(crate) fn valid_grant(id: &str) -> bool {
    id.strip_prefix("workspace-grant-").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}
