//! Process-local presentation. Preview text is never part of an event or cursor.
use super::events::native_item_id;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 16 * 1024;
const PREFIX_BYTES: usize = 4 * 1024;
const MAX_SESSIONS: usize = 64;
const TTL: Duration = Duration::from_secs(45);

#[derive(Clone, serde::Deserialize, Serialize)]
pub(crate) struct Preview {
    turn_id: String,
    after_provider_sequence: Option<i64>,
    settled_event_id: Option<String>,
    content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<String>,
}

struct Entry {
    id: String,
    text: Preview,
    last_write: Instant,
    last_notice: Option<Instant>,
    stream_id: String,
    written_bytes: usize,
}

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(crate) fn snapshot(session: &str) -> Option<Preview> {
    let entries = cache().lock().ok()?;
    let entry = entries.get(session)?;
    (entry.last_write.elapsed() < TTL
        && (!entry.text.content.trim().is_empty()
            || entry
                .text
                .continuation
                .as_ref()
                .is_some_and(|tail| !tail.trim().is_empty())))
    .then(|| entry.text.clone())
}

pub(crate) fn live(session: &str, known: Option<(&str, usize)>) -> Value {
    let Ok(entries) = cache().lock() else {
        return Value::Null;
    };
    let Some(entry) = entries
        .get(session)
        .filter(|entry| entry.last_write.elapsed() < TTL)
    else {
        return Value::Null;
    };
    if entry.written_bytes == 0 {
        return Value::Null;
    }
    let tail = entry
        .text
        .continuation
        .as_deref()
        .unwrap_or(&entry.text.content);
    let tail_start = entry.written_bytes.saturating_sub(tail.len());
    let position = known
        .filter(|(id, offset)| {
            *id == entry.stream_id
                && *offset >= tail_start
                && *offset <= entry.written_bytes
                && tail.is_char_boundary(*offset - tail_start)
        })
        .filter(|(_, offset)| {
            // A reader whose version held the whole reply needs the opening/tail
            // split before applying incremental updates to that presentation.
            entry.text.continuation.is_none() || *offset > MAX_BYTES
        });
    serde_json::json!({
        "id": entry.stream_id,
        "size": entry.written_bytes,
        "tail_start": tail_start,
        "preview": position.is_none().then_some(&entry.text),
        "delta": position.map(|(_, offset)| &tail[offset - tail_start..]),
    })
}

pub(super) fn begin(
    session: &str,
    turn: &str,
    item: &str,
    after: Option<i64>,
    settled_event_id: Option<String>,
) {
    if let Ok(mut entries) = cache().lock() {
        entries.retain(|_, entry| entry.last_write.elapsed() < TTL);
        if entries.len() >= MAX_SESSIONS && !entries.contains_key(session) {
            return;
        }
        entries.insert(
            session.into(),
            Entry {
                id: item.into(),
                text: Preview {
                    turn_id: turn.into(),
                    after_provider_sequence: after,
                    settled_event_id,
                    content: String::new(),
                    continuation: None,
                },
                last_write: Instant::now(),
                last_notice: None,
                stream_id: format!("{:016x}", rand::random::<u64>()),
                written_bytes: 0,
            },
        );
    }
}

pub(super) fn append(session: &str, turn: &str, item: &str, delta: &str) {
    let grew = if let Ok(mut entries) = cache().lock() {
        if let Some(entry) = entries.get_mut(session).filter(|entry| {
            entry.id == item && entry.text.turn_id == turn && entry.last_write.elapsed() < TTL
        }) {
            if let Some(tail) = entry.text.continuation.as_mut() {
                append_tail(tail, delta, MAX_BYTES - PREFIX_BYTES);
            } else if entry.text.content.len() + delta.len() > MAX_BYTES {
                let split = PREFIX_BYTES.min(entry.text.content.len());
                let mut prefix = split;
                while !entry.text.content.is_char_boundary(prefix) {
                    prefix -= 1;
                }
                let mut tail = entry.text.content.split_off(prefix);
                if split < PREFIX_BYTES {
                    let mut extra = (PREFIX_BYTES - split).min(delta.len());
                    while !delta.is_char_boundary(extra) {
                        extra -= 1;
                    }
                    entry.text.content.push_str(&delta[..extra]);
                }
                append_tail(&mut tail, delta, MAX_BYTES - PREFIX_BYTES);
                entry.text.continuation = Some(tail);
            } else {
                entry.text.content.push_str(delta);
            }
            entry.written_bytes = entry.written_bytes.saturating_add(delta.len());
            entry.last_write = Instant::now();
            if !delta.is_empty()
                && entry
                    .last_notice
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(40))
            {
                entry.last_notice = Some(entry.last_write);
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };
    if grew {
        let _ = crate::session_service::changes::preview_updates().send(session.to_owned());
    }
}

fn append_tail(tail: &mut String, delta: &str, limit: usize) {
    let mut from_delta = delta.len().saturating_sub(limit);
    while !delta.is_char_boundary(from_delta) {
        from_delta += 1;
    }
    let part = &delta[from_delta..];
    let mut remove = (tail.len() + part.len()).saturating_sub(limit);
    while !tail.is_char_boundary(remove) {
        remove += 1;
    }
    tail.drain(..remove);
    tail.push_str(part);
}

pub(super) fn clear(session: &str, turn: Option<&str>, item: Option<&str>) {
    if let Ok(mut entries) = cache().lock() {
        if entries.get(session).is_some_and(|entry| {
            turn.is_none_or(|turn| entry.text.turn_id == turn)
                && item.is_none_or(|id| entry.id == id)
        }) {
            entries.remove(session);
            let _ = crate::session_service::changes::preview_updates().send(session.to_owned());
        }
    }
}

struct DshAttempt {
    id: String,
    turn: String,
    next_index: u64,
}

/// Fold one DSH session/follow presentation stream. A new start or opening
/// baseline is required after an unknown attempt or a missed chunk.
pub(super) struct DshFollow<'a> {
    session: &'a str,
    expected_turn: &'a str,
    revision: Option<u64>,
    active: Option<DshAttempt>,
}

impl<'a> DshFollow<'a> {
    pub(super) fn for_turn(session: &'a str, expected_turn: &'a str) -> Self {
        Self {
            session,
            expected_turn,
            revision: None,
            active: None,
        }
    }

    fn retire(&mut self) {
        if let Some(active) = self.active.take() {
            clear(self.session, Some(&active.turn), Some(&active.id));
        }
    }

    fn start(&mut self, frame: &Value, next_index: u64) {
        self.retire();
        let Some(id) = frame["attemptId"].as_str().and_then(native_item_id) else {
            return;
        };
        let (Some(turn), Some(after)) = (frame["turn"].as_u64(), frame["startedAfterSeq"].as_i64())
        else {
            return;
        };
        if after < -1 {
            return;
        }
        let turn = format!("turn-{turn}");
        if turn != self.expected_turn {
            return;
        }
        begin(self.session, &turn, id, Some(after), None);
        self.active = Some(DshAttempt {
            id: id.into(),
            turn,
            next_index,
        });
    }

    pub(super) fn observe(&mut self, frame: &Value) {
        if frame["type"] != "item" {
            self.retire();
            self.revision = None;
            return;
        }
        let item = &frame["value"];
        if item["type"] == "snapshot" {
            self.retire();
            let opening = &item["assistantStream"];
            self.revision = opening["revision"].as_u64();
            let attempt = &opening["activeAttempt"];
            if let (Some(index), Some(stream)) =
                (attempt["nextIndex"].as_u64(), attempt["stream"].as_array())
            {
                self.start(attempt, index);
                if let Some(active) = &self.active {
                    for record in stream {
                        match record["type"].as_str() {
                            Some("text-chunks") => {
                                if let Some(texts) = record["texts"].as_array() {
                                    for text in texts.iter().filter_map(Value::as_str) {
                                        append(self.session, &active.turn, &active.id, text);
                                    }
                                }
                            }
                            Some("chunk") => self.text_chunk(active, &record["chunk"]),
                            _ => {}
                        }
                    }
                }
            }
            return;
        }
        if item["type"] != "assistant-stream" {
            return;
        }
        let frame = &item["frame"];
        let Some(revision) = frame["revision"].as_u64() else {
            self.retire();
            return;
        };
        if frame["type"] == "start" {
            self.revision = Some(revision);
            self.start(frame, 0);
            return;
        }
        let contiguous = self.revision.and_then(|r| r.checked_add(1)) == Some(revision);
        self.revision = Some(revision);
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if !contiguous
            || frame["attemptId"].as_str() != Some(active.id.as_str())
            || frame["index"].as_u64() != Some(active.next_index)
            || frame["type"] != "chunk"
        {
            self.retire();
            return;
        }
        active.next_index = active.next_index.saturating_add(1);
        if let Some(active) = &self.active {
            self.text_chunk(active, &frame["chunk"]);
        }
    }

    fn text_chunk(&self, active: &DshAttempt, chunk: &Value) {
        if chunk["type"] == "text-delta" {
            if let Some(text) = chunk["text"].as_str() {
                append(self.session, &active.turn, &active.id, text);
            }
        }
    }
}

impl Drop for DshFollow<'_> {
    fn drop(&mut self) {
        self.retire();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn long_preview_keeps_the_opening_and_latest_text_within_its_cap() {
        let session = "fixture:bounded-live-preview";
        begin(session, "turn", "item", None, None);
        append(
            session,
            "turn",
            "item",
            &format!("开头{}", "测试🙂".repeat(4_000)),
        );
        append(session, "turn", "item", "新段落");
        let shown = snapshot(session).unwrap();
        let continuation = shown.continuation.unwrap();
        assert!(shown.content.starts_with("开头"));
        assert!(continuation.ends_with("新段落"));
        assert!(shown.content.len() + continuation.len() <= MAX_BYTES);
        clear(session, Some("turn"), Some("item"));
        assert!(snapshot(session).is_none());
    }

    #[test]
    fn dsh_accepts_only_visible_text_and_discards_an_attempt_after_gap_or_end() {
        let session = "fixture:dsh-live-preview";
        let mut dsh = DshFollow::for_turn(session, "turn-7");
        let frame =
            |frame| json!({"type":"item","value":{"type":"assistant-stream","frame":frame}});
        dsh.observe(&frame(
            json!({"type":"start","attemptId":"live","turn":7,"revision":1,"startedAfterSeq":9}),
        ));
        dsh.observe(&frame(
            json!({"type":"chunk","attemptId":"live","revision":2,"index":0,
            "chunk":{"type":"reasoning-delta","text":"private"}}),
        ));
        assert!(snapshot(session).is_none());
        dsh.observe(&frame(
            json!({"type":"chunk","attemptId":"live","revision":3,"index":1,
            "chunk":{"type":"text-delta","text":"## 预览"}}),
        ));
        let shown = snapshot(session).unwrap();
        assert_eq!(shown.content, "## 预览");
        assert_eq!(shown.after_provider_sequence, Some(9));
        assert_eq!(shown.turn_id, "turn-7");
        dsh.observe(&frame(
            json!({"type":"chunk","attemptId":"live","revision":5,"index":3,
            "chunk":{"type":"text-delta","text":"gap"}}),
        ));
        assert!(snapshot(session).is_none());
        dsh.observe(&json!({"type":"item","value":{"type":"snapshot","assistantStream":{
            "revision":6,"activeAttempt":{"attemptId":"live","turn":7,"startedAfterSeq":9,"nextIndex":5,
                "stream":[{"type":"text-chunks","texts":["## ","恢复"]},{"type":"reasoning-chunks","texts":["private"]}]}
        }}}));
        assert_eq!(snapshot(session).unwrap().content, "## 恢复");
        dsh.observe(&frame(
            json!({"type":"end","attemptId":"live","revision":7,"index":5}),
        ));
        assert!(snapshot(session).is_none());
    }
}
