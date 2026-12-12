use super::{claude_wire::session_uuid, events::native_item_id};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    pub operation: String,
    pub session_id: String,
    pub turn_id: String,
    pub interaction_id: Option<String>,
    pub decision: Option<String>,
    pub answers: Option<BTreeMap<String, String>>,
}

struct Pending {
    id: String,
    request: String,
    tool_use: String,
    input: Value,
    questions: Vec<(String, String)>,
    display: Value,
    expires: Instant,
    response: Option<Value>,
}

#[derive(Default)]
pub(super) struct Interactions {
    pending: Vec<Pending>,
    resolved: Vec<String>,
}

fn text(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|value| {
        !value.trim().is_empty()
            && value.len() <= limit
            && !value
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    })
}

fn response(request: &str, data: Value) -> Value {
    json!({"type":"control_response","response":{"subtype":"success","request_id":request,"response":data}})
}

fn denied(request: &str) -> Value {
    response(
        request,
        json!({"behavior":"deny","message":"The user did not approve this native tool request."}),
    )
}

impl Interactions {
    pub fn receive(&mut self, frame: &Value, cwd: &str, turn: &str) -> Result<bool, String> {
        if frame["type"] != "control_request" || frame["request"]["subtype"] != "can_use_tool" {
            return Ok(false);
        }
        let valid = "CLAUDE_INTERACTION_INVALID";
        let request = frame["request_id"]
            .as_str()
            .and_then(native_item_id)
            .ok_or(valid)?;
        if self.resolved.iter().any(|id| id == request)
            || self.pending.iter().any(|item| item.request == request)
        {
            return Ok(true);
        }
        if self.pending.len() >= 8 || self.resolved.len() >= 256 {
            return Ok(false);
        }
        let ask = &frame["request"];
        let tool = ask["tool_name"]
            .as_str()
            .and_then(native_item_id)
            .ok_or(valid)?;
        let tool_use = ask["tool_use_id"]
            .as_str()
            .and_then(native_item_id)
            .ok_or(valid)?;
        let input = ask
            .get("input")
            .filter(|input| input.is_object())
            .ok_or(valid)?;
        let encoded = serde_json::to_string_pretty(input).map_err(|_| valid)?;
        if encoded.len() > 8192 {
            return Ok(false);
        }
        let id = session_uuid()?;
        let mut questions = Vec::new();
        let display = if tool == "AskUserQuestion" {
            let items = input["questions"]
                .as_array()
                .filter(|items| (1..=4).contains(&items.len()))
                .ok_or(valid)?;
            let mut shown = Vec::new();
            for item in items {
                let question = text(&item["question"], 2048).ok_or(valid)?;
                if questions.iter().any(|(_, existing)| existing == question) {
                    return Ok(false);
                }
                let key = format!("question-{}", questions.len() + 1);
                let options = item["options"]
                    .as_array()
                    .filter(|items| (1..=8).contains(&items.len()))
                    .ok_or(valid)?;
                let mut choices = Vec::new();
                for option in options {
                    let label = text(&option["label"], 240).ok_or(valid)?;
                    choices.push(json!({"label":label,"description":text(&option["description"],1024).unwrap_or_default()}));
                }
                shown.push(json!({"id":key,"question":question,"header":text(&item["header"],160).unwrap_or_default(),
                    "secret":false,"allow_custom":true,"multiple":item["multiSelect"] == true,"options":choices}));
                questions.push((key, question.to_owned()));
            }
            json!({"id":id,"turn_id":turn,"questions":shown})
        } else {
            let detail = if tool == "Bash" {
                text(&input["command"], 8192).unwrap_or(&encoded)
            } else {
                &encoded
            };
            json!({"id":id,"turn_id":turn,"questions":[],"approval":{"cwd":cwd,"detail":detail,"reason":tool}})
        };
        self.pending.push(Pending {
            id,
            request: request.into(),
            tool_use: tool_use.into(),
            input: input.clone(),
            questions,
            display,
            expires: Instant::now() + Duration::from_secs(180),
            response: None,
        });
        Ok(true)
    }

    pub fn control(&mut self, control: &Control) -> Result<Value, String> {
        let now = Instant::now();
        if control.operation == "question.list"
            && control.interaction_id.is_none()
            && control.decision.is_none()
            && control.answers.is_none()
        {
            return Ok(json!(self
                .pending
                .iter()
                .filter(|item| item.expires > now && item.response.is_none())
                .map(|item| &item.display)
                .collect::<Vec<_>>()));
        }
        let invalid = "SESSION_INTERACTION_ANSWER_INVALID";
        if control.operation != "question.answer" {
            return Err(invalid.into());
        }
        let item = self
            .pending
            .iter_mut()
            .find(|item| {
                Some(item.id.as_str()) == control.interaction_id.as_deref()
                    && item.response.is_none()
                    && item.expires > now
            })
            .ok_or("SESSION_INTERACTION_EXPIRED")?;
        let mut input = item.input.clone();
        if item.questions.is_empty() {
            if control.answers.is_some() {
                return Err(invalid.into());
            }
            match control.decision.as_deref() {
                Some("decline") => {
                    item.response = Some(denied(&item.request));
                    return Ok(json!({"submitted":true}));
                }
                Some("accept") => {}
                _ => return Err(invalid.into()),
            }
        } else {
            let answers = control
                .answers
                .as_ref()
                .filter(|answers| {
                    control.decision.is_none() && answers.len() == item.questions.len()
                })
                .ok_or(invalid)?;
            let mut native_answers = Map::new();
            for (key, question) in &item.questions {
                let answer = answers
                    .get(key)
                    .filter(|answer| {
                        !answer.trim().is_empty()
                            && answer.len() <= 6000
                            && !answer
                                .chars()
                                .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
                    })
                    .ok_or(invalid)?;
                native_answers.insert(question.clone(), json!(answer));
            }
            input["answers"] = Value::Object(native_answers);
        }
        item.response = Some(response(
            &item.request,
            json!({"behavior":"allow","updatedInput":input,"toolUseID":item.tool_use}),
        ));
        Ok(json!({"submitted":true}))
    }

    pub fn drain(&mut self, stopping: bool) -> Vec<Value> {
        let now = Instant::now();
        let mut replies = Vec::new();
        let resolved = &mut self.resolved;
        self.pending.retain_mut(|item| {
            if !stopping && now < item.expires && item.response.is_none() {
                return true;
            }
            let reply = if stopping { None } else { item.response.take() }
                .unwrap_or_else(|| denied(&item.request));
            replies.push(reply);
            resolved.push(item.request.clone());
            false
        });
        replies
    }
}
