//! Provider observations are separate from LocalRun execution facts.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) fn native_item_id(id: &str) -> Option<&str> {
    (!id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)).then_some(id)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionRuntimeEvent {
    pub runtime_provider: String,
    pub provider_session_id: String,
    pub provider_event_id: String,
    pub provider_sequence: Option<i64>,
    pub turn_id: Option<String>,
    pub event_type: String,
    pub occurred_at_ms: Option<i64>,
    pub payload: Value,
}

impl SessionRuntimeEvent {
    /// Optional local evidence never rewrites a stored source event. Permit
    /// only validated additions to an otherwise identical legacy projection.
    pub(crate) fn matches_replay(&self, incoming: &Self) -> bool {
        if self == incoming {
            return true;
        }
        if !matches!(self.event_type.as_str(), "tool.started" | "tool.completed") {
            return false;
        }
        let normalize = |old: &Self, new: &Self| {
            let mut without_extras = new.clone();
            let mut changed = false;
            if old.runtime_provider == crate::runtime::PROVIDER_BUILTIN
                && old.event_type == "tool.completed"
                && old.payload["outcome"] == "succeeded"
                && old.payload.get("native_tool_error").is_none()
                && new.payload["native_tool_error"] == true
                && new.payload["outcome"] == "failed"
                && new.payload.get("review").is_none_or(|review| {
                    super::native_review::valid_result(review, &new.runtime_provider, "failed")
                })
            {
                without_extras.payload["outcome"] = serde_json::json!("succeeded");
                without_extras
                    .payload
                    .as_object_mut()
                    .unwrap()
                    .remove("native_tool_error");
                changed = true;
            }
            for field in ["activity_id", "native_edit", "native_command", "review"] {
                if old.payload.get(field).is_some() || new.payload.get(field).is_none() {
                    continue;
                }
                let value = &new.payload[field];
                let valid = match field {
                    "activity_id" => value.as_str().and_then(native_item_id).is_some(),
                    "native_edit" => {
                        new.runtime_provider == crate::runtime::PROVIDER_BUILTIN
                            && new.event_type == "tool.started"
                            && new.payload["label"] == "edit"
                            && super::dsh_review::valid_target(value)
                    }
                    "native_command" => {
                        new.runtime_provider == crate::runtime::PROVIDER_BUILTIN
                            && new.event_type == "tool.started"
                            && new.payload["label"] == "pwsh"
                            && super::native_review::valid_dsh_call(value)
                    }
                    "review" => {
                        new.event_type == "tool.completed"
                            && (new.runtime_provider == crate::runtime::PROVIDER_BUILTIN
                                && new.payload["outcome"] == "succeeded"
                                && super::dsh_review::valid_review(value)
                                || super::native_review::valid_result(
                                    value,
                                    &new.runtime_provider,
                                    new.payload["outcome"].as_str().unwrap_or_default(),
                                ))
                    }
                    _ => false,
                };
                if !valid {
                    return false;
                }
                if let Some(payload) = without_extras.payload.as_object_mut() {
                    payload.remove(field);
                }
                changed = true;
            }
            changed && *old == without_extras
        };
        normalize(self, incoming) || normalize(incoming, self)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        super::control::SessionRuntimeReference::for_runtime(
            &self.runtime_provider,
            &self.provider_session_id,
        )?;
        if self.provider_event_id.trim().is_empty()
            || self.provider_event_id.len() > 512
            || self.provider_event_id.chars().any(char::is_control)
            || self.event_type.is_empty()
            || self.event_type.len() > 128
            || !self
                .event_type
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || self.provider_sequence.is_some_and(|sequence| sequence < 0)
            || self.occurred_at_ms.is_some_and(|time| time < 0)
            || self.turn_id.as_ref().is_some_and(|turn| {
                turn.trim().is_empty() || turn.len() > 512 || turn.chars().any(char::is_control)
            })
            || !self.payload.is_object()
            || serde_json::to_vec(&self.payload)
                .map_err(|error| error.to_string())?
                .len()
                > 262_144
        {
            return Err("SESSION_EVENT_INVALID".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionEventRecord {
    pub session_id: String,
    /// Durable, per-managed-session arrival order. This is not provider sequence.
    pub sequence: u64,
    pub observed_at: String,
    pub event: SessionRuntimeEvent,
}
