use super::LocalRunLedger;
use crate::channels::workflow_trigger::{Delivery, DeliveryStatus, Rule};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

impl LocalRunLedger {
    pub(crate) fn reserve_channel_workflow(
        &self,
        rule: &Rule,
        request_id: &str,
    ) -> Result<Delivery> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = i64::try_from(rule.revision)?;
        let id = rule.contract.target.delivery_id()?;
        let prior = tx.query_row(
            "SELECT delivery_id FROM channel_workflow_events WHERE request_id=?1 AND rule_id=?2",
            params![request_id, rule.id],
            |row| row.get::<_, String>(0),
        ).optional()?;
        if let Some(prior) = prior {
            // A redelivery after editing the rule stays with the original action.
            return load(&tx, &prior)?.ok_or_else(|| "CHANNEL_WORKFLOW_RECEIPT_MISSING".into());
        }
        tx.execute(
            "INSERT INTO channel_workflow_deliveries(id,rule_id,rule_revision,status,target_json)
             VALUES(?1,?2,?3,'queued',?4) ON CONFLICT(id) DO NOTHING",
            params![
                id,
                rule.id,
                revision,
                serde_json::to_string(&rule.contract.target)?
            ],
        )?;
        tx.execute(
            "INSERT INTO channel_workflow_events(request_id,rule_id,delivery_id) VALUES(?1,?2,?3)",
            params![request_id, rule.id, id],
        )?;
        let delivery = load(&tx, &id)?.ok_or("CHANNEL_WORKFLOW_RECEIPT_MISSING")?;
        tx.commit()?;
        Ok(delivery)
    }

    pub(crate) fn channel_workflow_delivery(&self, id: &str) -> Result<Option<Delivery>> {
        load(&self.connection()?, id)
    }

    pub(crate) fn channel_workflow_event(
        &self,
        request_id: &str,
        rule_id: &str,
    ) -> Result<Option<Delivery>> {
        let connection = self.connection()?;
        let delivery = connection.query_row(
            "SELECT delivery_id FROM channel_workflow_events WHERE request_id=?1 AND rule_id=?2",
            params![request_id, rule_id],
            |row| row.get::<_, String>(0),
        ).optional()?;
        match delivery {
            Some(id) => load(&connection, &id),
            None => Ok(None),
        }
    }

    /// A crash after this compare-and-set leaves an unknown platform outcome.
    /// Neither a Workflow retry nor another event can acquire the write again.
    pub(crate) fn begin_channel_workflow_write(&self, rule: &Rule, id: &str) -> Result<bool> {
        if rule.contract.target.delivery_id()? != id {
            return Ok(false);
        }
        let changed = self.connection()?.execute(
            "UPDATE channel_workflow_deliveries SET status='upload_unknown'
             WHERE id=?1 AND rule_id=?2 AND rule_revision=?3 AND status='queued'",
            params![id, rule.id, i64::try_from(rule.revision)?],
        )?;
        Ok(changed == 1)
    }

    pub(crate) fn record_channel_workflow_acceptance(
        &self,
        id: &str,
        receipt: &Value,
    ) -> Result<bool> {
        let changed = self.connection()?.execute(
            "UPDATE channel_workflow_deliveries SET status='accepted',receipt_json=?2
             WHERE id=?1 AND status='upload_unknown'",
            params![id, serde_json::to_string(receipt)?],
        )?;
        Ok(changed == 1)
    }
}

fn load(connection: &rusqlite::Connection, id: &str) -> Result<Option<Delivery>> {
    let row = connection.query_row(
        "SELECT rule_id,rule_revision,status,receipt_json,target_json FROM channel_workflow_deliveries WHERE id=?1",
        params![id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?, row.get::<_, String>(4)?)),
    ).optional()?;
    let Some((rule_id, revision, status, receipt, target)) = row else {
        return Ok(None);
    };
    let status = match status.as_str() {
        "queued" => DeliveryStatus::Queued,
        "upload_unknown" => DeliveryStatus::UploadUnknown,
        "accepted" => DeliveryStatus::Accepted,
        _ => return Err("CHANNEL_WORKFLOW_RECEIPT_INVALID".into()),
    };
    Ok(Some(Delivery {
        id: id.into(),
        rule_id,
        rule_revision: u64::try_from(revision)?,
        status,
        receipt: receipt.map(|raw| serde_json::from_str(&raw)).transpose()?,
        target: serde_json::from_str(&target)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::workflow_trigger::tests::fixture_rule;
    use serde_json::json;

    #[test]
    fn channel_workflow_write_is_fenced_across_restarts_revotes_and_revisions() {
        let root = std::env::temp_dir().join(format!(
            "channel-workflow-test-{:032x}",
            rand::random::<u128>()
        ));
        let path = root.join("replay.sqlite3");
        let ledger = LocalRunLedger::new(path.clone());
        let mut rule = fixture_rule();
        let queued = ledger
            .reserve_channel_workflow(&rule, "first-event")
            .unwrap();
        assert_eq!(
            ledger
                .reserve_channel_workflow(&rule, "first-event")
                .unwrap(),
            queued
        );
        let id = &queued.id;
        assert!(ledger.begin_channel_workflow_write(&rule, id).unwrap());
        drop(ledger);
        let restarted = LocalRunLedger::new(path);
        assert_eq!(
            restarted
                .channel_workflow_delivery(id)
                .unwrap()
                .unwrap()
                .status,
            DeliveryStatus::UploadUnknown
        );
        assert!(!restarted.begin_channel_workflow_write(&rule, id).unwrap());
        rule.revision += 1;
        assert_eq!(
            restarted
                .reserve_channel_workflow(&rule, "different-event")
                .unwrap()
                .id,
            *id
        );
        assert!(!restarted.begin_channel_workflow_write(&rule, id).unwrap());
        let receipt = json!({"platform_status":"accepted","experience_access": "unverified"});
        assert!(restarted
            .record_channel_workflow_acceptance(id, &receipt)
            .unwrap());
        assert!(!restarted
            .record_channel_workflow_acceptance(id, &json!({"later":true}))
            .unwrap());
        assert_eq!(
            restarted
                .channel_workflow_delivery(id)
                .unwrap()
                .unwrap()
                .receipt,
            Some(receipt)
        );
        rule.contract
            .target
            .input
            .insert("environment".into(), json!("other-test"));
        assert_eq!(
            restarted
                .reserve_channel_workflow(&rule, "first-event")
                .unwrap()
                .id,
            *id
        );
        drop(restarted);
        std::fs::remove_dir_all(root).unwrap();
    }
}
