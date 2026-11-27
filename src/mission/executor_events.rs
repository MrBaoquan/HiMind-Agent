//! Passive event reads, bound to an existing Mission and its exact LocalRun.
//! A cursor never grants execution, migration, recovery or access to a path.
use crate::agent_core_contracts::LocalRun;
use serde::Deserialize;
use serde_json::{json, Value};
use std::error::Error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    mission_id: String,
    run_id: String,
    #[serde(default)]
    after_sequence: u64,
    #[serde(default = "page_limit")]
    limit: usize,
}
fn page_limit() -> usize {
    100
}

pub(crate) fn input_schema() -> Value {
    json!({"type":"object","properties":{
        "mission_id":{"type":"string","minLength":1,"maxLength":160},
        "run_id":{"type":"string","minLength":1,"maxLength":512},
        "after_sequence":{"type":"integer","minimum":0},
        "limit":{"type":"integer","minimum":1,"maximum":500}
    },"required":["mission_id","run_id"],"additionalProperties":false})
}

fn bound_identity(mission: &super::MissionView, run: &LocalRun) -> Result<String, Box<dyn Error>> {
    if mission.workspace.execution_mode != "native_tools"
        || !run.is_mission_workflow()
        || run.source == crate::agent_core_contracts::InteractionSource::Channel
        || super::native_runtime::Provider::from_id(&run.runtime_provider).is_none()
        || !crate::workspace_registry::paths_equal(&run.workspace_ref, &mission.workspace.root)
    {
        return Err(
            "native events require the original native Mission workspace and executor".into(),
        );
    }
    let task = mission
        .tasks
        .iter()
        .find(|task| task.attempt_run_id == run.run_id || task.verification_run_id == run.run_id)
        .ok_or("run is not bound to this Mission")?;
    let review = task.verification_run_id == run.run_id;
    if run.runtime_provider != crate::runtime::PROVIDER_CODEX {
        let expected = if review {
            let mut roles = mission
                .assignment
                .as_ref()
                .ok_or("native ACP review assignment missing")?
                .roles
                .iter()
                .filter(|role| role.role_id == "reviewer");
            let role = roles.next().ok_or("native ACP reviewer missing")?;
            if roles.next().is_some() {
                return Err("native ACP reviewer is ambiguous".into());
            }
            role.executor.as_str()
        } else {
            task.spec.execution.executor.as_str()
        };
        if expected != run.runtime_provider {
            return Err("native ACP executor differs from the original Mission".into());
        }
    }
    let step_id = if review {
        "VERIFY"
    } else {
        task.spec.id.as_str()
    };
    let workflow_id = if review {
        format!("com.himind.mission.verify.{}", mission.mission_id)
    } else {
        format!("com.himind.mission.{}", mission.mission_id)
    };
    if run
        .execution_plan
        .as_ref()
        .map(|plan| plan.workflow_id.as_str())
        != Some(workflow_id.as_str())
    {
        return Err("run workflow does not match the original Mission".into());
    }
    let step = run
        .steps
        .iter()
        .find(|step| step.step_id == step_id && step.attempt > 0)
        .ok_or("run has no observed executor attempt")?;
    if step.runtime_provider != run.runtime_provider {
        return Err("native events are unavailable for this executor".into());
    }
    Ok(format!("{}:{}:{}", run.run_id, step.step_id, step.attempt))
}

pub(crate) fn read(input: &Value) -> Result<Value, Box<dyn Error>> {
    let request: Request = serde_json::from_value(input.clone())?;
    super::require_id("mission_id", &request.mission_id)?;
    if request.run_id.is_empty()
        || request.run_id.len() > 512
        || !(1..=500).contains(&request.limit)
    {
        return Err("invalid native event request".into());
    }
    let home = crate::store::paths::agent_home();
    let mission = super::MissionStore::new(home.join("mission-runs.sqlite3"))
        .get_existing_snapshot(&request.mission_id)?;
    let run = crate::store::local_runs::LocalRunLedger::new(
        home.join(crate::store::local_runs::LOCAL_RUN_DB_FILE),
    )
    .get_existing_run_snapshot(&request.run_id)?
    .ok_or("run not found")?;
    read_bound(&mission, &run, &home, &request)
}

fn read_bound(
    mission: &super::MissionView,
    run: &LocalRun,
    home: &std::path::Path,
    request: &Request,
) -> Result<Value, Box<dyn Error>> {
    let identity = bound_identity(mission, run)?;
    let page = if run.runtime_provider == crate::runtime::PROVIDER_CODEX {
        crate::runtime::codex_native_events::read_after(
            &crate::runtime::codex_usage::default_root(),
            &identity,
            request.after_sequence,
            request.limit,
        )?
    } else {
        crate::runtime::codex_native_events::read_after_acp(
            &home,
            &identity,
            &run.runtime_provider,
            request.after_sequence,
            request.limit,
        )?
    };
    Ok(
        json!({"schema_version":"mission_executor_events.v1", "mission_id":mission.mission_id,
        "run_id":run.run_id,"executor_identity":identity,"page":page,"observation_only":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn acp_passive_paging_requires_original_mission_executor_and_review_assignment() {
        use crate::runtime::codex_native_events::{ContentDigest, EventKind, Journal, Observation};
        crate::mission::draft_workspace::with_native_codex_dispatch_fixture(|_, original, _, _| {
            // Synthetic bound snapshots exercise the same passive page reader.
            // This is not ACP Mission admission or a native model execution.
            let root =
                std::env::temp_dir().join(format!("mission-acp-page-{}", rand::random::<u64>()));
            for provider in ["acp.opencode", "acp.claude", "acp.deepseek-harness"] {
                let mut mission = original.clone();
                mission.tasks.truncate(1);
                let task = &mut mission.tasks[0];
                let step_id = task.spec.id.clone();
                task.spec.execution.executor = provider.into();
                task.attempt_run_id = "workflow_run_acp-impl".into();
                task.verification_run_id = "workflow_run_acp-review".into();
                let mut run: LocalRun = serde_json::from_value(json!({
                    "schema_version":"local_run.v1", "run_id":task.attempt_run_id,
                    "interaction_id":"fixture-interaction", "source":"workflow", "transport":"local", "status":"running",
                    "runtime_provider":provider, "workspace_ref":mission.workspace.root,
                    "created_at":"fixture", "updated_at":"fixture",
                    "execution_plan":{"workflow_id":format!("com.himind.mission.{}",mission.mission_id),
                        "execution_policy":"strict", "entrypoint":"", "exitpoint":"", "entry_step_id":step_id,
                        "exit_step_id":step_id, "active_step_ids":[step_id], "plan_digest":"fixture"},
                    "steps":[{"step_id":step_id,"title":"fixture","status":"running","capability_id":"fixture",
                        "runtime_provider":provider,"attempt":1,"started_at":"fixture","finished_at":"","error":""}]
                })).unwrap();
                let request = Request {
                    mission_id: mission.mission_id.clone(),
                    run_id: run.run_id.clone(),
                    after_sequence: 0,
                    limit: 1,
                };
                let identity = bound_identity(&mission, &run).unwrap();
                let mut journal = Journal::begin_acp(&root, &identity, provider).unwrap();
                journal
                    .append(Observation {
                        event_kind: EventKind::SessionStarted,
                        item_kind: None,
                        status: None,
                        native_thread_id: Some("fixture-session".into()),
                        native_turn_id: None,
                        native_item_id: None,
                        exit_code: None,
                        command: None,
                        record: ContentDigest::of(b"synthetic"),
                    })
                    .unwrap();
                let before =
                    std::fs::read(journal.summary()["journal_path"].as_str().unwrap()).unwrap();
                let page = read_bound(&mission, &run, &root, &request).unwrap();
                assert_eq!(page["page"]["schema_version"], "acp_native_events.v1");
                assert_eq!(page["page"]["runtime_provider"], provider);
                assert_eq!(page["executor_identity"], identity);
                assert_eq!(page["observation_only"], true);
                assert_eq!(page["page"]["events"].as_array().unwrap().len(), 1);
                let tail = read_bound(
                    &mission,
                    &run,
                    &root,
                    &Request {
                        after_sequence: 1,
                        ..request
                    },
                )
                .unwrap();
                assert!(tail["page"]["events"].as_array().unwrap().is_empty());
                assert_eq!(
                    std::fs::read(journal.summary()["journal_path"].as_str().unwrap()).unwrap(),
                    before
                );
                let mut wrong = mission.clone();
                wrong.workspace.execution_mode.clear();
                assert!(bound_identity(&wrong, &run).is_err());
                let mut wrong = mission.clone();
                wrong.workspace.root.push_str("-foreign");
                assert!(bound_identity(&wrong, &run).is_err());
                let mut wrong = mission.clone();
                wrong.tasks[0].attempt_run_id.push_str("-foreign");
                assert!(bound_identity(&wrong, &run).is_err());
                let mut wrong = mission.clone();
                wrong.tasks[0].spec.execution.executor = "personal.codex".into();
                assert!(bound_identity(&wrong, &run).is_err());
                let mut wrong = run.clone();
                wrong.steps[0].runtime_provider = "personal.codex".into();
                assert!(bound_identity(&mission, &wrong).is_err());
                let mut wrong = run.clone();
                wrong.steps[0].attempt = 0;
                assert!(bound_identity(&mission, &wrong).is_err());
                let mut wrong = run.clone();
                wrong.source = crate::agent_core_contracts::InteractionSource::Channel;
                assert!(bound_identity(&mission, &wrong).is_err());
                let mut wrong = run.clone();
                wrong
                    .execution_plan
                    .as_mut()
                    .unwrap()
                    .workflow_id
                    .push_str("-foreign");
                assert!(bound_identity(&mission, &wrong).is_err());
                run.run_id = mission.tasks[0].verification_run_id.clone();
                run.steps[0].step_id = "VERIFY".into();
                run.execution_plan.as_mut().unwrap().workflow_id =
                    format!("com.himind.mission.verify.{}", mission.mission_id);
                mission.assignment = None;
                assert!(bound_identity(&mission, &run).is_err());
                let reviewer = crate::mission::MissionRoleAssignment {
                    runtime_instance_id: None,
                    expert: None,
                    expert_selection: None,
                    role_id: "reviewer".into(),
                    label: String::new(),
                    executor: provider.into(),
                    service_id: String::new(),
                    model: String::new(),
                };
                mission.assignment = Some(crate::mission::MissionAssignment {
                    roles: vec![reviewer.clone()],
                    task_roles: vec![],
                    applied_by: "fixture".into(),
                    applied_at: "fixture".into(),
                    recommended: false,
                });
                assert_eq!(
                    bound_identity(&mission, &run).unwrap(),
                    "workflow_run_acp-review:VERIFY:1"
                );
                mission.assignment.as_mut().unwrap().roles[0].executor = "personal.codex".into();
                assert!(bound_identity(&mission, &run).is_err());
                mission.assignment.as_mut().unwrap().roles = vec![reviewer.clone(), reviewer];
                assert!(bound_identity(&mission, &run).is_err());
                drop(journal);
            }
            std::fs::remove_dir_all(root).unwrap();
        });
    }
    #[test]
    fn event_request_rejects_paths_and_recovery_authority() {
        for field in ["path", "journal_path", "workspace", "resume", "retry"] {
            let mut input = json!({"mission_id":"mission-test","run_id":"run-test"});
            input[field] = json!("untrusted");
            assert!(serde_json::from_value::<Request>(input).is_err());
        }
    }
    #[test]
    fn passive_read_never_creates_a_missing_profile() {
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("missing-native-events-{}", rand::random::<u64>()));
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let result = read(&json!({"mission_id":"mission-test","run_id":"run-test"}));
        if let Some(previous) = previous {
            std::env::set_var("HIMIND_AGENT_HOME", previous);
        } else {
            std::env::remove_var("HIMIND_AGENT_HOME");
        }
        assert!(result.is_err());
        assert!(!root.exists());
    }
}
