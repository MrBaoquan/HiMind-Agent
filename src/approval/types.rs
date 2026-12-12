use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Manual,
    AutoApprove,
    AutoDeny,
}

impl Default for ApprovalMode {
    fn default() -> Self {
        Self::Manual
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    RemoteConnect,
    UploadCode,
    UploadPlaceholder,
    /// Destructive local or business action. Never auto-approvable.
    DestructiveAction,
    FilesystemDelete,
    BusinessProjectDelete,
    BusinessExhibitDelete,
}

impl RequestType {
    pub fn default_mode(&self) -> ApprovalMode {
        match self {
            // Connecting to a recorded remote endpoint is an explicit user action
            // from the operations workbench; do not block it on a second approval.
            Self::RemoteConnect => ApprovalMode::AutoApprove,
            Self::UploadCode => ApprovalMode::AutoApprove,
            Self::UploadPlaceholder => ApprovalMode::AutoApprove,
            Self::DestructiveAction
            | Self::FilesystemDelete
            | Self::BusinessProjectDelete
            | Self::BusinessExhibitDelete => ApprovalMode::Manual,
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::RemoteConnect => "remote_connect",
            Self::UploadCode => "upload_code",
            Self::UploadPlaceholder => "upload_placeholder",
            Self::DestructiveAction => "destructive_action",
            Self::FilesystemDelete => "system.filesystem.delete",
            Self::BusinessProjectDelete => "workbench.business.project.delete",
            Self::BusinessExhibitDelete => "workbench.business.exhibit.delete",
        }
    }

    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::DestructiveAction
                | Self::FilesystemDelete
                | Self::BusinessProjectDelete
                | Self::BusinessExhibitDelete
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub request_type: String,
    pub title: String,
    pub description: String,
    pub timeout_seconds: u64,
    #[serde(default)]
    pub remaining_seconds: u64,
    pub created_at: String,
    #[serde(default)]
    pub created_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalFactStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
    Interrupted,
}

/// The exact immutable contract approved manually or by effective full access. Legacy approvals have no
/// subject and cannot authorize future scheduled executions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSubject {
    pub kind: String,
    pub id: String,
    pub revision: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalFact {
    pub schema_version: u32,
    pub id: String,
    pub request_type: String,
    pub title: String,
    pub description: String,
    pub status: ApprovalFactStatus,
    pub created_at_unix: u64,
    pub expires_at_unix: u64,
    #[serde(default)]
    pub resolved_at_unix: u64,
    #[serde(default)]
    pub resolution_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_access_grant_id: Option<String>,
    #[serde(default)]
    pub owner_instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<ApprovalSubject>,
}

#[derive(Debug)]
pub struct PendingApproval {
    pub request: ApprovalRequest,
    pub respond_tx: mpsc::Sender<bool>,
    pub created: Instant,
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalSettings {
    #[serde(default = "legacy_settings_schema")]
    pub schema_version: u32,
    /// Retained only while reading a pre-v2 file. Never participates in policy.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rules: HashMap<String, String>,
    pub timeout_seconds: u64,
    pub auto_start: bool,
    /// Only standard and full_access are valid. Migration archives old rules.
    #[serde(default = "default_approval_profile")]
    pub profile: String,
    /// Controls whether pending requests open the always-on-top popup.
    #[serde(default = "default_notification_mode")]
    pub notification_mode: String,
    /// Dashboard identity that last confirmed the local approval posture.
    /// Empty values are valid for independent/local-only Agent mode.
    #[serde(default)]
    pub owner_user_id: String,
    #[serde(default)]
    pub agent_id: String,
    /// Retained after logout so a different account cannot inherit a
    /// previously confirmed elevated profile on the same machine.
    #[serde(default)]
    pub last_bound_user_id: String,
    #[serde(default)]
    pub last_bound_agent_id: String,
    #[serde(default)]
    pub binding_updated_at: u64,
    /// Unix timestamp of the last explicit elevated-approval risk acknowledgement.
    #[serde(default)]
    pub risk_acknowledged_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_access_grant_id: Option<String>,
    /// Seconds the risk acknowledgement stays valid from risk_acknowledged_at.
    /// Zero keeps the acknowledgement valid until the user revokes it.
    #[serde(default = "default_risk_acknowledged_duration_seconds")]
    pub risk_acknowledged_duration_seconds: u64,
}

fn legacy_settings_schema() -> u32 {
    1
}

fn default_risk_acknowledged_duration_seconds() -> u64 {
    3600
}

impl ApprovalSettings {
    /// An elevated approval acknowledgement is valid only inside its chosen duration.
    /// Duration zero means permanent until the user revokes it; an expired
    /// acknowledgement invalidates the trusted posture so the UI can re-ask.
    pub fn risk_acknowledgement_valid(&self, now_unix: u64) -> bool {
        if self.risk_acknowledged_at == 0 {
            return false;
        }
        self.risk_acknowledged_duration_seconds == 0
            || now_unix
                < self
                    .risk_acknowledged_at
                    .saturating_add(self.risk_acknowledged_duration_seconds)
    }
}

pub fn default_approval_profile() -> String {
    "standard".to_string()
}

pub fn default_notification_mode() -> String {
    "popup".to_string()
}

#[cfg(test)]
mod tests {
    use super::{ApprovalMode, RequestType};

    #[test]
    fn remote_connect_is_auto_approved_by_default() {
        assert!(matches!(
            RequestType::RemoteConnect.default_mode(),
            ApprovalMode::AutoApprove
        ));
    }
}

impl Default for ApprovalSettings {
    fn default() -> Self {
        Self {
            schema_version: 2,
            rules: HashMap::new(),
            timeout_seconds: 30,
            auto_start: false,
            profile: default_approval_profile(),
            notification_mode: default_notification_mode(),
            owner_user_id: String::new(),
            agent_id: String::new(),
            last_bound_user_id: String::new(),
            last_bound_agent_id: String::new(),
            binding_updated_at: 0,
            risk_acknowledged_at: 0,
            full_access_grant_id: None,
            risk_acknowledged_duration_seconds: default_risk_acknowledged_duration_seconds(),
        }
    }
}
