//! Durable read-only review facts on the original private reservation.
//! Native typed reports are the only production write input. The Progress
//! record is evidence, not send/apply/finalize authority or a second engine.
use super::*;
use crate::runtime::codex_candidate::ReadonlyReviewReport;

const MODE: &str = "mission_readonly_review_v1";
const CORRUPT: &str = "MISSION_READONLY_REVIEW_EVIDENCE_CONFLICT";
const MAX_REPORT_BYTES: usize = 64 * 1024;

/// Read-only projection. This type cannot authorize completion by itself;
/// finalization also requires the native typed report, pinned target and a
/// fresh Runner/Mission claim checked in the same LocalRun transaction.
pub(crate) struct ReadonlyReviewReadback {
    binding: MissionProposalBinding,
    observation: MissionProposalObservation,
    native_turn_id: String,
    packet_sha256: String,
    report_sha256: String,
    raw_answer: String,
    report: serde_json::Value,
    totals: MissionProposalTokenTotals,
}

impl ReadonlyReviewReadback {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }
    pub(crate) fn observation(&self) -> &MissionProposalObservation {
        &self.observation
    }
    pub(crate) fn native_turn_id(&self) -> &str {
        &self.native_turn_id
    }
    pub(crate) fn packet_sha256(&self) -> &str {
        &self.packet_sha256
    }
    pub(crate) fn report_sha256(&self) -> &str {
        &self.report_sha256
    }
    pub(crate) fn raw_answer(&self) -> &str {
        &self.raw_answer
    }
    pub(crate) fn report(&self) -> &serde_json::Value {
        &self.report
    }
    pub(crate) fn totals(&self) -> MissionProposalTokenTotals {
        self.totals
    }
}

impl LocalRunLedger {
    /// Query only. A saved report never recreates a native sender or bypasses
    /// fresh native readback and target verification required by finalization.
    pub(crate) fn readonly_review_readback(
        &self,
        binding: &MissionProposalBinding,
    ) -> Result<Option<ReadonlyReviewReadback>, Box<dyn Error>> {
        binding.require_readonly_review()?;
        let encoded = binding.encoded()?;
        let mut db = self.mission_proposal_read_connection()?;
        let tx = db.transaction()?;
        let receipt =
            observe_in(&tx, binding, &encoded, &sha256(encoded.as_bytes()))?.ok_or(CORRUPT)?;
        let result = read_in(&tx, binding, &receipt)?;
        tx.commit()?;
        Ok(result)
    }
}

impl MissionProposalSentPermit<'_> {
    /// Consume the original one-use sent permit. A completion report cannot
    /// call this through a generic JSON or a deserialized event.
    pub(crate) fn persist_readonly_review(
        self,
        report: &ReadonlyReviewReport,
    ) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
        let permit = self.0;
        permit.binding.require_readonly_review()?;
        let mut db = permit.ledger.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_active_attempt(&tx, &permit.binding, &permit.owner)?;
        let capability = active_attempt_capability(&tx, &permit.binding, &permit.owner)?;
        let encoded = permit.binding.encoded()?;
        let receipt = observe_in(&tx, &permit.binding, &encoded, &sha256(encoded.as_bytes()))?
            .ok_or(CORRUPT)?;
        let saved = persist_in(&tx, &permit.binding, &receipt, &capability, report)?;
        require_active_attempt(&tx, &permit.binding, &permit.owner)?;
        tx.commit()?;
        Ok(saved)
    }
}

/// Exact evidence check for the root-owned finalizer. The finalizer must also
/// check fresh run owner/plan/stop, original start boundary, current Mission and
/// workspace claim, and report.verify_pinned_target() before committing.
/// Passing a ReadonlyReviewReadback or naked JSON is deliberately impossible.
pub(super) fn require_completion_in(
    db: &Connection,
    report: &ReadonlyReviewReport,
) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
    let parts = ReportParts::from_native(report)?;
    require_parts_completion_in(db, &parts)
}

pub(super) fn persist_in(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
    capability: &str,
    report: &ReadonlyReviewReport,
) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
    let parts = ReportParts::from_native(report)?;
    if parts.binding != binding {
        return Err(CORRUPT.into());
    }
    persist_parts_in(tx, binding, receipt, capability, &parts)
}

struct ReportParts<'a> {
    binding: &'a MissionProposalBinding,
    packet: &'a str,
    raw: &'a str,
}

impl<'a> ReportParts<'a> {
    fn from_native(report: &'a ReadonlyReviewReport) -> Result<Self, Box<dyn Error>> {
        let parts = Self {
            binding: report.binding(),
            packet: report.packet_sha256(),
            raw: report.raw_answer(),
        };
        let parsed = parts.validate()?;
        if &parsed != report.report() {
            return Err(CORRUPT.into());
        }
        Ok(parts)
    }

    fn validate(&self) -> Result<serde_json::Value, Box<dyn Error>> {
        let packet = self.binding.require_readonly_review()?;
        if packet != self.packet || self.raw.is_empty() || self.raw.len() > MAX_REPORT_BYTES {
            return Err(CORRUPT.into());
        }
        let parsed: serde_json::Value = serde_json::from_str(self.raw)?;
        if !parsed.is_object() {
            return Err(CORRUPT.into());
        }
        Ok(parsed)
    }
}

fn require_parts_completion_in(
    db: &Connection,
    parts: &ReportParts<'_>,
) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
    parts.validate()?;
    let binding = parts.binding;
    let encoded = binding.encoded()?;
    let receipt = observe_in(db, binding, &encoded, &sha256(encoded.as_bytes()))?.ok_or(CORRUPT)?;
    let saved = read_in(db, binding, &receipt)?.ok_or(CORRUPT)?;
    if saved.raw_answer != parts.raw || saved.packet_sha256 != parts.packet {
        return Err(CORRUPT.into());
    }
    Ok(saved)
}

fn persist_parts_in(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
    capability: &str,
    parts: &ReportParts<'_>,
) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
    parts.validate()?;
    if parts.binding != binding || !bounded_text(capability, MAX_ID) {
        return Err(CORRUPT.into());
    }
    let usage = require_sealed_in(tx, binding, receipt)?;
    if usage.proposal_sha256.as_deref() != Some(sha256(parts.raw.as_bytes()).as_str()) {
        return Err(CORRUPT.into());
    }
    if let Some(saved) = read_in(tx, binding, receipt)? {
        if saved.raw_answer != parts.raw || saved.packet_sha256 != parts.packet {
            return Err(CORRUPT.into());
        }
        return Ok(saved);
    }
    let sequence = LocalRunLedger::next_runtime_sequence_in(tx, &binding.run_id)?;
    let event = RuntimeEvent {
        schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
        event_id: format!("{}:{}:{sequence}", binding.run_id, binding.step_id),
        run_id: binding.run_id.clone(),
        step_id: binding.step_id.clone(),
        capability_id: capability.into(),
        sequence,
        occurred_at: unix_now_string(),
        provider: binding.provider.clone(),
        event_type: RuntimeEventType::Progress,
        payload: payload(
            binding,
            receipt,
            &usage.native_turn_id,
            parts.packet,
            parts.raw,
        ),
    };
    if !LocalRunLedger::append_event_in(tx, &event)? {
        return Err(CORRUPT.into());
    }
    read_in(tx, binding, receipt)?.ok_or_else(|| CORRUPT.into())
}

fn payload(
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
    turn: &str,
    packet: &str,
    raw: &str,
) -> serde_json::Value {
    serde_json::json!({
        "runtime_attempt":binding.attempt,
        "delivery_mode":MODE,
        "binding_sha256":receipt.binding_sha256,
        "native_turn_id":turn,
        "readonly_review_packet_sha256":packet,
        "report_sha256":sha256(raw.as_bytes()),
        "raw_report":raw,
    })
}

fn require_sealed_in(
    db: &Connection,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
) -> Result<StoredUsage, Box<dyn Error>> {
    binding.require_readonly_review()?;
    let encoded = binding.encoded()?;
    if observe_in(db, binding, &encoded, &sha256(encoded.as_bytes()))?.as_ref() != Some(receipt)
        || receipt.terminal_sha256.is_some()
        || receipt.target_sha256.is_some()
        || sparse::read_frozen(db, binding, receipt)?.is_some()
    {
        return Err(CORRUPT.into());
    }
    let usage = read_usage(db, binding)?.ok_or(CORRUPT)?;
    if receipt.accepted_turn_id.as_deref() != Some(usage.native_turn_id.as_str())
        || usage
            .proposal_sha256
            .as_deref()
            .is_none_or(|hash| !is_hash(hash))
        || !usage.totals.is_valid()
    {
        return Err(CORRUPT.into());
    }
    Ok(usage)
}

fn read_in(
    db: &Connection,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
) -> Result<Option<ReadonlyReviewReadback>, Box<dyn Error>> {
    binding.require_readonly_review()?;
    let mut statement = db.prepare(
        "SELECT sequence,provider,event_type,payload_json FROM runtime_events
         WHERE run_id=?1 AND step_id=?2
           AND json_extract(payload_json,'$.payload.delivery_mode')=?4
           AND (event_type='progress' OR json_type(payload_json,'$.payload.raw_report') IS NOT NULL)
           AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
         ORDER BY sequence LIMIT 2",
    )?;
    let mut rows = statement.query(params![
        binding.run_id,
        binding.step_id,
        binding.attempt,
        MODE
    ])?;
    let mut saved = None;
    while let Some(row) = rows.next()? {
        if saved.is_some() {
            return Err(CORRUPT.into());
        }
        let sequence: u64 = row.get(0)?;
        let provider: String = row.get(1)?;
        let kind: String = row.get(2)?;
        let encoded: String = row.get(3)?;
        if encoded.len() > MAX_REPORT_BYTES * 8 {
            return Err(CORRUPT.into());
        }
        let event: RuntimeEvent = serde_json::from_str(&encoded)?;
        let raw = event
            .payload
            .get("raw_report")
            .and_then(serde_json::Value::as_str)
            .ok_or(CORRUPT)?;
        let packet = binding.require_readonly_review()?;
        let parts = ReportParts {
            binding,
            packet,
            raw,
        };
        let report = parts.validate()?;
        let usage = require_sealed_in(db, binding, receipt)?;
        let answer_hash = sha256(raw.as_bytes());
        if usage.proposal_sha256.as_deref() != Some(answer_hash.as_str())
            || sequence == 0
            || provider != binding.provider
            || kind != "progress"
            || event.validate().is_err()
            || event.sequence != sequence
            || event.event_id != format!("{}:{}:{sequence}", binding.run_id, binding.step_id)
            || event.run_id != binding.run_id
            || event.step_id != binding.step_id
            || event.provider != binding.provider
            || event.event_type != RuntimeEventType::Progress
            || event.payload != payload(binding, receipt, &usage.native_turn_id, packet, raw)
        {
            return Err(CORRUPT.into());
        }
        saved = Some(ReadonlyReviewReadback {
            binding: binding.clone(),
            observation: receipt.clone(),
            native_turn_id: usage.native_turn_id,
            packet_sha256: packet.into(),
            report_sha256: answer_hash,
            raw_answer: raw.into(),
            report,
            totals: usage.totals,
        });
    }
    Ok(saved)
}

#[cfg(test)]
pub(super) mod tests;
