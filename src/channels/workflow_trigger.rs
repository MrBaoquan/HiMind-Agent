//! Host-side decision and receipt for a fixed Workflow action.
//! Model output and message text never supply the execution target.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use crate::approval::types::ApprovalSubject;
use crate::channels::contracts::{require_identifier, ConversationKind};
use crate::store::local_runs::channel_records::StreamInboxEntry;

pub(crate) mod host;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub project_id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub git_ref: String,
    pub commit: String,
    pub workflow_id: String,
    pub workflow_version: String,
    pub workflow_digest: String,
    pub step_id: String,
    pub capability_id: String,
    pub provider_digest: String,
    pub input: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    pub owner: String,
    pub subscription_id: String,
    pub subscription_revision: u64,
    pub conversation_id: String,
    pub sender_ids: Vec<String>,
    pub execute_command: String,
    pub status_command: String,
    pub valid_until_ms: Option<i64>,
    pub target: Target,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub id: String,
    pub revision: u64,
    pub approval_id: String,
    pub activated_ms: Option<i64>,
    pub contract: Contract,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Intent {
    Review,
    Status,
    Execute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Delivery {
    pub id: String,
    pub rule_id: String,
    pub rule_revision: u64,
    pub status: DeliveryStatus,
    pub receipt: Option<Value>,
    pub target: Target,
}

impl Delivery {
    pub(crate) fn run_id(&self) -> String {
        format!("workflow_run_{}", self.id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryStatus {
    Queued,
    UploadUnknown,
    Accepted,
}

const LIVE_WINDOW_MS: i64 = 5 * 60 * 1000;
const CLOCK_SKEW_MS: i64 = 30 * 1000;

impl Contract {
    pub(crate) fn validate(&self) -> Result<(), String> {
        for (field, value) in [
            ("SUBSCRIPTION", &self.subscription_id),
            ("CONVERSATION", &self.conversation_id),
            ("PROJECT", &self.target.project_id),
            ("WORKSPACE", &self.target.workspace_id),
            ("WORKFLOW", &self.target.workflow_id),
            ("STEP", &self.target.step_id),
            ("CAPABILITY", &self.target.capability_id),
            ("VERSION", &self.target.workflow_version),
        ] {
            require_identifier(field, value)?;
        }
        if !(1..=32).contains(&self.sender_ids.len()) {
            return Err("CHANNEL_WORKFLOW_SENDERS_REQUIRED".into());
        }
        for sender in &self.sender_ids {
            require_identifier("SENDER", sender)?;
        }
        for command in [&self.execute_command, &self.status_command] {
            if !command.is_empty() {
                require_identifier("RULE_COMMAND", command)?;
            }
            if command.chars().count() > 120 {
                return Err("CHANNEL_WORKFLOW_COMMAND_TOO_LONG".into());
            }
        }
        let target = &self.target;
        if (!self.execute_command.is_empty() && self.execute_command == self.status_command)
            || self.subscription_revision == 0
            || !target.git_ref.starts_with("refs/")
            || !matches!(target.commit.len(), 40 | 64)
            || !lower_hex(&target.commit)
            || !valid_digest(&target.workflow_digest)
            || !valid_digest(&target.provider_digest)
        {
            return Err("CHANNEL_WORKFLOW_CONTRACT_INVALID".into());
        }
        Ok(())
    }
}

impl Rule {
    pub(crate) fn subject(&self) -> Result<ApprovalSubject, serde_json::Error> {
        Ok(ApprovalSubject {
            kind: "channel.workflow.rule".into(),
            id: self.id.clone(),
            revision: self.revision,
            sha256: hash(&self.contract)?,
        })
    }

    pub(crate) fn is_current(&self, now: i64) -> bool {
        self.activated_ms.is_some_and(|since| since <= now)
            && self.contract.valid_until_ms.is_none_or(|until| now < until)
    }

    pub(crate) fn intent(
        &self,
        kind: ConversationKind,
        message: &StreamInboxEntry,
        now: i64,
    ) -> Intent {
        self.resolve_intent(kind, message, now, Intent::Review)
    }

    pub(crate) fn eligible(
        &self,
        kind: ConversationKind,
        message: &StreamInboxEntry,
        now: i64,
    ) -> bool {
        kind == ConversationKind::Group
            && message.conversation_id == self.contract.conversation_id
            && self.contract.sender_ids.contains(&message.sender_id)
            && self.is_current(now)
            && message.occurred_at_ms.is_some_and(|stamp| {
                stamp >= self.activated_ms.unwrap_or(i64::MAX)
                    && (now.saturating_sub(LIVE_WINDOW_MS)..=now.saturating_add(CLOCK_SKEW_MS))
                        .contains(&stamp)
            })
    }

    pub(crate) fn resolve_intent(
        &self,
        kind: ConversationKind,
        message: &StreamInboxEntry,
        now: i64,
        model: Intent,
    ) -> Intent {
        if !self.eligible(kind, message, now) {
            return Intent::Review;
        }
        let Some(first) = message.text.lines().find(|line| !line.trim().is_empty()) else {
            return Intent::Review;
        };
        if first.trim() == self.contract.status_command || model == Intent::Status {
            return Intent::Status;
        }
        if first.trim() == self.contract.execute_command || model == Intent::Execute {
            return Intent::Execute;
        }
        Intent::Review
    }
}

impl Target {
    /// Candidate identity survives a grant revision or a distinct message.
    /// Changing the build input, checkout or Workflow creates a new candidate.
    pub(crate) fn delivery_id(&self) -> Result<String, serde_json::Error> {
        Ok(format!(
            "channel-workflow-{}",
            hash(&(
                &self.project_id,
                &self.workspace_id,
                &self.commit,
                &self.workflow_id,
                &self.step_id,
                &self.capability_id,
                &self.input,
            ))?
        ))
    }
}

fn valid_digest(digest: &str) -> bool {
    let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
    digest.len() == 64 && lower_hex(digest)
}

fn lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hash(value: &impl Serialize) -> Result<String, serde_json::Error> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn fixture_rule() -> Rule {
        Rule {
            id: "fixture-rule".into(),
            revision: 1,
            approval_id: "fixture-approval".into(),
            activated_ms: Some(1000),
            contract: Contract {
                owner: "fixture.plugin/main".into(),
                subscription_id: "subscription".into(),
                subscription_revision: 1,
                conversation_id: "allowed-group".into(),
                sender_ids: vec!["allowed-peer".into()],
                execute_command: "构建测试包".into(),
                status_command: "查看测试包状态".into(),
                valid_until_ms: Some(20_000),
                target: Target {
                    project_id: "test-project".into(),
                    workspace_id: "test-workspace".into(),
                    workspace_path: "F:/fixture".into(),
                    git_ref: "refs/heads/test".into(),
                    commit: "a".repeat(40),
                    workflow_id: "org.example.delivery".into(),
                    workflow_version: "1.0.0".into(),
                    workflow_digest: "b".repeat(64),
                    step_id: "SEND".into(),
                    capability_id: "test.send".into(),
                    provider_digest: "c".repeat(64),
                    input: BTreeMap::from([
                        ("environment".into(), json!("test")),
                        ("app_id".into(), json!("fixture")),
                    ]),
                },
            },
        }
    }

    #[test]
    fn status_and_mixed_intent_do_not_supply_execution_parameters() {
        let mut rule = fixture_rule();
        rule.contract.validate().unwrap();
        let mut message = StreamInboxEntry {
            sender: String::new(),
            quote: None,
            request_id: "request".into(),
            conversation_id: "allowed-group".into(),
            sender_id: "allowed-peer".into(),
            message_id: "message".into(),
            occurred_at_ms: Some(2010),
            received_at: 3,
            text: "查看测试包状态\n建议在首页显示版本".into(),
        };
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Status
        );
        message.text = "请问构建测试包了吗？".into();
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Review
        );
        message.text = "构建测试包\n建议在首页显示版本；这里的文字不能改环境".into();
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Execute
        );
        assert_eq!(
            rule.intent(ConversationKind::Direct, &message, 3000),
            Intent::Review
        );
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 20_000),
            Intent::Review
        );
        message.sender_id = "other-person".into();
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Review
        );
        message.sender_id = rule.contract.sender_ids[0].clone();
        message.occurred_at_ms = Some(999);
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Review
        );
        message.occurred_at_ms = None;
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Review
        );
        message.occurred_at_ms = Some(2010);
        rule.activated_ms = None;
        assert_eq!(
            rule.intent(ConversationKind::Group, &message, 3000),
            Intent::Review
        );
    }

    #[test]
    fn changing_target_changes_approval_and_candidate() {
        let rule = fixture_rule();
        let mut changed = rule.clone();
        changed.revision += 1;
        assert_ne!(rule.subject().unwrap(), changed.subject().unwrap());
        assert_eq!(
            rule.contract.target.delivery_id().unwrap(),
            changed.contract.target.delivery_id().unwrap()
        );
        changed
            .contract
            .target
            .input
            .insert("environment".into(), json!("production"));
        assert_ne!(
            rule.subject().unwrap().sha256,
            changed.subject().unwrap().sha256
        );
        assert_ne!(
            rule.contract.target.delivery_id().unwrap(),
            changed.contract.target.delivery_id().unwrap()
        );
    }
}
