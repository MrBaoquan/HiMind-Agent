//! Freeze a qualified multi-file recipe under the existing one-use attempt.
//! A saved recipe makes recovery possible; it is not a file-write grant.
use super::*;

const CORRUPT: &str = "MISSION_SPARSE_RECEIPT_CORRUPT";

impl<'a> MissionProposalSentPermit<'a> {
    pub(crate) fn freeze_sparse(
        self,
        native_turn_id: &str,
        batch: &FrozenBatch,
    ) -> Result<MissionProposalObservation, Box<dyn Error>> {
        self.freeze_sparse_in_place(native_turn_id, batch)
    }

    /// Only the original live sender can receive a write-intent permit. A
    /// frozen recipe discovered by observation can never construct this value.
    pub(crate) fn freeze_sparse_for_application(
        self,
        native_turn_id: &str,
        batch: &FrozenBatch,
        pinned_scope_sha256: &str,
    ) -> Result<FrozenSparseApplyPermit<'a>, Box<dyn Error>> {
        self.0.binding.require_implementation()?;
        if self.0.binding.pinned_scope_sha256.as_deref() != Some(pinned_scope_sha256) {
            return Err("MISSION_SPARSE_PHYSICAL_SCOPE_MISMATCH".into());
        }
        let observation = self.freeze_sparse_in_place(native_turn_id, batch)?;
        Ok(FrozenSparseApplyPermit::from_live(self, observation))
    }

    fn freeze_sparse_in_place(
        &self,
        native_turn_id: &str,
        batch: &FrozenBatch,
    ) -> Result<MissionProposalObservation, Box<dyn Error>> {
        let Self(permit) = self;
        let binding = &permit.binding;
        binding.require_implementation()?;
        if binding.scope_sha256.as_deref() != Some(batch.scope_sha256())
            || !bounded_text(native_turn_id, MAX_ID)
        {
            return Err("MISSION_SPARSE_SCOPE_OR_TURN_MISMATCH".into());
        }
        let body = batch
            .encode_receipt()
            .ok_or("MISSION_SPARSE_INVALID_RECIPE")?;
        let body_hash = sha256(body.as_bytes());
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = permit.ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_active_attempt(&tx, binding, &permit.owner)?;
        let observation = observe_in(&tx, binding, &encoded, &fingerprint)?
            .ok_or("MISSION_SPARSE_RESERVATION_REQUIRED")?;
        if observation.terminal_sha256.is_some()
            || observation.accepted_turn_id.as_deref() != Some(native_turn_id)
            || !sealed_for(&tx, binding, native_turn_id, batch.answer_sha256())?
        {
            return Err("MISSION_SPARSE_NATIVE_TERMINAL_REQUIRED".into());
        }
        let frozen_at = unix_now_i64();
        // Keep a commitment on the original attempt as well as the recipe.
        // Recreating a lost recipe table must not turn a frozen attempt back
        // into an ordinary acknowledged attempt. A scoped binding has no
        // single-file replacement; x'' satisfies the legacy row shape.
        let changed = tx.execute(
            "UPDATE private_mission_proposals_v1 SET
                terminal_sha256=?5,target_sha256=?6,replacement=x'',frozen_at=?7
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND owner=?4
                AND accepted_turn_id=?8 AND binding_sha256=?9 AND frozen_at IS NULL",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                permit.owner,
                batch.answer_sha256(),
                body_hash,
                frozen_at,
                native_turn_id,
                fingerprint,
            ],
        )?;
        if changed != 1 {
            return Err("MISSION_PROPOSAL_FROZEN_OR_OWNERSHIP_CHANGED".into());
        }
        tx.execute(
            "INSERT INTO private_mission_sparse_batches_v1(
                run_id,step_id,attempt,native_turn_id,body_json,body_sha256,frozen_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                native_turn_id,
                body,
                body_hash,
                frozen_at,
            ],
        )?;
        tx.commit()?;
        Ok(MissionProposalObservation {
            terminal_sha256: Some(batch.answer_sha256().into()),
            target_sha256: Some(body_hash),
            ..observation
        })
    }
}

pub(super) fn read_frozen(
    db: &Connection,
    binding: &MissionProposalBinding,
    observation: &MissionProposalObservation,
) -> Result<Option<FrozenBatch>, Box<dyn Error>> {
    if binding.is_readonly_review() {
        binding.require_readonly_review()?;
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM private_mission_sparse_batches_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3)",
            params![binding.run_id, binding.step_id, binding.attempt], |row| row.get(0),
        )?;
        if exists || observation.terminal_sha256.is_some() || observation.target_sha256.is_some() {
            return Err(CORRUPT.into());
        }
        return Ok(None);
    }
    let row: Option<(String, String, String, i64)> = db
        .query_row(
            "SELECT native_turn_id,body_json,body_sha256,frozen_at
             FROM private_mission_sparse_batches_v1
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
            params![binding.run_id, binding.step_id, binding.attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((turn, body, body_hash, frozen_at)) = row else {
        if binding.scope_sha256.is_some() && observation.terminal_sha256.is_some() {
            return Err(CORRUPT.into());
        }
        return Ok(None);
    };
    if observation.target_sha256.as_deref() != Some(body_hash.as_str())
        || sha256(body.as_bytes()) != body_hash
        || frozen_at <= 0
        || observation.accepted_turn_id.as_deref() != Some(turn.as_str())
    {
        return Err(CORRUPT.into());
    }
    let batch = FrozenBatch::decode_receipt(&body).ok_or(CORRUPT)?;
    if binding.scope_sha256.as_deref() != Some(batch.scope_sha256())
        || observation.terminal_sha256.as_deref() != Some(batch.answer_sha256())
        || !sealed_for(db, binding, &turn, batch.answer_sha256())?
    {
        return Err(CORRUPT.into());
    }
    Ok(Some(batch))
}

fn sealed_for(
    db: &Connection,
    binding: &MissionProposalBinding,
    turn: &str,
    answer_sha256: &str,
) -> Result<bool, Box<dyn Error>> {
    Ok(read_usage(db, binding)?.is_some_and(|usage| {
        usage.native_turn_id == turn && usage.proposal_sha256.as_deref() == Some(answer_sha256)
    }))
}

/// Called only after the independent recovery authority validates the fresh
/// observer, lease, original start and current Mission/workspace claim in tx.
pub(super) fn freeze_recovered_in(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    expected: &MissionProposalObservation,
    native_turn_id: &str,
    batch: &FrozenBatch,
) -> Result<MissionProposalObservation, Box<dyn Error>> {
    binding.require_implementation()?;
    if binding.scope_sha256.as_deref() != Some(batch.scope_sha256())
        || expected.accepted_turn_id.as_deref() != Some(native_turn_id)
        || !bounded_text(native_turn_id, MAX_ID)
        || !sealed_for(tx, binding, native_turn_id, batch.answer_sha256())?
    {
        return Err("MISSION_SPARSE_NATIVE_TERMINAL_REQUIRED".into());
    }
    let body = batch.encode_receipt().ok_or(CORRUPT)?;
    let body_hash = sha256(body.as_bytes());
    if let Some(saved) = read_frozen(tx, binding, expected)? {
        if saved.encode_receipt().as_deref() != Some(body.as_str())
            || expected.terminal_sha256.as_deref() != Some(batch.answer_sha256())
            || expected.target_sha256.as_deref() != Some(body_hash.as_str())
        {
            return Err(CORRUPT.into());
        }
        return Ok(expected.clone());
    }
    if expected.terminal_sha256.is_some() || expected.target_sha256.is_some() {
        return Err(CORRUPT.into());
    }
    let frozen_at = unix_now_i64();
    if tx.execute(
        "UPDATE private_mission_proposals_v1 SET terminal_sha256=?5,target_sha256=?6,
             replacement=x'',frozen_at=?7
         WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND binding_sha256=?4
             AND accepted_turn_id=?8 AND frozen_at IS NULL",
        params![
            binding.run_id,
            binding.step_id,
            binding.attempt,
            expected.binding_sha256,
            batch.answer_sha256(),
            body_hash,
            frozen_at,
            native_turn_id
        ],
    )? != 1
    {
        return Err(CORRUPT.into());
    }
    tx.execute(
        "INSERT INTO private_mission_sparse_batches_v1
         (run_id,step_id,attempt,native_turn_id,body_json,body_sha256,frozen_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            binding.run_id,
            binding.step_id,
            binding.attempt,
            native_turn_id,
            body,
            body_hash,
            frozen_at
        ],
    )?;
    Ok(MissionProposalObservation {
        terminal_sha256: Some(batch.answer_sha256().into()),
        target_sha256: Some(body_hash),
        ..expected.clone()
    })
}
