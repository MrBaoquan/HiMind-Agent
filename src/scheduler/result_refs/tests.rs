use super::*;
use rusqlite::params;
use std::fs;
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("himind-result-refs-{}", rand::random::<u128>()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("occurrences.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE scheduled_mission (
                id TEXT PRIMARY KEY, schedule_id TEXT NOT NULL, mission_id TEXT NOT NULL,
                status TEXT NOT NULL, frozen_target TEXT NOT NULL, result_json TEXT NOT NULL);
             CREATE TRIGGER no_resolver_update BEFORE UPDATE ON scheduled_mission BEGIN
                SELECT RAISE(ABORT, 'resolver must not update'); END;
             CREATE TRIGGER no_resolver_delete BEFORE DELETE ON scheduled_mission BEGIN
                SELECT RAISE(ABORT, 'resolver must not delete'); END;",
            )
            .unwrap();
        Self { root, path }
    }

    fn insert(&self, status: &str, result: Value) {
        self.insert_record(status, result, None);
    }

    fn insert_with_permission(&self, status: &str, result: Value, permission: &str) {
        self.insert_record(status, result, Some(permission));
    }

    fn insert_record(&self, status: &str, result: Value, permission: Option<&str>) {
        let connection = Connection::open(&self.path).unwrap();
        let mut target = json!({"workspace_id":"workspace","workspace_root":"Z:/private",
            "input":{"project_id":"project","objective":"do not disclose"}});
        if let Some(permission) = permission {
            target["input"]["execution_mode"] = json!("native_tools");
            target["input"]["permission_mode"] = json!(permission);
        }
        connection
            .execute(
                "INSERT INTO scheduled_mission VALUES (?1,'schedule','mission',?2,?3,?4)",
                params!["occurrence", status, target.to_string(), result.to_string()],
            )
            .unwrap();
    }

    fn resolve(&self, project: &str, mission: &str, occurrence: &str) -> Value {
        resolve_at(
            &self.path,
            &request(&json!({
                "project_id":project,"mission_id":mission,"occurrence_id":occurrence
            }))
            .unwrap(),
        )
        .unwrap()
    }

    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let mut files = fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        files.sort_by(|left, right| left.0.cmp(&right.0));
        files
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

pub(in crate::scheduler) fn result() -> Value {
    let plan = "a".repeat(64);
    let sha = "b".repeat(64);
    let diff = json!({
        "schema_version":"scheduled_mission_diff.v1","artifact_type":"git_patch",
        "artifact_id":format!("scheduled-diff-{sha}"),"sha256":sha,"size_bytes":17,
        "occurrence_id":"occurrence","mission_id":"mission","plan_sha256":plan,
        "checkpoint_id":"devcp_fixture","tree_digest":"d".repeat(40),
        "baseline_head":"e".repeat(40),"workspace_receipt_sha256":"f".repeat(64),
        "uri":"Z:/private/secret.patch","changed_paths":["private.txt"]
    });
    json!({
        "terminal_notification":{"state":"pending","status":"candidate_ready"},
        "scheduled_result":{
            "schema_version":"scheduled_mission_result.v1","mission_status":"completed",
            "occurrence_id":"occurrence","mission_id":"mission","plan_sha256":plan,
            "checks":[{"task_id":"task","verified_by_task_id":"repair",
                "verification_run_id":"verify","verification_passed":true,
                "evidence_refs":["Z:/private/test-secret.log"],"required_checks":["secret-argument"]}],
            "checkpoint":{"schema_version":"development_checkpoint.v1",
                "project_id":"project","target_id":"workspace","checkpoint_id":"devcp_fixture",
                "tree_digest":"d".repeat(40),"commit_sha":"e".repeat(40),
                "workspace_root":"Z:/private","created_by":{"client":"scheduler","session_id":"mission"},
                "artifacts":[diff]},
            "artifacts":[{"artifact_id":"development-checkpoint","artifact_type":"development_checkpoint",
                "sha256":"c".repeat(64),"size_bytes":44,"uri":"Z:/private/checkpoint.json"},diff,
                {"artifact_type":"untrusted","uri":"Z:/private/unknown"}],
            "evidence_refs":["Z:/private/not-a-public-link"]
        }
    })
}

pub(in crate::scheduler) fn read_only_result() -> Value {
    json!({"scheduled_result":{
        "schema_version":READ_ONLY_RESULT_SCHEMA,"mission_status":"completed",
        "occurrence_id":"occurrence","mission_id":"mission","project_id":"project",
        "workspace_id":"workspace","plan_sha256":"a".repeat(64),
        "checks":[{"task_id":"inspect","implementation_run_id":"inspect-run",
            "verified_by_task_id":"inspect","verification_run_id":"verify-run",
            "verification_passed":true,"evidence_refs":["Z:/private/check.log"]}]
    }})
}

#[test]
fn read_only_result_refs_require_exact_scope_and_distinct_review_evidence() {
    let fixture = Fixture::new();
    let valid = read_only_result();
    fixture.insert_with_permission("completed", valid.clone(), "read_only");
    let before = fixture.files();
    let read = fixture.resolve("project", "mission", "occurrence");
    assert_eq!(read["result_state"], "available");
    assert_eq!(read["references"]["kind"], "read_only_check");
    assert_eq!(
        read["references"]["checks"][0]["verification_run_id"],
        "verify-run"
    );
    assert!(read["references"]["checkpoint"].is_null());
    assert_eq!(read["references"]["artifacts"], json!([]));
    assert!(!read.to_string().contains("Z:/private"));
    assert_eq!(fixture.files(), before);

    let mut wrong_workspace = valid.clone();
    wrong_workspace["scheduled_result"]["workspace_id"] = json!("another-workspace");
    let mut same_run = valid.clone();
    same_run["scheduled_result"]["checks"][0]["verification_run_id"] = json!("inspect-run");
    let mut fake_artifacts = valid.clone();
    fake_artifacts["scheduled_result"]["artifacts"] = json!([]);
    for (publication, permission) in [
        (wrong_workspace, "read_only"),
        (same_run, "read_only"),
        (fake_artifacts, "read_only"),
        (valid, "workspace_write"),
        (result(), "read_only"),
    ] {
        let rejected = Fixture::new();
        rejected.insert_with_permission("completed", publication, permission);
        let read = rejected.resolve("project", "mission", "occurrence");
        assert_eq!(read["result_state"], "unavailable");
        assert_eq!(read["reason_code"], "invalid_result_identity");
    }
}

#[test]
fn committed_result_refs_are_bounded_and_do_not_open_or_modify_any_file() {
    let fixture = Fixture::new();
    fixture.insert("running", result()); // Publication is committed before projection.
    let before = fixture.files();
    let first = fixture.resolve("project", "mission", "occurrence");
    assert_eq!(first["result_state"], "available");
    assert_eq!(first["occurrence_status"], "running");
    assert_eq!(first["artifact_content_validation"], "not_opened");
    assert_eq!(first["workspace_id"], "workspace");
    assert_eq!(
        first["references"]["workspace_receipt_validation"],
        "recorded_digest_only"
    );
    assert_eq!(first["references"]["checkpoint"]["target_id"], "workspace");
    assert_eq!(
        first["references"]["checkpoint"]["baseline_head"],
        "e".repeat(40)
    );
    assert_eq!(
        first["references"]["workspace_receipt_sha256"],
        "f".repeat(64)
    );
    assert_eq!(
        first["references"]["checks"][0]["verification_run_id"],
        "verify"
    );
    assert_eq!(
        first["references"]["artifacts"].as_array().unwrap().len(),
        2
    );
    assert_eq!(first, fixture.resolve("project", "mission", "occurrence"));
    assert_eq!(before, fixture.files());
    let serialized = first.to_string();
    for secret in [
        "Z:/",
        "uri",
        "secret",
        "evidence_refs",
        "changed_paths",
        "workspace_root",
    ] {
        assert!(
            !serialized.contains(secret),
            "leaked {secret}: {serialized}"
        );
    }
}

#[test]
fn missing_publication_stays_pending_without_recovery_or_notification_writes() {
    let fixture = Fixture::new();
    fixture.insert(
        "completed",
        json!({
            "completion_publication":{"state":"pending"},
            "terminal_notification":{"state":"pending","status":"candidate_ready"}
        }),
    );
    let before = fixture.files();
    let first = fixture.resolve("project", "mission", "occurrence");
    assert_eq!(first["result_state"], "publication_pending");
    assert_eq!(first["reason_code"], "not_published");
    assert!(first.get("references").is_none());
    assert_eq!(first, fixture.resolve("project", "mission", "occurrence"));
    assert_eq!(before, fixture.files());
}

#[test]
fn wrong_project_mission_and_occurrence_share_the_not_found_shape() {
    let fixture = Fixture::new();
    fixture.insert("completed", result());
    let before = fixture.files();
    for (project, mission, occurrence) in [
        ("other", "mission", "occurrence"),
        ("project", "other", "occurrence"),
        ("project", "mission", "other"),
    ] {
        assert_eq!(
            fixture.resolve(project, mission, occurrence),
            unavailable("result_not_found")
        );
    }
    assert_eq!(before, fixture.files());
}

#[test]
fn missing_database_never_creates_parent_or_store() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("absent").join("occurrences.sqlite3");
    let before = fixture.files();
    let req = request(
        &json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence"}),
    )
    .unwrap();
    assert_eq!(
        resolve_at(&missing, &req).unwrap(),
        unavailable("store_unavailable")
    );
    assert!(!missing.parent().unwrap().exists());
    assert_eq!(before, fixture.files());
}

#[test]
fn legacy_database_is_not_migrated() {
    let fixture = Fixture::new();
    let legacy = fixture.root.join("legacy.sqlite3");
    Connection::open(&legacy)
        .unwrap()
        .execute_batch("CREATE TABLE scheduled_mission (id TEXT PRIMARY KEY, mission_id TEXT);")
        .unwrap();
    let before = fixture.files();
    let req = request(
        &json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence"}),
    )
    .unwrap();
    assert_eq!(
        resolve_at(&legacy, &req).unwrap(),
        unavailable("store_unavailable")
    );
    assert_eq!(before, fixture.files());
    let connection =
        Connection::open_with_flags(&legacy, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let fields: i64 = connection
        .query_row(
            "SELECT count(*) FROM pragma_table_info('scheduled_mission')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(fields, 2);
}

#[test]
fn result_checkpoint_and_diff_identity_mismatches_are_not_exported() {
    for pointer in [
        "/scheduled_result/mission_id",
        "/scheduled_result/occurrence_id",
        "/scheduled_result/checkpoint/project_id",
        "/scheduled_result/checkpoint/target_id",
        "/scheduled_result/checkpoint/commit_sha",
        "/scheduled_result/checkpoint/created_by/session_id",
        "/scheduled_result/artifacts/1/mission_id",
        "/scheduled_result/artifacts/1/occurrence_id",
        "/scheduled_result/artifacts/1/checkpoint_id",
        "/scheduled_result/artifacts/1/plan_sha256",
        "/scheduled_result/artifacts/1/tree_digest",
    ] {
        let fixture = Fixture::new();
        let mut value = result();
        *value.pointer_mut(pointer).unwrap() = json!("other");
        fixture.insert("completed", value);
        let before = fixture.files();
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(
            output["reason_code"], "invalid_result_identity",
            "{pointer}"
        );
        assert!(output.get("references").is_none());
        assert_eq!(before, fixture.files());
    }
}

#[test]
fn failed_or_unreviewed_evidence_is_not_promoted_to_success() {
    for pointer in [
        "/scheduled_result/checks/0/verification_passed",
        "/scheduled_result/checks/0/verification_run_id",
    ] {
        let fixture = Fixture::new();
        let mut value = result();
        *value.pointer_mut(pointer).unwrap() = Value::Null;
        fixture.insert("completed", value);
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(output["reason_code"], "invalid_result_identity");
        assert!(output.get("references").is_none());
    }
    let fixture = Fixture::new();
    fixture.insert("failed", json!({}));
    assert_eq!(
        fixture.resolve("project", "mission", "occurrence")["reason_code"],
        "terminal_without_published_result"
    );
}

#[test]
fn candidate_schema_remains_distinct_from_verified_mission_results() {
    let fixture = Fixture::new();
    fixture.insert(
        "completed",
        json!({"scheduled_result":{
            "schema_version":"scheduled_candidate_result.v1","project_scripts_executed":false
        }}),
    );
    let output = fixture.resolve("project", "mission", "occurrence");
    assert_eq!(output["reason_code"], "unsupported_result_schema");
    assert!(output.get("references").is_none());
}

#[test]
fn oversized_or_unstructured_stored_json_is_rejected_without_mutation() {
    for value in [json!("x".repeat(MAX_JSON_BYTES as usize)), json!([])] {
        let fixture = Fixture::new();
        fixture.insert("completed", value);
        let before = fixture.files();
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(output, unavailable("invalid_record"));
        assert_eq!(before, fixture.files());
    }
}

#[test]
fn exact_request_schema_rejects_path_or_extra_authorization_arguments() {
    for value in [
        json!({"project_id":"project","mission_id":"mission","occurrence_id":"../other"}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence","uri":"Z:/secret"}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence","grant":true}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":" occurrence"}),
        json!({"project_id":"project","mission_id":"mission"}),
    ] {
        assert!(request(&value).is_err());
    }
    // The Gateway's deterministic schema subset treats unrecognised patterns
    // as advisory. The handler above remains authoritative for ID characters;
    // the shared validator enforces shape, types and field bounds.
    for value in [
        json!({"project_id":"project","mission_id":"mission"}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence","uri":"Z:/secret"}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":null}),
        json!({"project_id":"project","mission_id":"mission","occurrence_id":"x".repeat(257)}),
    ] {
        assert!(
            crate::capability::service::validate_capability_input_schema(&input_schema(), &value)
                .is_err()
        );
    }
}

// Keep the nested checkpoint and top-level artifact copies coherent. Mutating
// only one copy would be rejected by their existing equality check, and would
// not exercise the new baseline/receipt constraints.
fn set_both_diff_copies(value: &mut Value, key: &str, replacement: Option<Value>) {
    for pointer in [
        "/scheduled_result/artifacts/1",
        "/scheduled_result/checkpoint/artifacts/0",
    ] {
        let artifact = value.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
        if let Some(replacement) = replacement.as_ref() {
            artifact.insert(key.to_owned(), replacement.clone());
        } else {
            artifact.remove(key);
        }
    }
}

#[test]
fn frozen_workspace_and_checkpoint_baseline_must_match_even_with_coherent_diff_copies() {
    let mut variants = Vec::new();
    let mut wrong_workspace = result();
    wrong_workspace["scheduled_result"]["checkpoint"]["target_id"] = json!("other-workspace");
    variants.push(("wrong frozen workspace", wrong_workspace));
    let mut missing_workspace = result();
    missing_workspace["scheduled_result"]["checkpoint"]
        .as_object_mut()
        .unwrap()
        .remove("target_id");
    variants.push(("missing frozen workspace", missing_workspace));
    let mut wrong_baseline = result();
    set_both_diff_copies(
        &mut wrong_baseline,
        "baseline_head",
        Some(json!("9".repeat(40))),
    );
    variants.push(("different valid baseline in both copies", wrong_baseline));
    let mut missing_baseline = result();
    set_both_diff_copies(&mut missing_baseline, "baseline_head", None);
    variants.push(("missing baseline in both copies", missing_baseline));
    let mut wrong_checkpoint_commit = result();
    wrong_checkpoint_commit["scheduled_result"]["checkpoint"]["commit_sha"] = json!("8".repeat(40));
    variants.push((
        "different valid checkpoint baseline",
        wrong_checkpoint_commit,
    ));
    for (label, value) in variants {
        let fixture = Fixture::new();
        fixture.insert("completed", value);
        let before = fixture.files();
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(output["reason_code"], "invalid_result_identity", "{label}");
        assert!(output.get("references").is_none(), "{label}");
        assert_eq!(before, fixture.files(), "{label}");
    }
}

#[test]
fn frozen_diff_requires_a_recorded_receipt_digest_without_claiming_receipt_authentication() {
    for replacement in [None, Some(Value::Null), Some(json!("not-a-digest"))] {
        let fixture = Fixture::new();
        let mut value = result();
        set_both_diff_copies(&mut value, "workspace_receipt_sha256", replacement);
        fixture.insert("completed", value);
        let before = fixture.files();
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(output["reason_code"], "invalid_result_identity");
        assert!(output.get("references").is_none());
        assert_eq!(before, fixture.files());
    }
}

#[test]
fn arbitrary_identifiers_are_not_exported_as_git_tree_or_commit_hashes() {
    for invalid in ["tree", &"a".repeat(39), &"g".repeat(40), &"b".repeat(64)] {
        let fixture = Fixture::new();
        let mut value = result();
        value["scheduled_result"]["checkpoint"]["tree_digest"] = json!(invalid);
        set_both_diff_copies(&mut value, "tree_digest", Some(json!(invalid)));
        fixture.insert("completed", value);
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(
            output["reason_code"], "invalid_result_identity",
            "{invalid}"
        );
        assert!(output.get("references").is_none());
    }
}

#[test]
fn published_success_is_not_exported_over_a_conflicting_terminal_status() {
    for status in ["failed", "canceled", "missed"] {
        let fixture = Fixture::new();
        fixture.insert(status, result());
        let before = fixture.files();
        let output = fixture.resolve("project", "mission", "occurrence");
        assert_eq!(output["result_state"], "unavailable", "{status}");
        assert_eq!(
            output["reason_code"], "conflicting_terminal_status",
            "{status}"
        );
        assert!(output.get("references").is_none(), "{status}");
        assert_eq!(before, fixture.files(), "{status}");
    }
}

fn preparation_fixture() -> (
    Request,
    super::super::authorization::Binding,
    super::super::candidate::CandidateReceipt,
) {
    let receipt: super::super::candidate::CandidateReceipt = serde_json::from_value(json!({
        "schema_version":"scheduled_candidate.v1","occurrence_id":"occurrence",
        "source_root":"C:/source","source_head":"b".repeat(40),"files":[],
        "source_manifest_sha256":crate::mission::schedule_authorization::sha256(&Vec::<Value>::new()).unwrap(),
        "candidate_root":"E:/host/candidate","baseline_head":"c".repeat(40),
        "git_config_sha256":"d".repeat(64),"excluded":[]
    })).unwrap();
    let binding = serde_json::from_value(json!({
        "occurrence_id":"occurrence","schedule_id":"schedule",
        "authorization":{"id":"grant","revision":1,"policy_sha256":"a".repeat(64)},
        "candidate_root":receipt.candidate_root,"source_manifest_sha256":receipt.source_manifest_sha256,
        "mission_id":"mission","plan_sha256":"e".repeat(64),"phase":"running","error":""
    })).unwrap();
    (
        Request {
            project_id: "project".into(),
            mission_id: "mission".into(),
            occurrence_id: "occurrence".into(),
        },
        binding,
        receipt,
    )
}

fn preparation_identity() -> PreparationIdentity<'static> {
    PreparationIdentity {
        project_id: "project",
        workspace_id: "workspace",
        schedule_id: "schedule",
        source_root: "C:/source",
    }
}

#[test]
fn scheduled_preparation_projects_the_exact_recorded_receipt_not_execution_authority() {
    let (request, binding, receipt) = preparation_fixture();
    let output = workspace_preparation_projection(
        &request,
        "E:/host/candidate",
        &binding,
        &receipt,
        preparation_identity(),
    )
    .unwrap();
    assert_eq!(
        output["schema_version"],
        "scheduled_workspace_preparation_review.v1"
    );
    assert_eq!(output["provenance"], "validated_host_snapshot");
    assert_eq!(output["mission_id"], "mission");
    assert_eq!(output["occurrence_id"], "occurrence");
    assert_eq!(output["project_id"], "project");
    assert_eq!(output["workspace_id"], "workspace");
    assert_eq!(
        output["receipt_sha256"],
        crate::mission::schedule_authorization::sha256(&receipt).unwrap()
    );
    assert_eq!(
        output["source_manifest_sha256"],
        receipt.source_manifest_sha256
    );
    for key in [
        "authorization",
        "execution_authorized",
        "result_state",
        "verification_passed",
        "native_stop_proven",
    ] {
        assert!(
            output.get(key).is_none(),
            "preparation must not project {key}"
        );
    }
}

#[test]
fn scheduled_preparation_rejects_every_mismatched_binding_and_receipt_identity() {
    for change in [
        "mission",
        "occurrence",
        "schedule",
        "binding_root",
        "schema",
        "receipt_occurrence",
        "receipt_root",
        "source",
        "manifest",
        "file_list",
    ] {
        let (request, mut binding, mut receipt) = preparation_fixture();
        match change {
            "mission" => binding.mission_id = "other".into(),
            "occurrence" => binding.occurrence_id = "other".into(),
            "schedule" => binding.schedule_id = "other".into(),
            "binding_root" => binding.candidate_root = "E:/other".into(),
            "schema" => receipt.schema_version = "future.v2".into(),
            "receipt_occurrence" => receipt.occurrence_id = "other".into(),
            "receipt_root" => receipt.candidate_root = "E:/other".into(),
            "source" => receipt.source_root = "C:/other".into(),
            "manifest" => receipt.source_manifest_sha256 = "f".repeat(64),
            "file_list" => receipt.files.push(super::super::candidate::SourceFile {
                path: "unexpected".into(),
                sha256: None,
                bytes: 0,
            }),
            _ => unreachable!(),
        }
        assert!(
            workspace_preparation_projection(
                &request,
                "E:/host/candidate",
                &binding,
                &receipt,
                preparation_identity()
            )
            .is_err(),
            "{change}"
        );
    }
}

#[test]
fn scheduled_preparation_rejects_changed_open_workspace_and_frozen_target() {
    let (request, binding, receipt) = preparation_fixture();
    assert!(workspace_preparation_projection(
        &request,
        "E:/other",
        &binding,
        &receipt,
        preparation_identity()
    )
    .is_err());
    for target in [
        PreparationIdentity {
            project_id: "other",
            ..preparation_identity()
        },
        PreparationIdentity {
            workspace_id: "",
            ..preparation_identity()
        },
        PreparationIdentity {
            schedule_id: "other",
            ..preparation_identity()
        },
        PreparationIdentity {
            source_root: "C:/other",
            ..preparation_identity()
        },
    ] {
        assert!(workspace_preparation_projection(
            &request,
            "E:/host/candidate",
            &binding,
            &receipt,
            target
        )
        .is_err());
    }
}

#[test]
fn scheduled_preparation_never_calls_source_and_candidate_the_same_directory() {
    let (request, binding, mut receipt) = preparation_fixture();
    receipt.source_root = receipt.candidate_root.clone();
    let target = PreparationIdentity {
        source_root: "E:/host/candidate",
        ..preparation_identity()
    };
    assert!(workspace_preparation_projection(
        &request,
        "E:/host/candidate",
        &binding,
        &receipt,
        target
    )
    .is_err());
}

#[test]
fn scheduled_preparation_keeps_historical_binding_phase_without_interpreting_a_grant() {
    for phase in [
        "running",
        "waiting",
        "failed",
        "canceled",
        "candidate_ready",
    ] {
        let (request, mut binding, receipt) = preparation_fixture();
        binding.phase = phase.into();
        assert!(
            workspace_preparation_projection(
                &request,
                "E:/host/candidate",
                &binding,
                &receipt,
                preparation_identity()
            )
            .is_ok(),
            "{phase}"
        );
    }
}

#[test]
fn scheduled_preparation_real_snapshot_allows_worktree_edits_but_rejects_frozen_copy_tampering() {
    let root = std::env::temp_dir().join(format!(
        "himind-preparation-review-{}",
        rand::random::<u128>()
    ));
    let source = root.join("source");
    let storage = root.join("host");
    fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git")
            .args([
                "-c",
                "core.hooksPath=",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .arg("-C")
            .arg(&source)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    git(&["init", "--quiet"]);
    fs::write(source.join("file.txt"), "original\n").unwrap();
    git(&["add", "file.txt"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@local",
        "commit",
        "--quiet",
        "-m",
        "fixture",
    ]);
    let receipt = super::super::candidate::prepare(&source, &storage, "review-occurrence").unwrap();
    super::super::candidate::validate_prepared_snapshot(&receipt, &storage).unwrap();
    let candidate = Path::new(&receipt.candidate_root);
    fs::write(candidate.join("file.txt"), "candidate edit\n").unwrap();
    super::super::candidate::validate_prepared_snapshot(&receipt, &storage).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("file.txt")).unwrap(),
        "original\n"
    );
    let frozen = candidate.parent().unwrap().join("baseline-source/file.txt");
    fs::write(frozen, "tampered\n").unwrap();
    assert!(super::super::candidate::validate_prepared_snapshot(&receipt, &storage).is_err());
    fs::remove_dir_all(root).unwrap();
}
