use super::{native_item_id, Duration, Instant};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_PENDING: usize = 8;
const APPROVAL_LIFETIME: Duration = Duration::from_secs(180);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    pub operation: String,
    pub session_id: String,
    pub turn_id: String,
    pub interaction_id: Option<String>,
    pub decision: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bound_allow_once_can_be_submitted_and_duplicate_frames_are_not_replayed() {
        let mut approvals = Approvals::default();
        let frame = json!({"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{
            "sessionId":"native-a", "toolCall":{"title":"Inspect project", "rawInput":{"command":"git status --short"}},
            "options":[{"kind":"allow_once","optionId":"once"},{"kind":"allow_always","optionId":"always"},
                {"kind":"reject_once","optionId":"deny"}]
        }});
        assert!(!approvals.receive(&frame, "native-b"));
        assert!(approvals.receive(&frame, "native-a"));
        assert!(approvals.receive(&frame, "native-a"));
        let mut action = Control {
            operation: "question.list".into(),
            session_id: "managed:a".into(),
            turn_id: "turn-a".into(),
            interaction_id: None,
            decision: None,
        };
        let items = approvals.control(&action, "C:/fixture").unwrap();
        assert_eq!(items.as_array().unwrap().len(), 1);
        assert_eq!(items[0]["approval"]["detail"], "git status --short");
        action.operation = "question.answer".into();
        action.interaction_id = items[0]["id"].as_str().map(str::to_owned);
        action.decision = Some("accept".into());
        assert_eq!(
            approvals.control(&action, "C:/fixture").unwrap()["submitted"],
            true
        );
        assert_eq!(
            approvals.control(&action, "C:/fixture").unwrap_err(),
            "SESSION_INTERACTION_EXPIRED"
        );
        assert_eq!(
            approvals.drain(false)[0]["result"]["outcome"]["optionId"],
            "once"
        );
        assert!(approvals.receive(&frame, "native-a"));
        assert!(approvals.drain(false).is_empty());

        let mut second = frame;
        second["id"] = json!(8);
        assert!(approvals.receive(&second, "native-a"));
        assert_eq!(
            approvals.drain(true)[0]["result"]["outcome"]["outcome"],
            "cancelled"
        );
    }
}

struct Pending {
    id: String,
    native_id: Value,
    allow: String,
    decline: Option<String>,
    detail: String,
    outcome: Option<Value>,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Approvals {
    pending: Vec<Pending>,
    settled: Vec<Value>,
}

impl Approvals {
    pub fn receive(&mut self, frame: &Value, native_session: &str) -> bool {
        let params = &frame["params"];
        let native_id = &frame["id"];
        if frame["method"] != "session/request_permission"
            || params["sessionId"] != native_session
            || !(native_id.is_i64() || native_id.as_str().and_then(native_item_id).is_some())
        {
            return false;
        }
        if self.settled.contains(native_id)
            || self
                .pending
                .iter()
                .any(|entry| entry.native_id == *native_id)
        {
            return true;
        }
        if self.pending.len() >= MAX_PENDING || self.settled.len() >= 256 {
            return false;
        }
        let Some(options) = params["options"]
            .as_array()
            .filter(|items| items.len() <= 16)
        else {
            return false;
        };
        let option_id = |kind: &str| {
            let mut matching = options.iter().filter(|item| item["kind"] == kind);
            let id = matching.next()?["optionId"]
                .as_str()
                .and_then(native_item_id)?;
            matching.next().is_none().then(|| id.to_owned())
        };
        let Some(allow) = option_id("allow_once") else {
            return false;
        };
        let tool = &params["toolCall"];
        let Some(detail) = tool["rawInput"]["command"]
            .as_str()
            .or_else(|| tool["title"].as_str())
            .filter(|text| !text.trim().is_empty() && text.len() <= 8192)
        else {
            return false;
        };
        let Ok(id) = super::super::control::new_managed_session_id() else {
            return false;
        };
        self.pending.push(Pending {
            id,
            native_id: native_id.clone(),
            allow,
            decline: option_id("reject_once"),
            detail: detail.into(),
            outcome: None,
            expires: Instant::now() + APPROVAL_LIFETIME,
        });
        true
    }

    pub fn control(&mut self, control: &Control, workspace: &str) -> Result<Value, String> {
        let now = Instant::now();
        if control.operation == "question.list"
            && control.interaction_id.is_none()
            && control.decision.is_none()
        {
            return Ok(json!(self
                .pending
                .iter()
                .filter(|item| item.expires > now && item.outcome.is_none())
                .map(
                    |item| json!({"id":item.id,"turn_id":control.turn_id,"questions":[],
                    "approval":{"detail":item.detail,"cwd":workspace,"reason":""}})
                )
                .collect::<Vec<_>>()));
        }
        if control.operation != "question.answer" {
            return Err("SESSION_INTERACTION_INVALID".into());
        }
        let item = self
            .pending
            .iter_mut()
            .find(|item| {
                Some(item.id.as_str()) == control.interaction_id.as_deref()
                    && item.outcome.is_none()
                    && item.expires > now
            })
            .ok_or("SESSION_INTERACTION_EXPIRED")?;
        let option = match control.decision.as_deref() {
            Some("accept") => Some(item.allow.as_str()),
            Some("decline") => item.decline.as_deref(),
            _ => return Err("SESSION_INTERACTION_INVALID".into()),
        };
        item.outcome = Some(match option {
            Some(option) => json!({"outcome":"selected","optionId":option}),
            None => json!({"outcome":"cancelled"}),
        });
        Ok(json!({"submitted":true}))
    }

    pub fn drain(&mut self, cancel: bool) -> Vec<Value> {
        let now = Instant::now();
        let mut replies = Vec::new();
        let settled = &mut self.settled;
        self.pending.retain_mut(|item| {
            if !cancel && now < item.expires && item.outcome.is_none() {
                return true;
            }
            let outcome = if cancel { None } else { item.outcome.take() }
                .unwrap_or_else(|| json!({"outcome":"cancelled"}));
            replies.push(json!({"jsonrpc":"2.0","id":item.native_id,"result":{"outcome":outcome}}));
            settled.push(item.native_id.clone());
            false
        });
        replies
    }
}
