//! Timing for authenticated managed Codex requests forwarded as native Responses SSE.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(crate) struct Sample {
    pub native: String,
    pub turn: String,
    pub response_key: String,
    pub request_id: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub first_text_ms: u64,
    pub generation_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn binds_native_metadata_and_only_times_complete_observed_text() {
        let thread = "01a244c6-46f9-7b21-aa1b-9e57722d2cf2";
        let turn = "01a244c6-47cc-7071-bdb1-36d3e42370d4";
        let mut headers = HashMap::from([
            ("thread-id".into(), thread.into()),
            ("session-id".into(), thread.into()),
            (
                "x-codex-turn-metadata".into(),
                json!({"thread_id":thread,"session_id":thread,
                "turn_id":turn,"root_turn_id":turn,"request_kind":"turn"})
                .to_string(),
            ),
        ]);
        let mut observed = Observation::from_headers(&headers, "model").unwrap();
        headers.insert("session-id".into(), turn.into());
        assert!(Observation::from_headers(&headers, "model").is_none());
        let event = |observed: &mut Observation, now, value: Value| observed.event("", &value, now);
        event(
            &mut observed,
            30,
            json!({"type":"response.created","response":{"id":"response"}}),
        );
        event(
            &mut observed,
            60,
            json!({"type":"response.output_text.delta","item_id":"msg","content_index":0,"delta":"First."}),
        );
        event(
            &mut observed,
            180,
            json!({"type":"response.output_text.delta","item_id":"msg","content_index":0,"delta":" Second."}),
        );
        assert!(observed.finish("request", 5).is_none());
        event(
            &mut observed,
            220,
            json!({"type":"response.output_text.done","item_id":"msg","content_index":0}),
        );
        let mut tools = observed.clone();
        let mut missing_text = observed.clone();
        event(
            &mut tools,
            240,
            json!({"type":"response.output_item.done","item":{"type":"function_call"}}),
        );
        let done = json!({"type":"response.completed","response":{"id":"response","status":"completed","model":"model",
            "usage":{"input_tokens":9,"output_tokens":7,"total_tokens":16,"output_tokens_details":{"reasoning_tokens":0}},
            "output":[{"id":"msg","type":"message","role":"assistant","content":[{"type":"output_text","text":"First. Second."}]}]}});
        event(&mut tools, 260, done.clone());
        let mut incomplete = done.clone();
        incomplete["response"]["output"][0]["content"][0]["text"] =
            json!("First. Missing. Second.");
        event(&mut missing_text, 260, incomplete);
        event(&mut observed, 260, done);
        let sample = observed.finish("request", 5).unwrap();
        assert_eq!(sample.first_text_ms, 55);
        assert_eq!(sample.generation_ms, Some(120));
        assert_eq!(tools.finish("request", 5).unwrap().generation_ms, None);
        assert_eq!(
            missing_text.finish("request", 5).unwrap().generation_ms,
            None
        );
    }
}

#[derive(Clone, Debug)]
pub(super) struct Observation {
    native: String,
    turn: String,
    model: String,
    response: Option<String>,
    item: Option<String>,
    text_start: Option<u64>,
    text_end: Option<u64>,
    text_digest: Sha256,
    text_done: bool,
    text_only: bool,
    completed: Option<(u64, u64, Option<u64>)>,
    broken: bool,
}

impl Observation {
    pub(super) fn from_headers(headers: &HashMap<String, String>, model: &str) -> Option<Self> {
        let native = headers.get("thread-id")?;
        let session = headers.get("session-id")?;
        let metadata: Value = serde_json::from_str(headers.get("x-codex-turn-metadata")?).ok()?;
        let turn = metadata["turn_id"].as_str()?;
        if native != session
            || metadata["thread_id"].as_str()? != native
            || metadata["session_id"].as_str()? != native
            || metadata["root_turn_id"].as_str()? != turn
            || metadata["request_kind"] != "turn"
            || !native_uuid(native)
            || !native_uuid(turn)
            || model.is_empty()
            || model.len() > 160
            || model.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            native: native.clone(),
            turn: turn.into(),
            model: model.into(),
            response: None,
            item: None,
            text_start: None,
            text_end: None,
            text_digest: Sha256::new(),
            text_done: false,
            text_only: true,
            completed: None,
            broken: false,
        })
    }

    pub(super) fn event(&mut self, envelope: &str, data: &Value, now: u64) {
        let kind = data["type"].as_str().unwrap_or_default();
        if (!envelope.is_empty() && envelope != kind) || self.completed.is_some() {
            self.broken = true;
            return;
        }
        match kind {
            "response.created" => {
                let id = data["response"]["id"]
                    .as_str()
                    .and_then(crate::session_service::runtime::events::native_item_id);
                if self.response.is_some() || id.is_none() {
                    self.broken = true;
                } else {
                    self.response = id.map(str::to_owned);
                }
            }
            "response.output_text.delta"
                if data["delta"].as_str().is_some_and(|part| !part.is_empty()) =>
            {
                if self.response.is_none() {
                    self.broken = true;
                }
                self.text_start.get_or_insert(now);
                self.text_end = Some(now);
                if let Some(delta) = data["delta"].as_str() {
                    self.text_digest.update(delta.as_bytes());
                }
                let item = data["item_id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 512);
                if item.is_none()
                    || self
                        .item
                        .as_deref()
                        .is_some_and(|previous| item != Some(previous))
                    || self.text_done
                    || data["content_index"].as_u64() != Some(0)
                {
                    self.text_only = false;
                }
                self.item = item.map(str::to_owned);
            }
            "response.output_text.done" => {
                if self.text_start.is_some()
                    && self
                        .item
                        .as_deref()
                        .is_some_and(|id| data["item_id"].as_str() == Some(id))
                    && data["content_index"].as_u64() == Some(0)
                    && !self.text_done
                {
                    self.text_done = true;
                } else {
                    self.text_only = false;
                }
            }
            "response.output_item.added" | "response.output_item.done" => {
                self.text_only &=
                    data["item"]["type"] == "message" && data["item"]["role"] == "assistant";
            }
            "response.completed" => {
                let response = &data["response"];
                let usage = &response["usage"];
                let balanced = usage["input_tokens"]
                    .as_u64()
                    .zip(usage["output_tokens"].as_u64())
                    .filter(|(input, output)| {
                        *input <= u64::from(u32::MAX)
                            && *output <= u64::from(u32::MAX)
                            && usage["total_tokens"].as_u64() == Some(input + output)
                    });
                if self.response.is_none()
                    || response["id"].as_str() != self.response.as_deref()
                    || response["status"] != "completed"
                    || response["model"].as_str() != Some(self.model.as_str())
                {
                    self.broken = true;
                }
                self.text_only &= response["output"].as_array().is_some_and(|items| {
                    items.len() == 1
                        && items[0]["id"].as_str() == self.item.as_deref()
                        && items[0]["type"] == "message"
                        && items[0]["role"] == "assistant"
                        && items[0]["content"].as_array().is_some_and(|parts| {
                            parts.len() == 1
                                && parts[0]["type"] == "output_text"
                                && parts[0]["text"].as_str().is_some_and(|text| {
                                    Sha256::digest(text.as_bytes())
                                        == self.text_digest.clone().finalize()
                                })
                        })
                });
                self.completed = balanced.map(|(input, output)| {
                    (
                        input,
                        output,
                        usage["output_tokens_details"]["reasoning_tokens"].as_u64(),
                    )
                });
            }
            _ => {}
        }
    }

    pub(super) fn finish(&self, request_id: &str, upstream_start_ms: u64) -> Option<Sample> {
        if self.broken {
            return None;
        }
        let (input, output, reasoning) = self.completed?;
        let text_start = self.text_start?;
        let first_text_ms = text_start.checked_sub(upstream_start_ms)?;
        let generation_ms =
            if self.text_only && self.text_done && reasoning == Some(0) && output > 0 {
                self.text_end
                    .and_then(|end| end.checked_sub(text_start))
                    .filter(|duration| *duration > 0)
            } else {
                None
            };
        Some(Sample {
            native: self.native.clone(),
            turn: self.turn.clone(),
            response_key: crate::session_service::runtime::codex_usage::response_key(
                self.response.as_deref()?,
            ),
            request_id: request_id.into(),
            model: self.model.clone(),
            input_tokens: input,
            output_tokens: output,
            first_text_ms,
            generation_ms,
        })
    }
}

fn native_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}
