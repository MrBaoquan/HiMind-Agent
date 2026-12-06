use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct SessionRequestRecord {
    pub request_id: String,
    pub operation: String,
    pub state: String,
    pub payload: Value,
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_reservation_is_atomic_and_payload_identity_survives_reopen() {
        let root = std::env::temp_dir().join(format!(
            "himind-request-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    ledger
                        .reserve_session_request(
                            "request-dedupe-01",
                            "send",
                            &"0".repeat(64),
                            &json!({"session_id":"fixture"}),
                        )
                        .unwrap()
                        .0
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .filter(|new| *new)
                .count(),
            1
        );
        assert!(ledger
            .reserve_session_request("request-dedupe-01", "send", &"1".repeat(64), &json!({}))
            .unwrap_err()
            .to_string()
            .contains("SESSION_REQUEST_ID_CONFLICT"));
        ledger
            .update_session_request(
                "request-dedupe-01",
                "prepared",
                "indeterminate",
                &json!({"session_id":"fixture"}),
            )
            .unwrap();
        assert!(ledger
            .update_session_request("request-dedupe-01", "prepared", "accepted", &json!({}))
            .is_err());
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened
                .session_request("request-dedupe-01")
                .unwrap()
                .unwrap()
                .state,
            "indeterminate"
        );
        assert!(
            !reopened
                .reserve_session_request(
                    "request-dedupe-01",
                    "send",
                    &"0".repeat(64),
                    &json!({"session_id":"fixture"})
                )
                .unwrap()
                .0
        );
    }
}

impl LocalRunLedger {
    pub(crate) fn reserve_session_request(
        &self,
        request_id: &str,
        operation: &str,
        fingerprint: &str,
        intent: &Value,
    ) -> Result<(bool, SessionRequestRecord), Box<dyn Error>> {
        if !(8..=128).contains(&request_id.len())
            || !request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
            || fingerprint.len() != 64
            || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            || operation.len() > 64
            || operation.is_empty()
        {
            return Err(std::io::Error::other("SESSION_REQUEST_INVALID").into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing:Option<(String,String,String,String,i64)>=transaction.query_row("SELECT operation,fingerprint,state,payload_json,updated_at FROM managed_session_requests WHERE request_id=?1",params![request_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).optional()?;
        if let Some((op, hash, state, payload, time)) = existing {
            if op != operation || hash != fingerprint {
                return Err(std::io::Error::other("SESSION_REQUEST_ID_CONFLICT").into());
            }
            return Ok((
                false,
                SessionRequestRecord {
                    request_id: request_id.into(),
                    operation: op,
                    state,
                    payload: serde_json::from_str(&payload)?,
                    updated_at: time,
                },
            ));
        }
        // Check visibility in the same write transaction as the intent insert.
        // Existing receipts still support idempotent reads after soft deletion.
        if operation == "send"
            && session_catalog::session_is_deleted_in(
                &transaction,
                intent["session_id"].as_str().unwrap_or_default(),
            )?
        {
            return Err("SESSION_DELETED".into());
        }
        let time = unix_now_string().parse::<i64>()?;
        let payload = serde_json::to_string(intent)?;
        if payload.len() > 65_536 {
            return Err(std::io::Error::other("SESSION_REQUEST_INVALID").into());
        }
        transaction.execute(
            "INSERT INTO managed_session_requests VALUES(?1,?2,?3,'prepared',?4,?5)",
            params![request_id, operation, fingerprint, payload, time],
        )?;
        transaction.commit()?;
        Ok((
            true,
            SessionRequestRecord {
                request_id: request_id.into(),
                operation: operation.into(),
                state: "prepared".into(),
                payload: intent.clone(),
                updated_at: time,
            },
        ))
    }

    pub(crate) fn session_request(
        &self,
        request_id: &str,
    ) -> Result<Option<SessionRequestRecord>, Box<dyn Error>> {
        let row:Option<(String,String,String,i64)>=self.connection()?.query_row("SELECT operation,state,payload_json,updated_at FROM managed_session_requests WHERE request_id=?1",params![request_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
        row.map(|(operation, state, json, updated_at)| {
            Ok(SessionRequestRecord {
                request_id: request_id.into(),
                operation,
                state,
                payload: serde_json::from_str(&json)?,
                updated_at,
            })
        })
        .transpose()
    }

    pub(crate) fn update_session_request(
        &self,
        request_id: &str,
        expected: &str,
        state: &str,
        payload: &Value,
    ) -> Result<(), Box<dyn Error>> {
        if !matches!(
            state,
            "accepted" | "external_created" | "indeterminate" | "rejected"
        ) || serde_json::to_vec(payload)?.len() > 65_536
        {
            return Err(std::io::Error::other("SESSION_REQUEST_INVALID").into());
        }
        let changed=self.connection()?.execute("UPDATE managed_session_requests SET state=?3,payload_json=?4,updated_at=?5 WHERE request_id=?1 AND state=?2",params![request_id,expected,state,serde_json::to_string(payload)?,unix_now_string().parse::<i64>()?])?;
        if changed != 1 {
            let existing = self.session_request(request_id)?;
            if existing.is_some_and(|r| r.state == state && r.payload == *payload) {
                return Ok(());
            }
            return Err(std::io::Error::other("SESSION_REQUEST_STATE_CHANGED").into());
        }
        Ok(())
    }

    pub(crate) fn record_switch_create_receipt(
        &self,
        request_id: &str,
        payload: &Value,
    ) -> Result<(), Box<dyn Error>> {
        let payload_json = serde_json::to_string(payload)?;
        if !request_id.starts_with("switch-") || payload_json.len() > 65_536 {
            return Err(std::io::Error::other("SESSION_REQUEST_INVALID").into());
        }
        // A caller can mark the receipt unknown while the native create runs.
        // Publish from either state in one compare-and-set without replacing a
        // different native result or a definitive rejection.
        let changed = self.connection()?.execute(
            "UPDATE managed_session_requests
             SET state='external_created',payload_json=?2,updated_at=?3
             WHERE request_id=?1 AND operation='create' AND state IN ('prepared','indeterminate')",
            params![request_id, payload_json, unix_now_string().parse::<i64>()?],
        )?;
        if changed != 1
            && !self.session_request(request_id)?.is_some_and(|record| {
                record.operation == "create"
                    && record.state == "external_created"
                    && record.payload == *payload
            })
        {
            return Err(std::io::Error::other("SESSION_REQUEST_STATE_CHANGED").into());
        }
        Ok(())
    }
}
