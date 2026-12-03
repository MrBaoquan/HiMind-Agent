use super::control::new_managed_session_id;
use super::events::native_item_id;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Serialize)]
struct Choice {
    label: String,
    description: String,
}

#[derive(Serialize)]
struct Question {
    id: String,
    header: String,
    question: String,
    options: Vec<Choice>,
    secret: bool,
    allow_custom: bool,
}

#[derive(Serialize)]
struct Request {
    id: String,
    turn_id: String,
    questions: Vec<Question>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval: Option<Approval>,
    #[serde(skip)]
    thread: String,
    #[serde(skip)]
    native_id: Value,
}

#[derive(Serialize)]
struct Approval {
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    detail: String,
    cwd: String,
    reason: String,
}

#[derive(Default)]
pub(super) struct Questions(Vec<Request>);

fn plain(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.trim().is_empty()
            && s.len() <= limit
            && !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    })
}

impl Questions {
    pub(super) fn receive(&mut self, frame: &Value) -> Result<(), String> {
        if self.0.len() >= 16 {
            return Err("CODEX_QUESTION_CAPACITY".into());
        }
        let params = &frame["params"];
        let native_id = &frame["id"];
        let thread = params["threadId"].as_str().and_then(native_item_id);
        let turn = params["turnId"].as_str().and_then(native_item_id);
        let invalid = "CODEX_QUESTION_INVALID";
        let method = frame["method"].as_str();
        if !(native_id.is_i64() || native_id.as_str().and_then(native_item_id).is_some())
            || self.0.iter().any(|item| item.native_id == *native_id)
            || (method != Some("mcpServer/elicitation/request")
                && params["itemId"].as_str().and_then(native_item_id).is_none())
        {
            return Err(invalid.into());
        }
        let approval = match method {
            Some("item/commandExecution/requestApproval") => {
                if !params["networkApprovalContext"].is_null()
                    || !params["proposedNetworkPolicyAmendments"].is_null()
                {
                    return Err("CODEX_APPROVAL_UNSUPPORTED".into());
                }
                Some(Approval {
                    kind: None,
                    detail: plain(&params["command"], 8192).ok_or(invalid)?.into(),
                    cwd: plain(&params["cwd"], 4096).ok_or(invalid)?.into(),
                    reason: plain(&params["reason"], 2048).unwrap_or_default().into(),
                })
            }
            Some("mcpServer/elicitation/request") => {
                if params["mode"] != "form"
                    || params["_meta"]["codex_approval_kind"] != "mcp_tool_call"
                    || params["requestedSchema"]["type"] != "object"
                    || !params["requestedSchema"]["properties"]
                        .as_object()
                        .is_some_and(serde_json::Map::is_empty)
                {
                    return Err("CODEX_APPROVAL_UNSUPPORTED".into());
                }
                let server = plain(&params["serverName"], 160)
                    .filter(|name| {
                        name.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    })
                    .ok_or(invalid)?;
                let description = plain(&params["message"], 2048).ok_or(invalid)?;
                Some(Approval {
                    kind: Some("mcp"),
                    detail: crate::approval::manager::redact_message(description),
                    cwd: String::new(),
                    reason: server.into(),
                })
            }
            Some("item/tool/requestUserInput") => None,
            _ => return Err("CODEX_INTERACTION_UNSUPPORTED".into()),
        };
        let mut ids = HashSet::new();
        let mut questions = Vec::new();
        let items = if approval.is_some() {
            &[][..]
        } else {
            params["questions"]
                .as_array()
                .filter(|items| (1..=8).contains(&items.len()))
                .ok_or(invalid)?
        };
        for item in items {
            let id = item["id"]
                .as_str()
                .and_then(native_item_id)
                .filter(|id| ids.insert(*id))
                .ok_or(invalid)?;
            let secret = item["isSecret"] == true;
            let mut options = Vec::new();
            if !item["options"].is_null() {
                let mut labels = HashSet::new();
                for option in item["options"]
                    .as_array()
                    .filter(|items| items.len() <= 12)
                    .ok_or(invalid)?
                {
                    let label = plain(&option["label"], 240)
                        .filter(|label| labels.insert(*label))
                        .ok_or(invalid)?;
                    options.push(Choice {
                        label: label.into(),
                        description: plain(&option["description"], 1024)
                            .unwrap_or_default()
                            .into(),
                    });
                }
            }
            let allow_custom = options.is_empty() || item["isOther"] == true;
            questions.push(Question {
                id: id.into(),
                header: plain(&item["header"], 160).unwrap_or_default().into(),
                question: plain(&item["question"], 4096).ok_or(invalid)?.into(),
                options,
                secret,
                allow_custom,
            });
        }
        self.0.push(Request {
            id: new_managed_session_id()?,
            thread: thread.ok_or(invalid)?.into(),
            turn_id: turn.ok_or(invalid)?.into(),
            native_id: native_id.clone(),
            questions,
            approval,
        });
        Ok(())
    }

    pub(super) fn list(&self, thread: &str, turn: &str) -> Value {
        json!(self
            .0
            .iter()
            .filter(|item| item.thread == thread && item.turn_id == turn)
            .collect::<Vec<_>>())
    }

    pub(super) fn allows_plugin_answer(&self, thread: &str, turn: &str, id: &str) -> bool {
        self.0.iter().any(|item| {
            item.thread == thread
                && item.turn_id == turn
                && item.id == id
                && item.approval.is_none()
                && item.questions.iter().all(|question| !question.secret)
        })
    }

    pub(super) fn answer(
        &mut self,
        thread: &str,
        turn: &str,
        id: &str,
        answers: Option<&BTreeMap<String, String>>,
        decision: Option<&str>,
        send: impl FnOnce(Value) -> Result<(), String>,
    ) -> Result<(), String> {
        let index = self
            .0
            .iter()
            .position(|item| item.thread == thread && item.turn_id == turn && item.id == id)
            .ok_or("SESSION_INTERACTION_EXPIRED")?;
        let item = &self.0[index];
        if let Some(approval) = item.approval.as_ref() {
            let is_mcp = approval.kind == Some("mcp");
            let decision = decision
                .filter(|value| matches!(*value, "accept" | "decline"))
                .filter(|_| answers.is_none())
                .ok_or("SESSION_INTERACTION_ANSWER_INVALID")?;
            let item = self.0.remove(index);
            return send(if is_mcp {
                json!({"id":item.native_id,"result":{"action":decision,"content":null}})
            } else {
                json!({"id":item.native_id,"result":{"decision":decision}})
            });
        }
        let answers = answers
            .filter(|_| decision.is_none())
            .ok_or("SESSION_INTERACTION_ANSWER_INVALID")?;
        let mut reply = serde_json::Map::new();
        if answers.len() != item.questions.len() {
            return Err("SESSION_INTERACTION_ANSWER_INVALID".into());
        }
        for question in &item.questions {
            let answer = answers
                .get(&question.id)
                .filter(|value| {
                    !value.trim().is_empty()
                        && value.len() <= 8192
                        && (question.allow_custom
                            || question
                                .options
                                .iter()
                                .any(|option| &option.label == *value))
                        && !value
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
                })
                .ok_or("SESSION_INTERACTION_ANSWER_INVALID")?;
            reply.insert(question.id.clone(), json!({"answers":[answer]}));
        }
        let item = self.0.remove(index);
        // Once a response is attempted, never replay it across a lost transport.
        send(json!({"id":item.native_id,"result":{"answers":reply}}))
    }

    pub(super) fn observe(&mut self, frame: &Value) {
        let params = &frame["params"];
        let Some(thread) = params["threadId"].as_str() else {
            return;
        };
        match frame["method"].as_str() {
            Some("turn/completed") => {
                if let Some(turn) = params["turn"]["id"].as_str() {
                    self.clear(thread, turn);
                }
            }
            Some("serverRequest/resolved") => self
                .0
                .retain(|item| item.thread != thread || item.native_id != params["requestId"]),
            _ => {}
        }
    }

    pub(super) fn clear(&mut self, thread: &str, turn: &str) {
        self.0
            .retain(|item| item.thread != thread || item.turn_id != turn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_tool_approval_is_scoped_and_accepts_once_without_persistence() {
        let mut questions = Questions::default();
        let mut frame = json!({"id":8,"method":"mcpServer/elicitation/request","params":{
            "threadId":"thread-a","turnId":"turn-a","serverName":"fixture","mode":"form",
            "message":"Allow fixture to run value?",
            "_meta":{"codex_approval_kind":"mcp_tool_call","persist":["session","always"]},
            "requestedSchema":{"type":"object","properties":{}}
        }});
        questions.receive(&frame).unwrap();
        let list = questions.list("thread-a", "turn-a");
        let id = list[0]["id"].as_str().unwrap();
        assert_eq!(list[0]["approval"]["kind"], "mcp");
        assert!(questions
            .answer("thread-a", "turn-b", id, None, Some("accept"), |_| Ok(()))
            .is_err());
        assert!(questions
            .answer("thread-a", "turn-a", id, None, Some("always"), |_| Ok(()))
            .is_err());
        questions
            .answer("thread-a", "turn-a", id, None, Some("accept"), |answer| {
                assert_eq!(
                    answer,
                    json!({"id":8,"result":{"action":"accept","content":null}})
                );
                Ok(())
            })
            .unwrap();
        assert!(questions
            .answer("thread-a", "turn-a", id, None, Some("accept"), |_| Ok(()))
            .is_err());
        frame["params"]["mode"] = json!("url");
        assert!(questions.receive(&frame).is_err());
        frame["params"]["mode"] = json!("form");
        frame["params"]["requestedSchema"]["properties"]["value"] = json!({"type":"string"});
        assert!(questions.receive(&frame).is_err());
    }

    #[test]
    fn proposal_questions_exclude_secrets_and_approvals() {
        let mut questions = Questions::default();
        questions.receive(&json!({"id":1,"method":"item/tool/requestUserInput","params":{
            "threadId":"t","turnId":"a","itemId":"normal","questions":[{"id":"detail","question":"Which option?"}]
        }})).unwrap();
        questions.receive(&json!({"id":2,"method":"item/tool/requestUserInput","params":{
            "threadId":"t","turnId":"a","itemId":"secret","questions":[{"id":"secret","question":"Secret?","isSecret":true}]
        }})).unwrap();
        questions
            .receive(
                &json!({"id":3,"method":"item/commandExecution/requestApproval","params":{
                    "threadId":"t","turnId":"a","itemId":"command","command":"git status","cwd":"."}
                }),
            )
            .unwrap();

        let visible = questions.list("t", "a");
        assert!(questions.allows_plugin_answer("t", "a", visible[0]["id"].as_str().unwrap()));
        assert!(!questions.allows_plugin_answer("t", "other", visible[0]["id"].as_str().unwrap()));
        for hidden in &visible.as_array().unwrap()[1..] {
            assert!(!questions.allows_plugin_answer("t", "a", hidden["id"].as_str().unwrap()));
        }
    }

    #[test]
    fn answer_is_bound_to_the_original_request_and_sent_once() {
        let mut questions = Questions::default();
        let received = json!({"id":"native-rpc","method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"a","itemId":"item",
            "questions":[{"id":"choice","question":"Which option?","options":[{"label":"One"}]},
                         {"id":"note","question":"Notes?"}]}});
        questions.receive(&received).unwrap();
        assert!(questions.receive(&received).is_err());
        let public = questions.list("t", "a");
        assert!(public[0].get("native_id").is_none());
        let id = public[0]["id"].as_str().unwrap();
        let answers = BTreeMap::from([
            ("choice".into(), "One".into()),
            ("note".into(), "test".into()),
        ]);
        assert!(questions
            .answer("other", "a", id, Some(&answers), None, |_| panic!())
            .is_err());
        assert!(questions
            .answer("t", "other", id, Some(&answers), None, |_| panic!())
            .is_err());
        assert!(questions
            .answer("t", "a", id, Some(&BTreeMap::new()), None, |_| panic!())
            .is_err());
        questions
            .answer("t", "a", id, Some(&answers), None, |response| {
                assert_eq!(
                    response,
                    json!({"id":"native-rpc","result":{"answers":{
                        "choice":{"answers":["One"]},"note":{"answers":["test"]}
                    }}})
                );
                Ok(())
            })
            .unwrap();
        assert!(questions
            .answer("t", "a", id, Some(&answers), None, |_| panic!())
            .is_err());
        questions.receive(&received).unwrap();
        questions.observe(&json!({"method":"serverRequest/resolved","params":{"threadId":"t","requestId":"native-rpc"}}));
        assert_eq!(questions.list("t", "a"), json!([]));
        questions.receive(&received).unwrap();
        questions.observe(
            &json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a"}}}),
        );
        assert_eq!(questions.list("t", "a"), json!([]));
    }
}
