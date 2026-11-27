use super::*;
use serde_json::json;
use std::path::PathBuf;

pub(in crate::store::local_runs::mission_proposals) const INPUT: &[u8] = b"readonly review input";
pub(in crate::store::local_runs::mission_proposals) const RAW: &str =
    r#"{ "passed": false, "summary": "needs repair" }"#;

pub(in crate::store::local_runs::mission_proposals) struct Fixture {
    directory: PathBuf,
    pub(in crate::store::local_runs::mission_proposals) ledger: LocalRunLedger,
    pub(in crate::store::local_runs::mission_proposals) binding: MissionProposalBinding,
    pub(in crate::store::local_runs::mission_proposals) owner: String,
}

impl Fixture {
    pub(in crate::store::local_runs::mission_proposals) fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "mission-readonly-review-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>()
        ));
        std::fs::create_dir(&directory).unwrap();
        let ledger = LocalRunLedger::new(directory.join("runs.sqlite3"));
        let mut binding = super::super::tests::binding();
        binding.provider = "personal.codex".into();
        binding.native_provider_id = "codex".into();
        binding.step_id = "VERIFY".into();
        binding.input_sha256 = sha256(INPUT);
        binding.relative_file.clear();
        binding.base_sha256.clear();
        binding.scope_sha256 = None;
        binding.pinned_scope_sha256 = None;
        binding.host_descriptor_sha256 = Some(sha256(b"original host descriptor"));
        binding.purpose = Some(MissionProposalPurpose::ReadonlyVerifyV1);
        binding.readonly_review_packet_sha256 =
            Some(sha256(b"immutable target and host checks packet"));
        let mut run = super::super::tests::run(&binding);
        run.execution_plan.as_mut().unwrap().workflow_id = binding.expected_workflow_id();
        run.steps[0].role_id = "verifier".into();
        ledger.save_run(&run).unwrap();
        let owner = crate::store::local_runs::new_run_lease_owner();
        assert!(ledger
            .acquire_run_lease(&binding.run_id, &owner, 300)
            .unwrap());
        Self {
            directory,
            ledger,
            binding,
            owner,
        }
    }

    pub(in crate::store::local_runs::mission_proposals) fn send(
        &self,
        seal: bool,
    ) -> MissionProposalSentPermit<'_> {
        let MissionProposalAdmission::First(sender) = self
            .ledger
            .reserve_mission_proposal(&self.binding, &self.owner)
            .unwrap()
        else {
            panic!("unique first reservation required");
        };
        let sent = sender.send_once(INPUT, |_| Ok(())).unwrap().0;
        sent.record_accepted_turn("turn-1").unwrap();
        sent.record_live_usage(&self.binding.native_session_id, "turn-1", totals())
            .unwrap();
        if seal {
            sent.seal_live_usage(
                &self.binding.native_session_id,
                "turn-1",
                &sha256(RAW.as_bytes()),
            )
            .unwrap();
        }
        sent
    }

    fn parts<'a>(&'a self, raw: &'a str) -> ReportParts<'a> {
        ReportParts {
            binding: &self.binding,
            packet: self.binding.require_readonly_review().unwrap(),
            raw,
        }
    }

    fn persist(&self, raw: &str) -> Result<ReadonlyReviewReadback, Box<dyn Error>> {
        let mut db = self.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_active_attempt(&tx, &self.binding, &self.owner)?;
        let capability = active_attempt_capability(&tx, &self.binding, &self.owner)?;
        let encoded = self.binding.encoded()?;
        let receipt =
            observe_in(&tx, &self.binding, &encoded, &sha256(encoded.as_bytes()))?.unwrap();
        let result = persist_parts_in(&tx, &self.binding, &receipt, &capability, &self.parts(raw))?;
        tx.commit()?;
        Ok(result)
    }

    fn count_reports(&self) -> i64 {
        self.ledger.connection().unwrap().query_row(
            "SELECT COUNT(*) FROM runtime_events WHERE json_extract(payload_json,'$.payload.delivery_mode')=?1", [MODE], |row| row.get(0),
        ).unwrap()
    }

    fn saved_event(&self) -> RuntimeEvent {
        let raw: String = self.ledger.connection().unwrap().query_row(
            "SELECT payload_json FROM runtime_events WHERE json_extract(payload_json,'$.payload.delivery_mode')=?1", [MODE], |row| row.get(0),
        ).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn overwrite_event(&self, event: &RuntimeEvent) {
        self.ledger.connection().unwrap().execute(
            "UPDATE runtime_events SET payload_json=?2 WHERE json_extract(payload_json,'$.payload.delivery_mode')=?1", params![MODE, serde_json::to_string(event).unwrap()],
        ).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // This directory contains only this fixture's own SQLite files.
        for entry in std::fs::read_dir(&self.directory).unwrap().flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
        let _ = std::fs::remove_dir(&self.directory);
    }
}

pub(in crate::store::local_runs::mission_proposals) fn totals() -> MissionProposalTokenTotals {
    MissionProposalTokenTotals {
        input_tokens: 9,
        output_tokens: 4,
        cached_input_tokens: 0,
        reasoning_output_tokens: 0,
        total_tokens: 13,
    }
}

fn batch() -> FrozenBatch {
    serde_json::from_value(json!({
        "schema":"himind.mission.sparse_edits.v1", "scope_sha256":sha256(b"scope"), "answer_sha256":sha256(RAW.as_bytes()),
        "files":[{"path":"a.rs","base_bytes":4,"base_sha256":sha256(b"old\n"),"target_bytes":4,"target_sha256":sha256(b"new\n"),"edits":[{"start_byte":0,"end_byte":3,"replacement":"new"}]}]
    })).unwrap()
}

#[test]
fn omitted_review_fields_preserve_legacy_binding_bytes_and_hash() {
    let binding = super::super::tests::binding();
    let encoded = binding.encoded().unwrap();
    assert!(!encoded.contains("purpose"));
    assert!(!encoded.contains("readonly_review_packet_sha256"));
    let mut legacy: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    legacy.as_object_mut().unwrap().remove("purpose");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("readonly_review_packet_sha256");
    let decoded: MissionProposalBinding = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.encoded().unwrap(), encoded);
    assert_eq!(
        sha256(decoded.encoded().unwrap().as_bytes()),
        sha256(encoded.as_bytes())
    );
}

#[test]
fn readonly_binding_rejects_every_implementation_or_ambiguous_shape() {
    let fixture = Fixture::new();
    assert!(fixture.binding.encoded().is_ok());
    let mut variants = vec![];
    let mut b = fixture.binding.clone();
    b.purpose = None;
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.readonly_review_packet_sha256 = None;
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.readonly_review_packet_sha256 = Some("bad".into());
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.relative_file = "a.rs".into();
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.base_sha256 = sha256(b"base");
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.scope_sha256 = Some(sha256(b"scope"));
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.pinned_scope_sha256 = Some(sha256(b"pins"));
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.host_descriptor_sha256 = None;
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.step_id = "implement".into();
    variants.push(b);
    let mut b = fixture.binding.clone();
    b.provider = "fixture.native".into();
    variants.push(b);
    for b in variants {
        assert!(b.encoded().is_err());
    }
    let mut value = serde_json::to_value(&fixture.binding).unwrap();
    value["purpose"] = "future_write_mode".into();
    assert!(serde_json::from_value::<MissionProposalBinding>(value).is_err());
}

#[test]
fn readonly_reservation_requires_precise_workflow_and_verifier_role() {
    for wrong in ["workflow", "role", "extra_step", "attempt"] {
        let fixture = Fixture::new();
        let mut run = fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap();
        match wrong {
            "workflow" => {
                run.execution_plan.as_mut().unwrap().workflow_id =
                    format!("com.himind.mission.{}", fixture.binding.mission_id)
            }
            "role" => run.steps[0].role_id = "implementer".into(),
            "extra_step" => run.steps.push(run.steps[0].clone()),
            _ => run.steps[0].attempt += 1,
        }
        // Direct fixture corruption avoids save_run normalizing an invalid shape.
        fixture
            .ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                params![run.run_id, serde_json::to_string(&run).unwrap()],
            )
            .unwrap();
        assert!(
            fixture
                .ledger
                .reserve_mission_proposal(&fixture.binding, &fixture.owner)
                .is_err(),
            "{wrong}"
        );
    }
}

#[test]
fn readonly_sent_permits_cannot_freeze_single_file_or_sparse_recipes() {
    for operation in 0..3 {
        let fixture = Fixture::new();
        let sent = fixture.send(true);
        let recipe = batch();
        let error = match operation {
            0 => sent
                .freeze(&MissionProposalNativeTerminal {
                    instance_id: &fixture.binding.instance_id,
                    native_session_id: &fixture.binding.native_session_id,
                    native_input_id: &fixture.binding.native_input_id,
                    native_turn_id: "turn-1",
                    model: &fixture.binding.model,
                    relative_file: "",
                    base_sha256: "",
                    terminal_sha256: &sha256(RAW.as_bytes()),
                    replacement: "unauthorized",
                })
                .err()
                .unwrap(),
            1 => sent.freeze_sparse("turn-1", &recipe).err().unwrap(),
            _ => sent
                .freeze_sparse_for_application("turn-1", &recipe, &sha256(b"physical"))
                .err()
                .unwrap(),
        };
        assert_eq!(
            error.to_string(),
            "MISSION_PROPOSAL_READONLY_WRITE_FORBIDDEN"
        );
        assert_eq!(fixture.count_reports(), 0);
        assert!(fixture
            .ledger
            .mission_proposal_readback(
                &fixture.binding.run_id,
                &fixture.binding.step_id,
                fixture.binding.attempt
            )
            .unwrap()
            .unwrap()
            .frozen_sparse
            .is_none());
    }
}

#[test]
fn readonly_report_requires_sealed_usage_and_exact_native_raw_bytes() {
    let fixture = Fixture::new();
    drop(fixture.send(false));
    assert!(fixture.persist(RAW).is_err());
    assert_eq!(fixture.count_reports(), 0);
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute(
            "UPDATE private_mission_proposal_usage_v1 SET proposal_sha256=?1",
            [sha256(RAW.as_bytes())],
        )
        .unwrap();
    let reserialized =
        serde_json::to_string(&serde_json::from_str::<serde_json::Value>(RAW).unwrap()).unwrap();
    assert_ne!(reserialized, RAW);
    assert!(fixture.persist(&reserialized).is_err());
    assert!(fixture.persist(RAW).is_ok());
}

#[test]
fn readonly_report_is_idempotent_and_preserves_negative_verdict_without_sparse_terminal() {
    let fixture = Fixture::new();
    drop(fixture.send(true));
    let first = fixture.persist(RAW).unwrap();
    let second = fixture.persist(RAW).unwrap();
    assert_eq!(first.raw_answer(), RAW);
    assert_eq!(first.report()["passed"], false);
    assert_eq!(first.report_sha256(), sha256(RAW.as_bytes()));
    assert_eq!(
        first.packet_sha256(),
        fixture.binding.require_readonly_review().unwrap()
    );
    assert_eq!(second.native_turn_id(), "turn-1");
    assert_eq!(second.totals(), totals());
    assert!(second.observation().terminal_sha256.is_none());
    assert!(second.observation().target_sha256.is_none());
    assert_eq!(fixture.count_reports(), 1);
    assert!(matches!(
        fixture
            .ledger
            .reserve_mission_proposal(&fixture.binding, &fixture.owner)
            .unwrap(),
        MissionProposalAdmission::Observed(_)
    ));
}

#[test]
fn readonly_report_rejects_packet_mismatch_invalid_json_and_oversize() {
    let fixture = Fixture::new();
    drop(fixture.send(true));
    assert!(ReportParts {
        binding: &fixture.binding,
        packet: &sha256(b"other"),
        raw: RAW
    }
    .validate()
    .is_err());
    for raw in ["[]", "null", "broken"] {
        assert!(fixture.persist(raw).is_err());
    }
    assert!(fixture
        .persist(&format!(
            "{{\"text\":\"{}\"}}",
            "x".repeat(MAX_REPORT_BYTES)
        ))
        .is_err());
    assert_eq!(fixture.count_reports(), 0);
}

#[test]
fn readonly_report_conflicting_answer_does_not_append_or_replace_fact() {
    let fixture = Fixture::new();
    drop(fixture.send(true));
    fixture.persist(RAW).unwrap();
    assert!(fixture.persist(r#"{"passed":true}"#).is_err());
    assert_eq!(fixture.count_reports(), 1);
    assert_eq!(
        fixture
            .ledger
            .readonly_review_readback(&fixture.binding)
            .unwrap()
            .unwrap()
            .raw_answer(),
        RAW
    );
}

#[test]
fn readonly_report_readback_rejects_tampered_turn_packet_digest_and_provider() {
    for field in [
        "native_turn_id",
        "readonly_review_packet_sha256",
        "report_sha256",
        "provider",
    ] {
        let fixture = Fixture::new();
        drop(fixture.send(true));
        fixture.persist(RAW).unwrap();
        let mut event = fixture.saved_event();
        if field == "provider" {
            event.provider = "other".into();
        } else {
            event.payload[field] = "wrong".into();
        }
        fixture.overwrite_event(&event);
        assert!(
            fixture
                .ledger
                .readonly_review_readback(&fixture.binding)
                .is_err(),
            "{field}"
        );
    }
}

#[test]
fn readonly_report_readback_rejects_duplicate_facts_and_missing_usage() {
    for duplicate in [true, false] {
        let fixture = Fixture::new();
        drop(fixture.send(true));
        fixture.persist(RAW).unwrap();
        if duplicate {
            let mut event = fixture.saved_event();
            event.sequence = fixture
                .ledger
                .next_runtime_sequence(&fixture.binding.run_id)
                .unwrap();
            event.event_id = format!(
                "{}:{}:{}",
                fixture.binding.run_id, fixture.binding.step_id, event.sequence
            );
            fixture.ledger.append_event(&event).unwrap();
        } else {
            fixture
                .ledger
                .connection()
                .unwrap()
                .execute("DELETE FROM private_mission_proposal_usage_v1", [])
                .unwrap();
        }
        assert!(fixture
            .ledger
            .readonly_review_readback(&fixture.binding)
            .is_err());
    }
}

#[test]
fn readonly_report_completion_requires_same_bound_native_raw_fact() {
    let fixture = Fixture::new();
    drop(fixture.send(true));
    fixture.persist(RAW).unwrap();
    let db = fixture.ledger.connection().unwrap();
    assert!(require_parts_completion_in(&db, &fixture.parts(RAW)).is_ok());
    assert!(require_parts_completion_in(&db, &fixture.parts(r#"{"passed":true}"#)).is_err());
    let mut other = fixture.binding.clone();
    other.input_sha256 = sha256(b"different original input");
    assert!(require_parts_completion_in(
        &db,
        &ReportParts {
            binding: &other,
            packet: other.require_readonly_review().unwrap(),
            raw: RAW
        }
    )
    .is_err());
}

#[test]
fn readonly_report_readback_does_not_confuse_formal_completion_with_another_report() {
    let fixture = Fixture::new();
    drop(fixture.send(true));
    fixture.persist(RAW).unwrap();
    let sequence = fixture
        .ledger
        .next_runtime_sequence(&fixture.binding.run_id)
        .unwrap();
    fixture.ledger.append_event(&RuntimeEvent {
        schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
        event_id: format!("{}:VERIFY:{sequence}", fixture.binding.run_id),
        run_id: fixture.binding.run_id.clone(), step_id: fixture.binding.step_id.clone(),
        capability_id: "VERIFY".into(), sequence, occurred_at: unix_now_string(),
        provider: fixture.binding.provider.clone(), event_type: RuntimeEventType::ToolCompleted,
        payload: serde_json::json!({"runtime_attempt":fixture.binding.attempt,"delivery_mode":MODE,
            "output_recorded":true,"output":{"passed":false}}),
    }).unwrap();
    assert_eq!(
        fixture
            .ledger
            .readonly_review_readback(&fixture.binding)
            .unwrap()
            .unwrap()
            .raw_answer(),
        RAW
    );
    assert!(require_parts_completion_in(
        &fixture.ledger.connection().unwrap(),
        &fixture.parts(RAW)
    )
    .is_ok());
}
