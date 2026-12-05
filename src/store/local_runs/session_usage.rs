use super::*;
use crate::app::inference_gateway::conversation_timing::Sample;
use crate::session_service::runtime::codex_usage::Tokens;
use serde_json::json;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS managed_session_response_usage(
        session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
        response_key TEXT NOT NULL,
        turn_id TEXT NOT NULL,
        input_tokens INTEGER NOT NULL,
        output_tokens INTEGER NOT NULL,
        cache_read INTEGER,
        cache_write INTEGER,
        reasoning INTEGER,
        conflicted INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(session_id, response_key)
    );
    CREATE TABLE IF NOT EXISTS managed_session_response_timing(
        session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
        response_key TEXT NOT NULL,
        turn_id TEXT NOT NULL,
        gateway_request_id TEXT NOT NULL,
        recorded_at_ms INTEGER NOT NULL,
        model TEXT NOT NULL,
        input_tokens INTEGER NOT NULL,
        output_tokens INTEGER NOT NULL,
        first_text_ms INTEGER NOT NULL,
        generation_ms INTEGER,
        conflicted INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(session_id,response_key)
    );";

impl LocalRunLedger {
    pub(crate) fn record_conversation_timing(
        &self,
        sample: &Sample,
    ) -> Result<bool, Box<dyn Error>> {
        let connection = self.connection()?;
        connection.busy_timeout(Duration::from_millis(50))?;
        Ok(connection.execute(
            "INSERT INTO managed_session_response_timing
             (session_id,response_key,turn_id,gateway_request_id,recorded_at_ms,model,
              input_tokens,output_tokens,first_text_ms,generation_ms)
             SELECT s.session_id,?3,?4,?5,?6,?7,?8,?9,?10,?11
             FROM managed_sessions s JOIN managed_session_service_route r ON r.session_id=s.session_id
             WHERE s.runtime_provider=?1 AND s.provider_session_id=?2
                 AND json_extract(r.route_json,'$.protocol')='openai-responses'
                 AND json_extract(r.route_json,'$.model_id')=?7
                 AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
             ON CONFLICT(session_id,response_key) DO UPDATE SET conflicted=1
             WHERE gateway_request_id<>excluded.gateway_request_id OR turn_id<>excluded.turn_id
                OR model<>excluded.model OR input_tokens<>excluded.input_tokens OR output_tokens<>excluded.output_tokens
                OR first_text_ms<>excluded.first_text_ms OR generation_ms IS NOT excluded.generation_ms",
            params![crate::runtime::PROVIDER_CODEX,sample.native,sample.response_key,sample.turn,
                sample.request_id,chrono::Utc::now().timestamp_millis(),sample.model,sample.input_tokens,
                sample.output_tokens,sample.first_text_ms,sample.generation_ms],
        )? > 0)
    }

    pub(crate) fn record_conversation_response(
        &self,
        session: &str,
        native: &str,
        turn: &str,
        response: &str,
        tokens: &Tokens,
    ) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        connection.busy_timeout(Duration::from_millis(50))?;
        connection.execute(
            "INSERT INTO managed_session_response_usage
             (session_id,response_key,turn_id,input_tokens,output_tokens,cache_read,cache_write,reasoning)
             SELECT session_id,?4,?5,?6,?7,?8,?9,?10 FROM managed_sessions
             WHERE session_id=?1 AND runtime_provider=?2 AND provider_session_id=?3
               AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=?1)
             ON CONFLICT(session_id,response_key) DO UPDATE SET conflicted=1
             WHERE turn_id<>excluded.turn_id OR input_tokens<>excluded.input_tokens
                OR output_tokens<>excluded.output_tokens OR cache_read IS NOT excluded.cache_read
                OR cache_write IS NOT excluded.cache_write OR reasoning IS NOT excluded.reasoning",
            params![session,crate::runtime::PROVIDER_CODEX,native,response,turn,
                tokens.input,tokens.output,tokens.cache_read,tokens.cache_write,tokens.reasoning],
        )?;
        Ok(())
    }

    pub(crate) fn conversation_token_usage(&self, root: &str) -> Result<Value, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "WITH members AS (
                 SELECT ?1 AS id
                 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1
             ), latest AS (
                 SELECT json_extract(e.payload_json,'$.runtime_provider') AS provider,
                        json_extract(e.payload_json,'$.provider_session_id') AS native,
                        json_extract(e.payload_json,'$.turn_id') AS turn
                 FROM managed_session_events e
                 WHERE e.session_id=?1
                   AND CASE WHEN json_valid(e.payload_json)
                       THEN json_extract(e.payload_json,'$.event_type')='turn.started' ELSE 0 END
                   AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
                         WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
                 ORDER BY e.sequence DESC LIMIT 1
             ), samples AS (
                 SELECT u.*, coalesce(s.runtime_provider=l.provider
                         AND s.provider_session_id=l.native AND u.turn_id=l.turn, 0) AS current_turn
                 FROM members m JOIN managed_sessions s ON s.session_id=m.id
                 JOIN managed_session_response_usage u ON u.session_id=s.session_id
                 LEFT JOIN latest l ON 1=1
                 WHERE s.runtime_provider=?2 AND u.conflicted=0
                   AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
             )
             SELECT current_turn,COUNT(*),SUM(input_tokens),SUM(output_tokens),
                    CASE WHEN COUNT(cache_read)=COUNT(*) THEN SUM(cache_read) END,
                    CASE WHEN COUNT(cache_write)=COUNT(*) THEN SUM(cache_write) END,
                    CASE WHEN COUNT(reasoning)=COUNT(*) THEN SUM(reasoning) END
             FROM samples GROUP BY current_turn",
        )?;
        let mut total = UsageTotals::default();
        let mut turn = UsageTotals::default();
        let mut rows = statement.query(params![root, crate::runtime::PROVIDER_CODEX])?;
        while let Some(row) = rows.next()? {
            let count = row.get(1)?;
            let usage = UsageTotals {
                requests: count,
                input: row.get(2)?,
                output: row.get(3)?,
                cache_read: row.get(4)?,
                cache_write: row.get(5)?,
                reasoning: row.get(6)?,
            };
            if row.get::<_, bool>(0)? {
                turn = usage;
            } else {
                total = usage;
            }
        }
        total.merge(&turn);
        Ok(json!({
            "source":"personal.codex",
            "turn":(turn.requests>0).then_some(turn),
            "session":(total.requests>0).then_some(total),
        }))
    }

    pub(crate) fn conversation_output_timing(&self, root: &str) -> Result<Value, Box<dyn Error>> {
        let connection = self.connection()?;
        let (first, latest, mean) = connection.query_row(
            "WITH members AS (
                 SELECT ?1 AS id
                 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1
             ), paired AS MATERIALIZED (
                 SELECT t.session_id,t.response_key,t.model,t.output_tokens,t.first_text_ms,
                        t.recorded_at_ms,t.gateway_request_id,
                        CASE WHEN u.reasoning=0 THEN t.generation_ms END AS generation_ms
                 FROM members m JOIN managed_session_response_timing t ON t.session_id=m.id
                 JOIN managed_session_response_usage u USING(session_id,response_key,turn_id,input_tokens,output_tokens)
                 WHERE t.conflicted=0 AND u.conflicted=0
                    AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=t.session_id)
             ), speed AS (
                 SELECT * FROM paired WHERE generation_ms>0 AND output_tokens>0
             )
             SELECT (SELECT json_object('ms',first_text_ms,'model',model) FROM paired
                       ORDER BY recorded_at_ms DESC,gateway_request_id DESC LIMIT 1),
                    (SELECT json_object('tps',1000.0*output_tokens/generation_ms,'model',model) FROM speed
                       ORDER BY recorded_at_ms DESC,gateway_request_id DESC LIMIT 1),
                    (SELECT json_object('tps',1000.0*SUM(output_tokens)/SUM(generation_ms),'samples',COUNT(*))
                       FROM speed HAVING COUNT(*)>0)",
            [root],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        )?;
        let decode = |text: Option<String>| -> Result<Value, serde_json::Error> {
            text.map_or(Ok(Value::Null), |text| serde_json::from_str(&text))
        };
        Ok(
            json!({"latest_first_output":decode(first)?,"latest_speed":decode(latest)?,"average_speed":decode(mean)?}),
        )
    }
}

#[derive(Default, Serialize)]
struct UsageTotals {
    requests: u64,
    input: u64,
    output: u64,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
}

impl UsageTotals {
    fn merge(&mut self, other: &Self) {
        if other.requests == 0 {
            return;
        }
        let sum = |left: Option<u64>, right| {
            if self.requests == 0 {
                right
            } else {
                left.zip(right)
                    .and_then(|(left, right)| left.checked_add(right))
            }
        };
        self.cache_read = sum(self.cache_read, other.cache_read);
        self.cache_write = sum(self.cache_write, other.cache_write);
        self.reasoning = sum(self.reasoning, other.reasoning);
        self.input += other.input;
        self.output += other.output;
        self.requests += other.requests;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };

    #[test]
    fn counts_exact_responses_once_by_segment_and_excludes_conflicts() {
        let temp =
            std::env::temp_dir().join(format!("himind-usage-{:016x}", rand::random::<u64>()));
        let ledger = LocalRunLedger::new(temp.join("usage.db"));
        let provider = crate::runtime::PROVIDER_CODEX;
        let register = |name| {
            let reference =
                SessionRuntimeReference::new_managed(provider, name, None, None).unwrap();
            ledger.register_session_binding(&reference).unwrap()
        };
        let root = register("native-root");
        let next = register("native-segment");
        let foreign = register("native-foreign");
        let connection = ledger.connection().unwrap();
        connection.execute(
            "INSERT INTO managed_session_segments(root_id, number, internal_id, activation_request) VALUES(?1,1,?2,'switch')",
            params![root.session_id,next.session_id],
        ).unwrap();
        let start = |reference: &SessionRuntimeReference, event_id: &str, turn: &str| {
            ledger
                .append_session_event(&SessionRuntimeEvent {
                    runtime_provider: provider.into(),
                    provider_session_id: reference.provider_session_id.clone(),
                    provider_event_id: event_id.into(),
                    provider_sequence: None,
                    turn_id: Some(turn.into()),
                    occurred_at_ms: None,
                    event_type: "turn.started".into(),
                    payload: json!({}),
                })
                .unwrap();
        };
        start(&root, "root-start", "same-turn");
        start(&next, "next-start", "same-turn");
        let one = Tokens {
            input: 13,
            output: 7,
            cache_read: Some(3),
            cache_write: None,
            reasoning: Some(0),
        };
        let record = |reference: &SessionRuntimeReference, response: &str, turn: &str| {
            ledger
                .record_conversation_response(
                    &reference.session_id,
                    &reference.provider_session_id,
                    turn,
                    response,
                    &one,
                )
                .unwrap();
        };
        record(&root, "same-response", "same-turn");
        record(&root, "same-response", "same-turn");
        record(&next, "same-response", "same-turn");
        record(&next, "second-response", "same-turn");
        record(&next, "conflict", "same-turn");
        record(&next, "conflict", "different-turn");
        record(&foreign, "private", "same-turn");
        ledger
            .record_conversation_response(
                &root.session_id,
                &foreign.provider_session_id,
                "same-turn",
                "wrong-id",
                &one,
            )
            .unwrap();
        let expected = ledger.conversation_token_usage(&root.session_id).unwrap();
        assert_eq!(expected["turn"]["requests"], 2);
        assert_eq!(expected["session"]["requests"], 3);
        assert_eq!(expected["session"]["input"], 39);
        assert_eq!(expected["session"]["cache_read"], 9);
        assert!(expected["session"]["cache_write"].is_null());
        let route = crate::session_service::service_routes::ServiceRoute {
            service_id: "test".into(),
            model_id: "model".into(),
            protocol: "openai-responses".into(),
            revision: "fixture".into(),
        };
        ledger
            .register_native_session_service_route(&next.session_id, &route)
            .unwrap();
        let sample = Sample {
            native: next.provider_session_id.clone(),
            turn: "same-turn".into(),
            response_key: "same-response".into(),
            request_id: "request-1".into(),
            model: "model".into(),
            input_tokens: 13,
            output_tokens: 7,
            first_text_ms: 220,
            generation_ms: Some(500),
        };
        assert!(ledger.record_conversation_timing(&sample).unwrap());
        assert!(!ledger.record_conversation_timing(&sample).unwrap());
        let mut unmatched = sample.clone();
        unmatched.response_key = "unmatched".into();
        assert!(ledger.record_conversation_timing(&unmatched).unwrap());
        let timing = ledger.conversation_output_timing(&root.session_id).unwrap();
        assert_eq!(timing["latest_first_output"]["ms"], 220);
        assert_eq!(timing["average_speed"]["tps"], 14.0);
        assert_eq!(timing["average_speed"]["samples"], 1);
        let mut second = sample.clone();
        second.response_key = "second-response".into();
        second.request_id = "request-2".into();
        second.generation_ms = Some(1500);
        assert!(ledger.record_conversation_timing(&second).unwrap());
        let timing = ledger.conversation_output_timing(&root.session_id).unwrap();
        assert_eq!(timing["average_speed"]["tps"], 7.0);
        assert_eq!(timing["average_speed"]["samples"], 2);
        second.request_id = "request-duplicate".into();
        assert!(ledger.record_conversation_timing(&second).unwrap());
        assert_eq!(
            ledger.conversation_output_timing(&root.session_id).unwrap()["average_speed"]
                ["samples"],
            1
        );
        connection.execute(
            "INSERT INTO managed_session_reverted_turns(session_id,turn_id,request_id) VALUES(?1,'same-turn','revert')",
            [&root.session_id],
        ).unwrap();
        let reverted = ledger.conversation_token_usage(&root.session_id).unwrap();
        assert!(reverted["turn"].is_null());
        assert_eq!(reverted["session"], expected["session"]);
        drop(connection);
        std::fs::remove_file(ledger.path()).unwrap();
        std::fs::remove_dir(temp).unwrap();
    }
}
