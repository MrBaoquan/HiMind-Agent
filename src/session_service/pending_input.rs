//! A passive sample of DSH's current human-input state. This state is not in
//! the paged event log. Do not retain RPC IDs, queue contents or approval details.
use super::runtime::control::SessionRuntimeReference;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PendingInput {
    Approval,
    Question,
    Other,
}

pub(super) fn read(_reference: &SessionRuntimeReference) -> Option<Vec<PendingInput>> {
    // Retired embedded sessions remain readable without starting a proxy.
    // Other providers expose native pending state through their own controller.
    None
}

fn project(state: &Value) -> Option<Vec<PendingInput>> {
    let values = state["pendingInput"].as_array()?;
    if values.len() > 16 {
        return None;
    }
    let mut pending = Vec::new();
    for kind in values {
        let kind = match kind.as_str()? {
            "approval" => PendingInput::Approval,
            "question" => PendingInput::Question,
            _ => PendingInput::Other,
        };
        if !pending.contains(&kind) {
            pending.push(kind);
        }
    }
    Some(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pending_state_is_allowlisted_distinct_and_unknown_is_not_empty() {
        let state = json!({
            "pendingInput": ["approval", "question", "approval", "future-kind"],
            "queue": [{"rpcId": "private-rpc-id", "content": ["private-content"]}]
        });
        assert_eq!(
            serde_json::to_value(project(&state)).unwrap(),
            json!(["approval", "question", "other"])
        );
        assert_eq!(project(&json!({"pendingInput":[]})), Some(vec![]));
        assert_eq!(project(&json!({"queue":[]})), None);
        assert_eq!(project(&json!({"pendingInput":[false]})), None);
        assert_eq!(project(&json!({"pendingInput":vec!["approval"; 17]})), None);
    }
}
