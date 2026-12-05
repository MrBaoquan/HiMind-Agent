use super::LocalRunLedger;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::error::Error;

type StoreResult<T> = Result<T, Box<dyn Error>>;

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS managed_session_image_drafts (
            position INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            grant_id TEXT NOT NULL UNIQUE,
            encrypted_image TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_managed_session_image_drafts_owner
            ON managed_session_image_drafts(session_id, position);",
    )?;
    Ok(())
}

impl LocalRunLedger {
    pub(crate) fn save_session_image_drafts(
        &self,
        session: &str,
        drafts: &[(&str, String)],
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let eligible: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions s WHERE s.session_id=?1
                AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)
                AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
                AND NOT EXISTS(SELECT 1 FROM managed_session_segments s2 WHERE s2.internal_id=s.session_id)
                AND NOT EXISTS(SELECT 1 FROM managed_session_organization o WHERE o.session_id=s.session_id AND o.archived=1))",
            [session],
            |row| row.get(0),
        )?;
        if !eligible {
            return Err("SESSION_NOT_FOUND".into());
        }
        let (total, in_session): (usize, usize) = transaction.query_row(
            "SELECT count(*), count(CASE WHEN session_id=?1 THEN 1 END) FROM managed_session_image_drafts",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if in_session + drafts.len() > 4 || total + drafts.len() > 32 {
            return Err("CODEX_IMAGE_SELECTION_LIMIT".into());
        }
        for (id, encrypted) in drafts {
            transaction.execute(
                "INSERT INTO managed_session_image_drafts(session_id,grant_id,encrypted_image) VALUES(?1,?2,?3)",
                params![session, id, encrypted],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn session_image_drafts(&self, session: &str) -> StoreResult<Vec<(String, String)>> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT grant_id,encrypted_image FROM managed_session_image_drafts WHERE session_id=?1 ORDER BY position",
        )?;
        let rows = query.query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn remove_session_image_draft(&self, session: &str, grant: &str) -> StoreResult<()> {
        remove(&self.connection()?, session, grant)?;
        Ok(())
    }
}

pub(crate) fn lookup(
    connection: &Connection,
    session: &str,
    grant: &str,
) -> StoreResult<Option<String>> {
    Ok(connection.query_row(
        "SELECT encrypted_image FROM managed_session_image_drafts WHERE session_id=?1 AND grant_id=?2",
        params![session, grant],
        |row| row.get(0),
    ).optional()?)
}

pub(super) fn remove(connection: &Connection, session: &str, grant: &str) -> StoreResult<()> {
    connection.execute(
        "DELETE FROM managed_session_image_drafts WHERE session_id=?1 AND grant_id=?2",
        params![session, grant],
    )?;
    Ok(())
}

pub(super) fn exists(connection: &Connection, session: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_session_image_drafts WHERE session_id=?1)",
        [session],
        |row| row.get(0),
    )
}
