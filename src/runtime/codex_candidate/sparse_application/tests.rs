use super::*;
use crate::agent_core_contracts::{
    InteractionEnvelope, InteractionPrincipal, InteractionSource, InteractionTransport,
    LocalRunStatus, LocalStepStatus, RuntimeEventType,
};
use crate::runtime::codex_candidate::sparse_edits::{ApprovedFile, Scope};
use crate::store::local_runs::mission_proposals::{
    test_recovery_sparse_permit, tests, MissionProposalAdmission,
};
use crate::workspace_lease::{self, RuntimeLeaseGuard};
use serde_json::json;
use std::{fs, process::Command};

const ENV_ROOT: &str = "HIMIND_SPARSE_APPLICATION_FIXTURE_ROOT";
const ENV_CRASH: &str = "HIMIND_SPARSE_APPLICATION_CRASH_CHILD";
const CHILD_EXIT: i32 = 91;
const PATHS: [&str; 3] = ["ui/first.rs", "ui/second.rs", "keep.rs"];
const BASE: [&str; 3] = ["old alpha\r\n", "old beta\n", "leave this\n"];
const TARGET: [&str; 3] = ["new alpha\r\n", "new beta is longer\n", BASE[2]];

struct Trial(PathBuf);

impl Trial {
    fn new() -> Self {
        let trial =
            Self(std::env::temp_dir().join(format!("sparse-pin-{:016x}", rand::random::<u64>())));
        fs::create_dir(&trial.0).unwrap();
        fs::create_dir_all(trial.candidate().join(".git/objects")).unwrap();
        fs::write(
            trial.candidate().join(".git/HEAD"),
            b"ref: refs/heads/main\n",
        )
        .unwrap();
        fs::create_dir_all(trial.candidate().join("ui")).unwrap();
        fs::create_dir_all(trial.source().join("ui")).unwrap();
        for (path, text) in PATHS.into_iter().zip(BASE) {
            fs::write(trial.candidate().join(path), text).unwrap();
            fs::write(trial.source().join(path), text).unwrap();
        }
        trial
    }

    fn candidate(&self) -> PathBuf {
        self.0.join("candidate")
    }

    fn source(&self) -> PathBuf {
        self.0.join("original source")
    }

    fn ledger(&self) -> LocalRunLedger {
        LocalRunLedger::new(self.0.join("runs.sqlite3"))
    }

    fn pin(&self, writable: bool) -> Result<PinnedCandidate, Box<dyn Error>> {
        PinnedCandidate::open(&self.candidate(), &self.source(), PATHS, writable)
    }

    fn persisted(&self) -> (MissionProposalBinding, FrozenBatch) {
        let fixture = tests::binding();
        let saved = self
            .ledger()
            .mission_proposal_readback(&fixture.run_id, &fixture.step_id, fixture.attempt)
            .unwrap()
            .unwrap();
        (saved.binding, saved.frozen_sparse.unwrap())
    }

    fn texts(&self, source: bool) -> [String; 3] {
        let root = if source {
            self.source()
        } else {
            self.candidate()
        };
        PATHS.map(|path| fs::read_to_string(root.join(path)).unwrap())
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_dir(self.0.join("junction"));
        for root in [self.candidate(), self.source()] {
            for path in
                PATHS
                    .into_iter()
                    .chain(["keep-original", "alias.rs", "late-link.rs", ".git/HEAD"])
            {
                let _ = fs::remove_file(root.join(path));
            }
            if let Ok(entries) = fs::read_dir(root.join(".git")) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_str().is_some_and(|name| {
                        name.starts_with("himind-sparse-")
                            && (name.ends_with(".stage") || name.ends_with(".backup"))
                    }) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
            for path in ["ui", ".git/objects", ".git"] {
                let _ = fs::remove_dir(root.join(path));
            }
            let _ = fs::remove_dir(&root);
        }
        for name in [
            "runs.sqlite3",
            "runs.sqlite3-shm",
            "runs.sqlite3-wal",
            "runs.sqlite3-journal",
            "application-owner",
            "external-preserved",
        ] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn recipe(trial: &Trial, pin: &mut PinnedCandidate) -> (MissionProposalBinding, FrozenBatch) {
    let bytes = pin.current_bytes().unwrap();
    let hashes = BASE.map(|text| format!("{:x}", Sha256::digest(text.as_bytes())));
    let windows = BASE.map(|text| [0..text.len()]);
    let files = [0, 1, 2].map(|i| ApprovedFile {
        path: PATHS[i],
        bytes: BASE[i].len(),
        sha256: &hashes[i],
        windows: &windows[i],
    });
    let scope = Scope::capture(&files, &bytes).unwrap();
    let answer = json!({
        "schema":"himind.mission.sparse_edits.v1","scope_sha256":scope.digest(),
        "edits":[
            {"path":PATHS[0],"excerpt":0,"before":BASE[0],"after":TARGET[0]},
            {"path":PATHS[1],"excerpt":0,"before":BASE[1],"after":TARGET[1]}
        ]
    });
    let batch = scope.freeze(&answer.to_string(), &bytes).unwrap();
    let mut binding = tests::binding();
    binding.relative_file.clear();
    binding.base_sha256.clear();
    binding.scope_sha256 = Some(scope.digest().into());
    binding.pinned_scope_sha256 = Some(pin.digest().into());
    binding.workspace_ref = trial.candidate().to_str().unwrap().into();
    binding.provider = "personal.codex".into();
    binding.host_descriptor_sha256 = Some(digest(b"immutable fixture host descriptor"));
    (binding, batch)
}

fn session(binding: &MissionProposalBinding) -> String {
    format!(
        "{}:{}:{}",
        binding.occurrence_id, binding.mission_id, binding.step_id
    )
}

fn valid_lease(
    lease_id: &str,
    trial: &Trial,
    binding: &MissionProposalBinding,
) -> Result<(), Box<dyn Error>> {
    let active = workspace_lease::validate_active(lease_id, &trial.candidate(), "write")?;
    if !active.runtime_managed || active.owner_session != session(binding) {
        return Err("workspace lease ownership mismatch".into());
    }
    Ok(())
}

#[test]
fn windows_rejects_links_aliases_and_concurrent_writers() {
    let trial = Trial::new();
    let candidate = trial.candidate();
    let source = trial.source();
    let pinned = trial.pin(true).unwrap();
    assert!(fs::write(candidate.join(PATHS[0]), "external write").is_err());
    assert!(fs::rename(candidate.join(PATHS[2]), candidate.join("keep-original")).is_err());
    assert!(trial.pin(true).is_err());
    drop(pinned);
    assert!(PinnedCandidate::open(&candidate, &candidate, PATHS, false).is_err());
    assert!(PinnedCandidate::open(&candidate, &source, ["ui/FIRST.rs"], false).is_err());
    assert!(PinnedCandidate::open(&candidate, &source, ["ui/first.rs:stream"], false).is_err());
    fs::hard_link(source.join(PATHS[0]), candidate.join("alias.rs")).unwrap();
    assert!(PinnedCandidate::open(&candidate, &source, ["alias.rs"], true).is_err());
    let junction = trial.0.join("junction");
    let result = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&candidate)
        .output()
        .unwrap();
    assert!(result.status.success(), "junction fixture: {result:?}");
    assert!(PinnedCandidate::open(&junction, &source, PATHS, true).is_err());
    assert_eq!(trial.texts(true), BASE);
    assert_eq!(trial.texts(false), BASE);
}

#[test]
fn same_bytes_on_replaced_unedited_file_cannot_apply_or_recover() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut initial = trial.pin(false).unwrap();
    let (binding, batch) = recipe(&trial, &mut initial);
    let (_, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, initial.digest(), &batch);
    drop(initial);
    fs::rename(
        trial.candidate().join(PATHS[2]),
        trial.candidate().join("keep-original"),
    )
    .unwrap();
    fs::write(trial.candidate().join(PATHS[2]), BASE[2]).unwrap();
    let mut substitute = trial.pin(true).unwrap();
    assert_ne!(
        binding.pinned_scope_sha256.as_deref(),
        Some(substitute.digest())
    );
    assert!(substitute
        .apply(permit, &batch, |_| panic!("identity check must come first"))
        .is_err());
    assert_eq!(
        substitute.readback(&ledger, &binding, &batch).unwrap(),
        ApplicationReadback::Hold
    );
    assert_eq!(trial.texts(false), BASE);
}

#[test]
fn lost_runtime_workspace_lease_after_intent_blocks_first_file() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut pinned = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pinned);
    let (_, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, pinned.digest(), &batch);
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    let lease_id = lease.lease_id().to_owned();
    let mut lease = Some(lease);
    assert!(pinned
        .apply_observed(
            permit,
            &batch,
            |authority| valid_lease(&lease_id, &trial, authority),
            |boundary| {
                if boundary == Boundary::IntentCommitted {
                    drop(lease.take());
                }
            }
        )
        .is_err());
    assert_eq!(
        pinned.readback(&ledger, &binding, &batch).unwrap(),
        ApplicationReadback::Hold
    );
    assert_eq!(trial.texts(false), BASE);
}

#[test]
fn lost_localrun_lease_cannot_record_an_intent() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut pinned = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pinned);
    let (owner, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, pinned.digest(), &batch);
    assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
    assert!(pinned.apply(permit, &batch, |_| Ok(())).is_err());
    assert_eq!(
        pinned.readback(&ledger, &binding, &batch).unwrap(),
        ApplicationReadback::FrozenBeforeIntent
    );
    assert_eq!(trial.texts(false), BASE);
}

#[test]
fn restart_uses_only_matching_readback_and_never_reissues_the_live_write() {
    for (name, expected, bytes) in [
        (
            "before_intent",
            ApplicationReadback::FrozenBeforeIntent,
            BASE,
        ),
        ("after_intent", ApplicationReadback::Hold, BASE),
        (
            "first_file",
            ApplicationReadback::Hold,
            [TARGET[0], BASE[1], BASE[2]],
        ),
        ("before_receipt", ApplicationReadback::Hold, TARGET),
        ("after_receipt", ApplicationReadback::Applied, TARGET),
    ] {
        let trial = Trial::new();
        crash(&trial, name);
        let (binding, batch) = trial.persisted();
        let ledger = trial.ledger();
        let mut pinned = trial.pin(false).unwrap();
        assert_eq!(
            pinned.readback(&ledger, &binding, &batch).unwrap(),
            expected,
            "{name}"
        );
        assert!(matches!(
            ledger
                .reserve_mission_proposal(&binding, "restart")
                .unwrap(),
            MissionProposalAdmission::Observed(_)
        ));
        assert_eq!(trial.texts(false), bytes, "{name}");
        assert_eq!(trial.texts(true), BASE, "{name}");
    }
}

fn completion_input(trial: &Trial) -> Option<VerifiedSparseApplication> {
    let fixture = tests::binding();
    let ledger = trial.ledger();
    let saved = ledger
        .mission_proposal_readback(&fixture.run_id, &fixture.step_id, fixture.attempt)
        .unwrap()
        .unwrap();
    trial
        .pin(false)
        .unwrap()
        .into_completion(&ledger, saved)
        .unwrap()
}

fn record_interaction(ledger: &LocalRunLedger, binding: &MissionProposalBinding) {
    ledger
        .record_interaction(&InteractionEnvelope {
            schema_version: "interaction_envelope.v1".into(),
            interaction_id: "fixture-interaction".into(),
            idempotency_key: binding.run_id.clone(),
            correlation_id: binding.run_id.clone(),
            source: InteractionSource::Workflow,
            transport: InteractionTransport::Local,
            principal: InteractionPrincipal {
                local_principal_id: "fixture".into(),
                delegated_user_id: String::new(),
                ai_client_id: String::new(),
            },
            agent_id: "fixture".into(),
            device_id: String::new(),
            workspace_ref: binding.workspace_ref.clone(),
            business_context: json!({}),
            reply_target: json!({}),
            attachments: vec![],
            policy_context: json!({}),
            runtime_hint: binding.provider.clone(),
            created_at: "1700000000".into(),
        })
        .unwrap();
}

#[test]
fn restart_projects_only_an_applied_attempt_and_preserves_original_turn_and_usage() {
    for boundary in [
        "before_intent",
        "after_intent",
        "first_file",
        "before_receipt",
    ] {
        let trial = Trial::new();
        crash(&trial, boundary);
        assert!(completion_input(&trial).is_none(), "{boundary}");
    }
    let trial = Trial::new();
    crash(&trial, "after_receipt");
    let ledger = trial.ledger();
    let mut completion = completion_input(&trial).unwrap();
    let binding = completion.binding().clone();
    record_interaction(&ledger, &binding);
    let mut interrupted = ledger.get_run(&binding.run_id).unwrap().unwrap();
    assert!(ledger
        .hold_uncertain_mission_delivery(&mut interrupted)
        .unwrap());
    assert!(interrupted.awaits_delivery_reconciliation());
    let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
    assert!(runner
        .finalize_private_mission_readback(&mut completion, |_| Err("claim revoked".into()))
        .is_err());
    assert_eq!(
        ledger.get_run(&binding.run_id).unwrap().unwrap(),
        interrupted
    );
    let completed = runner
        .finalize_private_mission_readback(&mut completion, |actual| {
            assert!(actual == &binding);
            Ok(())
        })
        .unwrap();
    assert_eq!(completed.status, LocalRunStatus::Succeeded);
    assert_eq!(completed.steps[0].status, LocalStepStatus::Succeeded);
    assert_eq!(completed.steps[0].attempt, 1);
    assert_eq!(
        completed
            .usage
            .as_ref()
            .map(|u| (u.input_tokens, u.output_tokens)),
        Some((9, 4))
    );
    let events = ledger.list_events(&binding.run_id).unwrap();
    let results: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == RuntimeEventType::ToolCompleted)
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].payload["output"]["changed_files"],
        json!([PATHS[0], PATHS[1]])
    );
    assert_eq!(
        results[0].payload["output"]["codex"]["native_turn_id"],
        "turn-1"
    );
    assert!(runner
        .finalize_private_mission_readback(&mut completion, |_| panic!(
            "terminal attempt must not advance"
        ))
        .is_err());
    assert_eq!(ledger.list_events(&binding.run_id).unwrap(), events);
    assert_eq!(trial.texts(true), BASE);
    assert_eq!(trial.texts(false), TARGET);
}

#[test]
fn readback_cannot_displace_a_live_attempt_owner() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut pins = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pins);
    let (live_owner, permit) =
        tests::pin_and_freeze_fixture(&ledger, &binding, pins.digest(), &batch);
    pins.apply(permit, &batch, |_| Ok(())).unwrap();
    drop(pins);
    let mut completion = completion_input(&trial).unwrap();
    let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
    assert!(runner
        .finalize_private_mission_readback(&mut completion, |_| panic!(
            "live owner must not be displaced"
        ))
        .is_err());
    assert!(ledger
        .release_run_lease(&binding.run_id, &live_owner)
        .unwrap());
}

#[test]
fn completion_does_not_replace_a_canceled_attempt_or_trust_changed_target_bytes() {
    let trial = Trial::new();
    crash(&trial, "after_receipt");
    let ledger = trial.ledger();
    let mut completion = completion_input(&trial).unwrap();
    let binding = completion.binding().clone();
    record_interaction(&ledger, &binding);
    let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
    let run = ledger.get_run(&binding.run_id).unwrap().unwrap();
    runner.cancel(run, "fixture stop").unwrap();
    assert!(runner
        .finalize_private_mission_readback(&mut completion, |_| panic!(
            "canceled attempt must not advance"
        ))
        .is_err());
    assert_eq!(
        ledger.get_run(&binding.run_id).unwrap().unwrap().status,
        LocalRunStatus::Canceled
    );
    assert!(!ledger
        .list_events(&binding.run_id)
        .unwrap()
        .iter()
        .any(|e| e.event_type == RuntimeEventType::ToolCompleted));
    drop(completion);
    fs::write(
        trial.candidate().join(PATHS[0]),
        "modified after durable application",
    )
    .unwrap();
    assert!(completion_input(&trial).is_none());
}

fn crash(trial: &Trial, phase: &str) {
    crash_named(trial, phase, "application_crash_child");
}

fn crash_named(trial: &Trial, phase: &str, name: &str) {
    let module = module_path!().split_once("::").unwrap().1;
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            &format!("{module}::{name}"),
            "--test-threads=1",
        ])
        .env(ENV_ROOT, &trial.0)
        .env(ENV_CRASH, phase)
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(CHILD_EXIT), "{phase}: {child:?}");
}

#[test]
fn crash_in_rename_gap_keeps_original_and_intent() {
    let trial = Trial::new();
    crash(&trial, "parked");
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Intent(_)
    ));
    assert!(trial.pin(false).is_err());
    assert!(matches!(
        ledger
            .reserve_mission_proposal(&binding, "restart")
            .unwrap(),
        MissionProposalAdmission::Observed(_)
    ));
    assert_eq!(retained_originals(&trial), vec![BASE[0]]);
    assert_eq!(trial.texts(true), BASE);
}

fn retained_originals(trial: &Trial) -> Vec<String> {
    fs::read_dir(trial.candidate().join(".git"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".backup"))
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .collect()
}

fn fresh_recovery<'a>(
    trial: &Trial,
    ledger: &'a LocalRunLedger,
    binding: &MissionProposalBinding,
    batch: &FrozenBatch,
) -> RecoverySparseApplyPermit<'a> {
    let owner_file = trial.0.join("application-owner");
    let previous = fs::read_to_string(&owner_file).unwrap();
    let (owner, permit) = test_recovery_sparse_permit(ledger, binding, &previous, batch);
    fs::write(owner_file, owner).unwrap();
    permit
}

fn saved_journal(trial: &Trial) -> (String, ApplicationJournal) {
    let (binding, batch) = trial.persisted();
    let encoded = trial
        .ledger()
        .sparse_application_journal(&binding, &batch)
        .unwrap()
        .unwrap();
    let saved = ApplicationJournal::decode(&encoded, &binding, &batch).unwrap();
    (encoded, saved)
}

#[test]
fn journal_recovery_finishes_each_crash_window_and_repeats_without_reapplying() {
    for phase in [
        "before_intent",
        "after_intent",
        "parked",
        "first_file",
        "before_receipt",
        "after_receipt",
    ] {
        let trial = Trial::new();
        crash(&trial, phase);
        let (binding, batch) = trial.persisted();
        let ledger = trial.ledger();
        let before = ledger.sparse_application_journal(&binding, &batch).unwrap();
        let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let mut recovered = PinnedCandidate::recover(
            &ledger,
            &trial.candidate(),
            &trial.source(),
            PATHS,
            permit,
            &batch,
            |authority| valid_lease(lease.lease_id(), &trial, authority),
        )
        .unwrap();
        assert_eq!(
            recovered.readback(&ledger, &binding, &batch).unwrap(),
            ApplicationReadback::Applied,
            "{phase}"
        );
        let (encoded, saved) = saved_journal(&trial);
        if let Some(before) = before {
            assert_eq!(before, encoded, "{phase}");
        }
        for (name, file) in &saved.files {
            assert_eq!(
                recovered.files[name].identity, file.target,
                "{phase}: {name}"
            );
            if let Some(backup) = &file.backup {
                let mut original = open_pin(&recovered.staging.join(backup), false, false).unwrap();
                assert_eq!(original.identity, file.original, "{phase}: {name}");
                let index = PATHS.iter().position(|path| path == name).unwrap();
                assert_eq!(read_pin(&mut original).unwrap(), BASE[index].as_bytes());
            }
        }
        assert_eq!(trial.texts(false), TARGET, "{phase}");
        assert_eq!(trial.texts(true), BASE, "{phase}");
        let events = ledger.list_events(&binding.run_id).unwrap();
        for phase in ["intent", "completed"] {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.payload["phase"] == phase)
                    .count(),
                1
            );
        }
        drop(recovered);
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let mut mutation_boundaries = Vec::new();
        let repeated = PinnedCandidate::recover_observed(
            &ledger,
            &trial.candidate(),
            &trial.source(),
            PATHS,
            permit,
            &batch,
            |authority| valid_lease(lease.lease_id(), &trial, authority),
            |point| {
                if matches!(
                    point,
                    Boundary::IntentCommitted
                        | Boundary::OriginalParked(_)
                        | Boundary::FileFlushed(_)
                ) {
                    mutation_boundaries.push(point);
                }
            },
        )
        .unwrap();
        assert!(mutation_boundaries.is_empty());
        assert_eq!(ledger.list_events(&binding.run_id).unwrap(), events);
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded)
        );
        assert!(matches!(
            ledger
                .reserve_mission_proposal(&binding, "must-not-send")
                .unwrap(),
            MissionProposalAdmission::Observed(_)
        ));
        drop(repeated);
        assert_eq!(trial.texts(false), TARGET);
    }
}

#[test]
fn journal_recovery_itself_survives_hard_exit_and_reopens_the_same_physical_plan() {
    for phase in ["parked", "first_file", "second_parked", "before_receipt"] {
        let trial = Trial::new();
        crash(&trial, "after_intent");
        let (encoded, saved) = saved_journal(&trial);
        crash_named(&trial, phase, "application_recovery_crash_child");
        let (binding, batch) = trial.persisted();
        let ledger = trial.ledger();
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded.clone())
        );
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
        let recovered = PinnedCandidate::recover(
            &ledger,
            &trial.candidate(),
            &trial.source(),
            PATHS,
            permit,
            &batch,
            |authority| valid_lease(lease.lease_id(), &trial, authority),
        )
        .unwrap();
        for (name, file) in &saved.files {
            assert_eq!(recovered.files[name].identity, file.target, "{phase}");
        }
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded)
        );
        drop(recovered);
        assert_eq!(trial.texts(false), TARGET);
        assert_eq!(trial.texts(true), BASE);
    }
}

#[test]
fn journal_recovery_rejects_same_bytes_external_stage_backup_target_or_untouched_inode() {
    for kind in ["stage", "backup", "target", "untouched"] {
        let trial = Trial::new();
        crash(
            &trial,
            if kind == "backup" {
                "parked"
            } else if kind == "stage" {
                "after_intent"
            } else {
                "first_file"
            },
        );
        let (binding, batch) = trial.persisted();
        let (encoded, saved) = saved_journal(&trial);
        let first = &saved.files[PATHS[0]];
        let selected = match kind {
            "stage" => trial
                .candidate()
                .join(".git")
                .join(first.stage.as_ref().unwrap()),
            "backup" => trial
                .candidate()
                .join(".git")
                .join(first.backup.as_ref().unwrap()),
            "target" => trial.candidate().join(PATHS[0]),
            _ => trial.candidate().join(PATHS[2]),
        };
        let bytes = fs::read(&selected).unwrap();
        let original_id = open_pin(&selected, false, false).unwrap().identity;
        fs::rename(&selected, trial.0.join("external-preserved")).unwrap();
        fs::write(&selected, &bytes).unwrap();
        assert_ne!(
            open_pin(&selected, false, false).unwrap().identity,
            original_id
        );
        let ledger = trial.ledger();
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
        assert!(
            PinnedCandidate::recover(
                &ledger,
                &trial.candidate(),
                &trial.source(),
                PATHS,
                permit,
                &batch,
                |authority| valid_lease(lease.lease_id(), &trial, authority),
            )
            .is_err(),
            "{kind}"
        );
        assert_eq!(fs::read(&selected).unwrap(), bytes, "{kind}");
        assert_eq!(fs::read(trial.0.join("external-preserved")).unwrap(), bytes);
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded)
        );
        assert!(matches!(
            ledger.sparse_application_state(&binding, &batch).unwrap(),
            SparseApplicationState::Intent(_)
        ));
        assert_eq!(trial.texts(true), BASE);
    }
}

#[test]
fn journal_recovery_stops_in_rename_gap_and_retries_the_identical_plan() {
    let trial = Trial::new();
    crash(&trial, "after_intent");
    let (binding, batch) = trial.persisted();
    let (encoded, saved) = saved_journal(&trial);
    let ledger = trial.ledger();
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    let permitted = std::cell::Cell::new(true);
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    assert!(PinnedCandidate::recover_observed(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| {
            if !permitted.get() {
                return Err("current claim revoked".into());
            }
            valid_lease(lease.lease_id(), &trial, authority)
        },
        |point| {
            if point == Boundary::OriginalParked(1) {
                permitted.set(false);
            }
        },
    )
    .is_err());
    assert!(!trial.candidate().join(PATHS[0]).exists());
    let first = &saved.files[PATHS[0]];
    let backup = trial
        .candidate()
        .join(".git")
        .join(first.backup.as_ref().unwrap());
    let stage = trial
        .candidate()
        .join(".git")
        .join(first.stage.as_ref().unwrap());
    assert_eq!(
        open_pin(&backup, false, false).unwrap().identity,
        first.original
    );
    assert_eq!(
        open_pin(&stage, false, false).unwrap().identity,
        first.target
    );
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded.clone())
    );
    permitted.set(true);
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let recovered = PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
    )
    .unwrap();
    assert_eq!(recovered.files[PATHS[0]].identity, first.target);
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded)
    );
    drop(recovered);
    assert_eq!(trial.texts(false), TARGET);
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn journal_recovery_never_clobbers_an_entry_created_in_the_resume_gap() {
    let trial = Trial::new();
    crash(&trial, "after_intent");
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    let foreign = trial.candidate().join(PATHS[0]);
    assert!(PinnedCandidate::recover_observed(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
        |point| {
            if point == Boundary::OriginalParked(1) {
                fs::write(&foreign, b"FOREIGN ENTRY").unwrap();
            }
        },
    )
    .is_err());
    assert_eq!(fs::read(&foreign).unwrap(), b"FOREIGN ENTRY");
    assert_eq!(retained_originals(&trial), vec![BASE[0]]);
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Intent(_)
    ));
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn journal_recovery_lost_run_lease_cannot_start_or_resume_writes() {
    for phase in [
        "before_intent",
        "after_intent",
        "first_file",
        "before_receipt",
    ] {
        let trial = Trial::new();
        crash(&trial, phase);
        let (binding, batch) = trial.persisted();
        let ledger = trial.ledger();
        let before = ledger.sparse_application_journal(&binding, &batch).unwrap();
        let bytes = trial.texts(false);
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let owner = fs::read_to_string(trial.0.join("application-owner")).unwrap();
        assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
        assert!(PinnedCandidate::recover(
            &ledger,
            &trial.candidate(),
            &trial.source(),
            PATHS,
            permit,
            &batch,
            |_| Ok(()),
        )
        .is_err());
        assert_eq!(trial.texts(false), bytes, "{phase}");
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            before
        );
        assert_eq!(trial.texts(true), BASE);
    }
}

#[test]
fn journal_decoding_rejects_different_recipe_scope_attempt_paths_and_directories() {
    let trial = Trial::new();
    crash(&trial, "after_intent");
    let (binding, batch) = trial.persisted();
    let (encoded, _) = saved_journal(&trial);
    for key in [
        "schema",
        "binding_sha256",
        "recipe_sha256",
        "base_scope_sha256",
    ] {
        let mut value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        value[key] = json!("other");
        assert!(ApplicationJournal::decode(&value.to_string(), &binding, &batch).is_err());
    }
    let mut other = binding.clone();
    other.attempt += 1;
    assert!(ApplicationJournal::decode(&encoded, &other, &batch).is_err());
    let mut saved = ApplicationJournal::decode(&encoded, &binding, &batch).unwrap();
    saved.files.get_mut(PATHS[0]).unwrap().stage = Some("../foreign.stage".into());
    assert!(ApplicationJournal::decode(&saved.encode().unwrap(), &binding, &batch).is_err());
    let mut saved = ApplicationJournal::decode(&encoded, &binding, &batch).unwrap();
    saved.directories.values_mut().next().unwrap().id[0] ^= 1;
    assert!(PinnedCandidate::reopen_journal(
        &trial.candidate(),
        &trial.source(),
        PATHS,
        &saved,
        &batch
    )
    .is_err());
    assert_eq!(trial.texts(false), BASE);
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn hardlink_created_after_validation_keeps_original_bytes() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut pin = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pin);
    let (_, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, pin.digest(), &batch);
    let mut checks = 0;
    let alias = trial.source().join("late-link.rs");
    pin.apply(permit, &batch, |_| {
        checks += 1;
        if checks == 2 {
            fs::hard_link(trial.candidate().join(PATHS[0]), &alias)?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        pin.readback(&ledger, &binding, &batch).unwrap(),
        ApplicationReadback::Applied
    );
    assert_eq!(fs::read_to_string(alias).unwrap(), BASE[0]);
    assert_eq!(trial.texts(false), TARGET);
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn concurrent_entry_in_gap_is_not_overwritten_or_counted_completed() {
    let trial = Trial::new();
    let ledger = trial.ledger();
    let mut pin = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pin);
    let (_, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, pin.digest(), &batch);
    let conflicting = trial.candidate().join(PATHS[0]);
    assert!(pin
        .apply_observed(
            permit,
            &batch,
            |_| Ok(()),
            |point| {
                if point == Boundary::OriginalParked(1) {
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&conflicting)
                        .unwrap()
                        .write_all(b"ANOTHER ACTOR")
                        .unwrap();
                }
            }
        )
        .is_err());
    drop(pin);
    assert_eq!(fs::read_to_string(conflicting).unwrap(), "ANOTHER ACTOR");
    assert_eq!(retained_originals(&trial), vec![BASE[0]]);
    let mut reopened = trial.pin(false).unwrap();
    assert_eq!(
        reopened.readback(&ledger, &binding, &batch).unwrap(),
        ApplicationReadback::Hold
    );
    assert_eq!(trial.texts(true), BASE);
}

#[test]
#[ignore = "abrupt child of restart_uses_only_matching_readback_and_never_reissues_the_live_write"]
fn application_crash_child() {
    let root = std::env::var_os(ENV_ROOT).expect("intentional crash fixture root");
    let trial = Trial(PathBuf::from(root));
    let point = match std::env::var(ENV_CRASH).unwrap().as_str() {
        "before_intent" => Boundary::BeforeIntent,
        "after_intent" => Boundary::IntentCommitted,
        "parked" => Boundary::OriginalParked(1),
        "first_file" => Boundary::FileFlushed(1),
        "before_receipt" => Boundary::VerifiedBeforeCommit,
        "after_receipt" => Boundary::Completed,
        _ => panic!("unknown abrupt child phase"),
    };
    let ledger = trial.ledger();
    let mut pinned = trial.pin(true).unwrap();
    let (binding, batch) = recipe(&trial, &mut pinned);
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    let (owner, permit) = tests::pin_and_freeze_fixture(&ledger, &binding, pinned.digest(), &batch);
    fs::write(trial.0.join("application-owner"), owner).unwrap();
    pinned
        .apply_observed(
            permit,
            &batch,
            |identity| valid_lease(lease.lease_id(), &trial, identity),
            |seen| {
                if seen == point {
                    std::process::exit(CHILD_EXIT);
                }
            },
        )
        .unwrap();
    panic!("missed requested hard exit");
}

#[test]
#[ignore = "abrupt child of journal_recovery_itself_survives_hard_exit_and_reopens_the_same_physical_plan"]
fn application_recovery_crash_child() {
    let root = std::env::var_os(ENV_ROOT).expect("intentional recovery crash fixture root");
    let trial = Trial(PathBuf::from(root));
    let point = match std::env::var(ENV_CRASH).unwrap().as_str() {
        "parked" => Boundary::OriginalParked(1),
        "first_file" => Boundary::FileFlushed(1),
        "second_parked" => Boundary::OriginalParked(2),
        "before_receipt" => Boundary::VerifiedBeforeCommit,
        _ => panic!("unknown recovery hard exit phase"),
    };
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    PinnedCandidate::recover_observed(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
        |seen| {
            if seen == point {
                std::process::exit(CHILD_EXIT);
            }
        },
    )
    .unwrap();
    panic!("missed requested recovery hard exit");
}

// Use deterministic metadata drift instead of depending on the filesystem's
// short-lived filename-tunnel cache during a fast fixture run.
fn set_fixture_creation(handle: &File, created: [u32; 2]) {
    let creation = windows_sys::Win32::Foundation::FILETIME {
        dwHighDateTime: created[0],
        dwLowDateTime: created[1],
    };
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::SetFileTime(
            handle.as_raw_handle(),
            &creation,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_ne!(
        ok,
        0,
        "fixture creation: {}",
        std::io::Error::last_os_error()
    );
}

fn set_fixture_path_creation(path: &Path, created: [u32; 2]) {
    let handle = OpenOptions::new()
        .access_mode(
            FILE_READ_ATTRIBUTES | windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES,
        )
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    set_fixture_creation(&handle, created);
}

/// Preserve an actual old v1 intent and install its exact first target inode,
/// but leave the destination creation time inherited from the saved original.
fn fixture_v1_installed_tunneled_target(trial: &Trial) -> (String, ApplicationJournal) {
    set_fixture_path_creation(&trial.candidate().join(PATHS[0]), [30_000_000, 13579]);
    crash(trial, "after_intent");
    let (encoded, saved) = saved_journal(trial);
    let first = &saved.files[PATHS[0]];
    assert_ne!(first.original.created, first.target.created);
    let destination = trial.candidate().join(PATHS[0]);
    let backup = trial
        .candidate()
        .join(".git")
        .join(first.backup.as_ref().unwrap());
    let stage = trial
        .candidate()
        .join(".git")
        .join(first.stage.as_ref().unwrap());
    let original = open_pin(&destination, false, true).unwrap();
    let target_handle = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&stage)
        .unwrap();
    let target = checked_pin(target_handle, &stage, false).unwrap();
    assert_eq!(original.identity, first.original);
    assert_eq!(target.identity, first.target);
    rename_no_clobber(&original.handle, &backup).unwrap();
    rename_no_clobber(&target.handle, &destination).unwrap();
    set_fixture_creation(&target.handle, first.original.created);
    let observed = inspect(&target.handle, false).unwrap();
    assert_eq!(observed.volume, first.target.volume);
    assert_eq!(observed.id, first.target.id);
    assert_eq!(observed.created, first.original.created);
    drop(target);
    drop(original);
    assert!(!stage.exists());
    assert_eq!(
        open_pin(&backup, false, false).unwrap().identity,
        first.original
    );
    (encoded, saved)
}

#[test]
fn fresh_target_rename_restores_only_committed_creation_identity() {
    let trial = Trial::new();
    set_fixture_path_creation(&trial.candidate().join(PATHS[0]), [30_000_000, 24680]);
    let pins = trial.pin(true).unwrap();
    let old = &pins.files[PATHS[0]];
    let mut staged = StagedFile::create(
        &pins.staging,
        PATHS[0].into(),
        old.path.clone(),
        &format!("himind-sparse-{}", "a".repeat(64)),
        TARGET[0].as_bytes(),
    )
    .unwrap();
    staged.preserve = true;
    let target = staged.pin.as_mut().unwrap();
    let expected = target.identity;
    assert_ne!(expected.created, old.identity.created);
    rename_no_clobber(&old.handle, &staged.backup).unwrap();
    rename_no_clobber(&target.handle, &staged.destination).unwrap();
    set_fixture_creation(&target.handle, old.identity.created);
    restore_creation(target, expected, old.identity).unwrap();
    assert_eq!(inspect(&target.handle, false).unwrap(), expected);
    // An already-correct target remains exactly correct on repeated observation.
    restore_creation(target, expected, old.identity).unwrap();
    assert_eq!(inspect(&target.handle, false).unwrap(), expected);
    assert_eq!(inspect(&old.handle, false).unwrap(), old.identity);
    assert_eq!(fs::read(&staged.destination).unwrap(), TARGET[0].as_bytes());
}

#[test]
fn restore_creation_rejects_arbitrary_timestamp_or_different_inode() {
    for kind in ["timestamp", "inode"] {
        let trial = Trial::new();
        let path = trial.candidate().join(".git/creation-test-target");
        fs::write(&path, b"target bytes").unwrap();
        let handle = OpenOptions::new()
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .unwrap();
        let mut target = checked_pin(handle, &path, false).unwrap();
        let mut expected = target.identity;
        let original = FileIdentity {
            created: [30_000_000, 17],
            ..expected
        };
        if kind == "timestamp" {
            set_fixture_creation(&target.handle, [30_000_000, 19]);
        } else {
            set_fixture_creation(&target.handle, original.created);
            expected.id[0] ^= 1;
        }
        let before = inspect(&target.handle, false).unwrap();
        assert!(
            restore_creation(&mut target, expected, original).is_err(),
            "{kind}"
        );
        assert_eq!(inspect(&target.handle, false).unwrap(), before, "{kind}");
        drop(target);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn v1_tunneled_target_recovers_same_journal_and_is_idempotent() {
    let trial = Trial::new();
    let (encoded, saved) = fixture_v1_installed_tunneled_target(&trial);
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let recovered = PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
    )
    .unwrap();
    for (name, file) in &saved.files {
        assert_eq!(
            inspect(&recovered.files[name].handle, false).unwrap(),
            file.target
        );
    }
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded.clone())
    );
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Completed(_)
    ));
    let events = ledger.list_events(&binding.run_id).unwrap();
    for phase in ["intent", "completed"] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.payload["phase"] == phase)
                .count(),
            1
        );
    }
    drop(recovered);
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let repeated = PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
    )
    .unwrap();
    assert_eq!(
        inspect(&repeated.files[PATHS[0]].handle, false).unwrap(),
        saved.files[PATHS[0]].target
    );
    assert_eq!(ledger.list_events(&binding.run_id).unwrap(), events);
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded)
    );
    drop(repeated);
    assert_eq!(trial.texts(false), TARGET);
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn v1_tunneled_target_rejects_arbitrary_creation_or_replaced_inode() {
    for kind in ["timestamp", "inode"] {
        let trial = Trial::new();
        let (encoded, saved) = fixture_v1_installed_tunneled_target(&trial);
        let path = trial.candidate().join(PATHS[0]);
        let bytes = fs::read(&path).unwrap();
        if kind == "timestamp" {
            set_fixture_path_creation(&path, [30_000_000, 23]);
        } else {
            fs::rename(&path, trial.0.join("external-preserved")).unwrap();
            fs::write(&path, &bytes).unwrap();
            set_fixture_path_creation(&path, saved.files[PATHS[0]].original.created);
        }
        let before = open_pin(&path, false, false).unwrap().identity;
        let (binding, batch) = trial.persisted();
        let ledger = trial.ledger();
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
        assert!(
            PinnedCandidate::recover(
                &ledger,
                &trial.candidate(),
                &trial.source(),
                PATHS,
                permit,
                &batch,
                |authority| valid_lease(lease.lease_id(), &trial, authority),
            )
            .is_err(),
            "{kind}"
        );
        assert_eq!(
            open_pin(&path, false, false).unwrap().identity,
            before,
            "{kind}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{kind}");
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded)
        );
        assert!(matches!(
            ledger.sparse_application_state(&binding, &batch).unwrap(),
            SparseApplicationState::Intent(_)
        ));
    }
}

#[test]
fn v1_tunneled_target_lost_authority_never_repairs_metadata() {
    let trial = Trial::new();
    let (encoded, _) = fixture_v1_installed_tunneled_target(&trial);
    let path = trial.candidate().join(PATHS[0]);
    let before = open_pin(&path, false, false).unwrap().identity;
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let calls = std::cell::Cell::new(0usize);
    assert!(PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |_| {
            calls.set(calls.get() + 1);
            if calls.get() >= 2 {
                Err("fixture authority revoked after read-only observation".into())
            } else {
                Ok(())
            }
        },
    )
    .is_err());
    assert!(calls.get() >= 2);
    assert_eq!(open_pin(&path, false, false).unwrap().identity, before);
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded)
    );
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Intent(_)
    ));
}

#[test]
fn v1_tunneled_target_lost_localrun_lease_never_repairs_metadata() {
    let trial = Trial::new();
    let (encoded, _) = fixture_v1_installed_tunneled_target(&trial);
    let path = trial.candidate().join(PATHS[0]);
    let before = open_pin(&path, false, false).unwrap().identity;
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let owner = fs::read_to_string(trial.0.join("application-owner")).unwrap();
    assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
    assert!(PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |_| Ok(()),
    )
    .is_err());
    assert_eq!(open_pin(&path, false, false).unwrap().identity, before);
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded)
    );
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Intent(_)
    ));
}

#[test]
fn completed_v1_application_never_repairs_later_creation_drift() {
    let trial = Trial::new();
    set_fixture_path_creation(&trial.candidate().join(PATHS[0]), [30_000_000, 97531]);
    crash(&trial, "after_receipt");
    let (encoded, saved) = saved_journal(&trial);
    let first = &saved.files[PATHS[0]];
    assert_ne!(first.original.created, first.target.created);
    let path = trial.candidate().join(PATHS[0]);
    set_fixture_path_creation(&path, first.original.created);
    let before = open_pin(&path, false, false).unwrap().identity;
    let (binding, batch) = trial.persisted();
    let ledger = trial.ledger();
    let events = ledger.list_events(&binding.run_id).unwrap();
    assert!(matches!(
        ledger.sparse_application_state(&binding, &batch).unwrap(),
        SparseApplicationState::Completed(_)
    ));
    let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
    let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
    assert!(PinnedCandidate::recover(
        &ledger,
        &trial.candidate(),
        &trial.source(),
        PATHS,
        permit,
        &batch,
        |authority| valid_lease(lease.lease_id(), &trial, authority),
    )
    .is_err());
    assert_eq!(open_pin(&path, false, false).unwrap().identity, before);
    assert_eq!(ledger.list_events(&binding.run_id).unwrap(), events);
    assert_eq!(
        ledger.sparse_application_journal(&binding, &batch).unwrap(),
        Some(encoded)
    );
    assert_eq!(trial.texts(false), TARGET);
    assert_eq!(trial.texts(true), BASE);
}

#[test]
fn v1_stage_recovery_owns_creation_attributes_before_and_after_original_parking() {
    for phase in ["after_intent", "parked"] {
        let trial = Trial::new();
        set_fixture_path_creation(&trial.candidate().join(PATHS[0]), [30_000_000, 86420]);
        set_fixture_path_creation(&trial.candidate().join(PATHS[1]), [30_000_000, 86421]);
        crash(&trial, phase);
        let (encoded, saved) = saved_journal(&trial);
        let (binding, batch) = trial.persisted();
        for name in [PATHS[0], PATHS[1]] {
            assert_ne!(
                saved.files[name].original.created,
                saved.files[name].target.created
            );
        }
        // A same-value fixture write verifies the actual reopened stage handle
        // has WRITE_ATTRIBUTES even on filesystems that do not perform tunneling.
        // It does not change the journal identity or simulate a trusted permit.
        let (pinned, plan) = PinnedCandidate::reopen_journal(
            &trial.candidate(),
            &trial.source(),
            PATHS,
            &saved,
            &batch,
        )
        .unwrap();
        for staged in &plan.staged {
            let target = staged.pin.as_ref().unwrap();
            let expected = saved.files[&staged.name].target;
            assert_eq!(inspect(&target.handle, false).unwrap(), expected, "{phase}");
            set_fixture_creation(&target.handle, expected.created);
            assert_eq!(inspect(&target.handle, false).unwrap(), expected, "{phase}");
        }
        drop(plan);
        drop(pinned);
        let ledger = trial.ledger();
        let permit = fresh_recovery(&trial, &ledger, &binding, &batch);
        let lease = RuntimeLeaseGuard::acquire(&trial.candidate(), &session(&binding), 30).unwrap();
        let recovered = PinnedCandidate::recover(
            &ledger,
            &trial.candidate(),
            &trial.source(),
            PATHS,
            permit,
            &batch,
            |authority| valid_lease(lease.lease_id(), &trial, authority),
        )
        .unwrap();
        for (name, file) in &saved.files {
            assert_eq!(
                inspect(&recovered.files[name].handle, false).unwrap(),
                file.target,
                "{phase}"
            );
        }
        assert_eq!(
            ledger.sparse_application_journal(&binding, &batch).unwrap(),
            Some(encoded)
        );
        assert!(matches!(
            ledger.sparse_application_state(&binding, &batch).unwrap(),
            SparseApplicationState::Completed(_)
        ));
        drop(recovered);
        assert_eq!(trial.texts(false), TARGET, "{phase}");
        assert_eq!(trial.texts(true), BASE, "{phase}");
    }
}
