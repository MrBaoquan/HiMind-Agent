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
        let codex_timing = self.runtime_provider == crate::runtime::PROVIDER_CODEX
            && incoming.runtime_provider == self.runtime_provider
            && incoming.event_type == self.event_type
            && matches!(
                self.event_type.as_str(),
                "turn.started"
                    | "turn.completed"
                    | "turn.failed"
                    | "turn.canceled"
                    | "message.user"
                    | "message.assistant"
            );
        if codex_timing {
            use super::codex_events::MAX_UNIX_MILLIS;
            let mut left = self.clone();
            let mut right = incoming.clone();
            if left.occurred_at_ms.is_none()
                && right
                    .occurred_at_ms
                    .is_some_and(|value| (1..=MAX_UNIX_MILLIS).contains(&value))
            {
                right.occurred_at_ms = None;
            } else if right.occurred_at_ms.is_none()
                && left
                    .occurred_at_ms
                    .is_some_and(|value| (1..=MAX_UNIX_MILLIS).contains(&value))
            {
                left.occurred_at_ms = None;
            }
            if matches!(
                self.event_type.as_str(),
                "turn.completed" | "turn.failed" | "turn.canceled"
            ) {
                let without_duration = |known: &mut Self, unknown: &Self| {
                    if unknown.payload.get("turn_duration_ms").is_none()
                        && known.payload["turn_duration_ms"]
                            .as_i64()
                            .is_some_and(|value| (1..=MAX_UNIX_MILLIS).contains(&value))
                    {
                        known
                            .payload
                            .as_object_mut()
                            .unwrap()
                            .remove("turn_duration_ms");
                    }
                };
                without_duration(&mut left, &right);
                without_duration(&mut right, &left);
            }
            if self.event_type == "message.assistant" {
                let without_phase = |known: &mut Self, legacy: &Self| {
                    if legacy.payload.get("assistant_phase").is_none()
                        && matches!(
                            known.payload["assistant_phase"].as_str(),
                            Some("commentary" | "final_answer")
                        )
                    {
                        known
                            .payload
                            .as_object_mut()
                            .unwrap()
                            .remove("assistant_phase");
                    }
                };
                without_phase(&mut left, &right);
                without_phase(&mut right, &left);
            }
            if &left != self || &right != incoming {
                return left.matches_replay(&right);
            }
        }
        if self.runtime_provider == crate::runtime::PROVIDER_CODEX
            && self.event_type == "turn.started"
        {
            // Native history has no launch observation. Compare its exact source
            // projection without inventing provenance or rewriting stored bytes.
            let without_launch = |plain: &Self, observed: &Self| {
                if plain.payload.get("executor_binding").is_some()
                    || plain.payload.get("executor_launch").is_some()
                {
                    return false;
                }
                let Some(binding) = observed.payload.get("executor_binding") else {
                    return false;
                };
                let Ok(binding) = serde_json::from_value::<
                    crate::store::local_runs::session_executor::SessionExecutorBinding,
                >(binding.clone()) else {
                    return false;
                };
                use crate::store::local_runs::session_executor::{ExecutionType, VersionSource};
                if binding.validate(crate::runtime::PROVIDER_CODEX).is_err()
                    || binding.instance.execution_type != ExecutionType::AppServer
                    || binding.version.source != Some(VersionSource::CliVersion)
                    || binding.version.reported_name.is_none()
                    || binding.version.reported_version.is_none()
                {
                    return false;
                }
                let Some(launch) = observed
                    .payload
                    .get("executor_launch")
                    .and_then(Value::as_object)
                else {
                    return false;
                };
                if launch.len() != 2
                    || !launch
                        .get("pid")
                        .and_then(Value::as_u64)
                        .is_some_and(|pid| pid > 0 && pid <= u32::MAX as u64)
                    || !launch
                        .get("observed_at")
                        .and_then(Value::as_str)
                        .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
                {
                    return false;
                }
                let mut source = observed.clone();
                let payload = source.payload.as_object_mut().unwrap();
                payload.remove("executor_binding");
                payload.remove("executor_launch");
                *plain == source
            };
            return without_launch(self, incoming) || without_launch(incoming, self);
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
