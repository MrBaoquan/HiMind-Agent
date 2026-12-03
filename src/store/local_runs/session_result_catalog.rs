//! Public conversation-to-artifact references only. Opening or reading an output
//! still uses workflow_artifacts and its original workspace/version checks.
use super::*;
use serde_json::json;

fn text<'a>(value: &'a Value, key: &str, max: usize) -> Option<&'a str> {
    value[key].as_str().filter(|value| {
        !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
    })
}

fn read(connection: &mut Connection, limit: usize) -> Result<Value, Box<dyn Error>> {
    if !(1..=2000).contains(&limit) {
        return Err("WORK_RESULT_LIMIT_INVALID".into());
    }
    let transaction = connection.transaction()?;
    let prefix = crate::session_service::workflow_artifacts::EVENT_ID_PREFIX;
    let filter = "substr(e.provider_event_id,1,length(?1))=?1
        AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)
        AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)";
    let total: usize = transaction.query_row(&format!("SELECT COUNT(*) FROM managed_session_events e JOIN managed_sessions s ON s.session_id=e.session_id WHERE {filter}"), [prefix], |row|row.get(0))?;
    let mut statement = transaction.prepare(&format!("SELECT e.session_id,e.sequence,e.provider_event_id,e.observed_at,e.payload_json,s.project_id,s.workspace_ref,s.runtime_provider,s.provider_session_id FROM managed_session_events e JOIN managed_sessions s ON s.session_id=e.session_id WHERE {filter} ORDER BY CAST(e.observed_at AS INTEGER) DESC,e.session_id,e.sequence DESC LIMIT ?2"))?;
    let rows = statement.query_map(params![prefix, limit], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?,
        ))
    })?;
    let mut items = Vec::new();
    let mut unknown = 0;
    for row in rows {
        let (
            session,
            sequence,
            event_id,
            observed,
            payload,
            project,
            workspace,
            provider,
            native_id,
        ) = row?;
        let parsed = serde_json::from_str::<Value>(&payload).ok();
        let link = parsed.as_ref().and_then(|event| {
            if event["event_type"] != crate::session_service::workflow_artifacts::EVENT_TYPE || event["runtime_provider"] != provider || event["provider_session_id"] != native_id || event["provider_event_id"] != event_id || sequence == 0 || sequence > 9_007_199_254_740_991 { return None; }
            let artifact=&event["payload"]["artifact"];
            let run=text(artifact,"run_id",512)?;let id=text(artifact,"artifact_id",512)?;let workflow=text(artifact,"workflow_id",512)?;
            let hash=text(artifact,"sha256",64)?;
            if hash.len()!=64 || !hash.bytes().all(|byte|byte.is_ascii_hexdigit()){return None;}
            let message=event["payload"]["message_sequence"].as_u64().filter(|value|*value>0 && *value<sequence && *value<=9_007_199_254_740_991)?;
            Some(json!({"session_id":session,"project_id":project,"workspace":workspace,"runtime_provider":provider,"sequence":sequence,"message_sequence":message,"event_id":event_id,
                "run_id":run,"artifact_id":id,"workflow_id":workflow,"sha256":hash,"name":text(artifact,"name",1000).unwrap_or(id),"updated_at":text(artifact,"updated_at",128).unwrap_or(&observed)}))
        });
        if let Some(link) = link {
            items.push(link);
        } else {
            unknown += 1;
        }
    }
    Ok(
        json!({"schema_version":"work.result-links.v1","items":items,"total":total,"complete":total<=limit&&unknown==0,"unknown_links":unknown,"observed_at":unix_now_string()}),
    )
}

impl LocalRunLedger {
    pub(crate) fn session_result_links_metadata(
        &self,
        limit: usize,
    ) -> Result<Value, Box<dyn Error>> {
        read(&mut self.connection()?, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE managed_sessions(session_id TEXT PRIMARY KEY,project_id TEXT,workspace_ref TEXT,runtime_provider TEXT,provider_session_id TEXT);CREATE TABLE managed_session_events(session_id TEXT,sequence INTEGER,provider_event_id TEXT,observed_at TEXT,payload_json TEXT);CREATE TABLE managed_session_deletions(session_id TEXT);CREATE TABLE managed_personal_chat_profiles(session_id TEXT);").unwrap();
        connection
    }
    fn add(
        connection: &Connection,
        session: &str,
        index: u64,
        private: bool,
        deleted: bool,
        bad: bool,
    ) {
        connection.execute("INSERT OR IGNORE INTO managed_sessions VALUES(?1,'project-a','C:/fixture','personal.codex',?1)",[session]).unwrap();
        if private {
            connection
                .execute(
                    "INSERT INTO managed_personal_chat_profiles VALUES(?1)",
                    [session],
                )
                .unwrap();
        }
        if deleted {
            connection
                .execute(
                    "INSERT INTO managed_session_deletions VALUES(?1)",
                    [session],
                )
                .unwrap();
        }
        let id = format!(
            "{}fixture-{index}",
            crate::session_service::workflow_artifacts::EVENT_ID_PREFIX
        );
        let payload = json!({"runtime_provider":if bad{"other-provider"}else{"personal.codex"},"provider_session_id":session,"provider_event_id":id,"event_type":crate::session_service::workflow_artifacts::EVENT_TYPE,"payload":{"content":"DO_NOT_EXPORT_BODY","questions":["PRIVATE_QUESTION"],"message_sequence":1,"artifact":{"run_id":"run-1","artifact_id":"artifact-1","workflow_id":"workflow-1","sha256":"a".repeat(64),"name":"报告.md","updated_at":"1"}}});
        connection
            .execute(
                "INSERT INTO managed_session_events VALUES(?1,?2,?3,'2',?4)",
                params![session, index + 2, id, payload.to_string()],
            )
            .unwrap();
    }
    #[test]
    fn public_metadata_excludes_private_deleted_bodies_and_mismatched_owners() {
        let mut connection = database();
        add(&connection, "public-a", 1, false, false, false);
        add(&connection, "public-b", 2, false, false, false);
        add(&connection, "private", 3, true, false, false);
        add(&connection, "deleted", 4, false, true, false);
        add(&connection, "wrong-owner", 5, false, false, true);
        let snapshot = read(&mut connection, 100).unwrap();
        assert_eq!(snapshot["items"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["total"], 3);
        assert_eq!(snapshot["unknown_links"], 1);
        assert_eq!(snapshot["complete"], false);
        let serialized = snapshot.to_string();
        for secret in [
            "DO_NOT_EXPORT_BODY",
            "PRIVATE_QUESTION",
            "\"private\"",
            "\"deleted\"",
            "wrong-owner",
        ] {
            assert!(!serialized.contains(secret), "{secret}");
        }
        assert_eq!(snapshot["items"][0]["run_id"], "run-1");
        assert_eq!(snapshot["items"][0]["message_sequence"], 1);
        assert!(snapshot["items"][0]["sequence"].as_u64().unwrap() > 1);
    }
    #[test]
    fn bounded_projection_preserves_coverage_and_rejects_invalid_limits() {
        let mut connection = database();
        for index in 0..3 {
            add(
                &connection,
                &format!("session-{index}"),
                index,
                false,
                false,
                false,
            );
        }
        let snapshot = read(&mut connection, 1).unwrap();
        assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["total"], 3);
        assert_eq!(snapshot["complete"], false);
        assert_eq!(snapshot["unknown_links"], 0);
        assert!(read(&mut connection, 0).is_err());
        assert!(read(&mut connection, 2001).is_err());
    }
    #[test]
    fn existing_ledger_schema_supports_an_empty_projection_without_new_business_tables() {
        let root = std::env::temp_dir().join(format!(
            "himind-result-index-{:032x}",
            rand::random::<u128>()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let snapshot = ledger.session_result_links_metadata(100).unwrap();
        assert_eq!(snapshot["items"], json!([]));
        assert_eq!(snapshot["complete"], true);
        std::fs::remove_dir_all(root).unwrap();
    }
}
