//! Host observations for a new review, never worker-reported identity or a grant.
//! Reuse the original LocalRun/binding and passive native journal reader. Saved
//! review inputs remain immutable; missing historical observations stay unknown.
use crate::agent_core_contracts::{LocalRun, RuntimeEvent, RuntimeEventType};
use crate::mission::{MissionTaskSpec, MissionView};
use crate::runtime::codex_native_events::{Event, EventKind, ItemKind};
use crate::store::local_runs::LocalRunLedger;
use serde_json::{json, Value};
use std::error::Error;

pub(super) const POLICY: &str = "输入 host_execution_evidence 来自当前宿主读取原实现 LocalRun、具体执行器绑定及原生事件账本，按原 run/step/attempt 对齐，不是实现者自报。它只证明明示的运行、进程启动和事件观测，不自动证明业务成功、权限授权、原生进程已停止或结果已发布。state=unavailable 或未记录的字段必须保留为未知；进程记录是当时宿主 OwnedTree 启动的直接子进程，不是当前存活采样或完整后代树。native_events.command_evidence 单独保留有界命令事件，避免早期命令被通用尾部预览挤掉；须核对分页、遗漏数量和完整性标记。command_digest 是原命令字节的摘要，不提供命令正文；observed_at 是宿主观测时间，不等同进程实际运行时长，不能仅凭摘要和时间证明具体命令内容或仅执行过一次。不要通过默认 MCP companion 查询替代这份宿主证据：companion可能属于另一实例，run not found 不推翻当前宿主原账本，也不授权换实例或重发。仍须独立检查全部验收标准，缺证继续 passed=false。";

const COMMAND_EVENT_LIMIT: usize = 64;

// Keep command metadata separately from the general tail preview: an early
// command must not disappear merely because later file/tool events fill it.
// This remains a bounded projection of one returned page, never raw content or
// a claim about exact command text, process lifetime, or unobserved commands.
fn command_evidence(page: &Value, observations: &[Event]) -> Value {
    let commands = observations
        .iter()
        .filter(|event| {
            event.observation.item_kind == Some(ItemKind::CommandExecution)
                && matches!(
                    event.observation.event_kind,
                    EventKind::ItemStarted | EventKind::ItemUpdated | EventKind::ItemCompleted
                )
        })
        .collect::<Vec<_>>();
    let count = commands.len();
    let half = COMMAND_EVENT_LIMIT / 2;
    let events = commands
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            count <= COMMAND_EVENT_LIMIT || *index < half || *index >= count - half
        })
        .map(|(_, event)| {
            let observation = &event.observation;
            json!({"sequence":event.sequence,"observed_at":event.observed_at,
                "event_kind":observation.event_kind,"status":observation.status,
                "native_item_id":observation.native_item_id,
                "command_digest":observation.command,"exit_code":observation.exit_code})
        })
        .collect::<Vec<_>>();
    let page_complete = page["after_sequence"] == 0 && page["has_more"] == false;
    json!({"schema_version":"native_command_observations.v1",
        "source":"original_native_event_journal","scope":"returned_page_only",
        "after_sequence":page["after_sequence"],"observed_page_end":page["next_sequence"],
        "last_sequence":page["last_sequence"],"has_more":page["has_more"],
        "observed_command_event_count":count,"included_command_event_count":events.len(),
        "omitted_command_event_count_in_page":count.saturating_sub(events.len()),
        "all_command_event_observations_included":page_complete && count <= COMMAND_EVENT_LIMIT,
        "selection":"first_32_and_last_32_command_events","event_limit":COMMAND_EVENT_LIMIT,
        "events":events,"raw_content_included":false,"exact_command_text_available":false,
        "timestamps_are":"host_observations_not_process_lifetime"})
}

pub(super) fn build(
    mission: &MissionView,
    task: &MissionTaskSpec,
    run: &LocalRun,
    events: &[RuntimeEvent],
    ledger: &LocalRunLedger,
) -> Result<Value, Box<dyn Error>> {
    if mission.workspace.execution_mode != "native_tools" {
        return Ok(Value::Null);
    }
    let owned = mission
        .tasks
        .iter()
        .any(|row| row.spec.id == task.id && row.attempt_run_id == run.run_id && row.spec == *task);
    let step = run
        .steps
        .iter()
        .find(|step| step.step_id == task.id && step.attempt > 0);
    if !owned || !run.is_mission_workflow() || step.is_none() {
        return Err(
            "review execution evidence requires the original implementation attempt".into(),
        );
    }
    let step = step.ok_or("original implementation step missing")?;
    let identity = format!("{}:{}:{}", run.run_id, step.step_id, step.attempt);
    let completed = events
        .iter()
        .filter(|event| {
            event.run_id == run.run_id
                && event.step_id == step.step_id
                && event.event_type == RuntimeEventType::ToolCompleted
                && event.payload.get("runtime_attempt").and_then(Value::as_u64)
                    == Some(u64::from(step.attempt))
        })
        .collect::<Vec<_>>();
    let completion = if completed.len() == 1 {
        completed.first().copied()
    } else {
        None
    };
    let process = completion
        .and_then(|event| {
            // `codex` is the runtime-owned, merge-protected output namespace.
            // Never fall back to model output's identity or arbitrary report files.
            event
                .payload
                .pointer("/output/codex/candidate_policy/host_process")
        })
        .filter(|value| {
            value["schema_version"] == "native_host_process.v1"
                && value["source"] == "host_owned_spawn"
                && value["executor_identity"] == identity
                && value["pid"].as_u64().is_some_and(|pid| pid > 0)
                && value["parent_pid"].as_u64().is_some_and(|pid| pid > 0)
        });
    let native = match crate::mission::executor_events::read(&json!({
        "mission_id":mission.mission_id, "run_id":run.run_id, "limit":500,
    })) {
        Ok(snapshot) if snapshot["executor_identity"] == identity => {
            let page = &snapshot["page"];
            let observations: Vec<Event> = serde_json::from_value(page["events"].clone())?;
            // No raw prompts, output or arbitrary filesystem references. Preserve
            // whole-journal summary and explicit page/preview truncation limits.
            let preview = observations
                .iter()
                .rev()
                .take(16)
                .rev()
                .cloned()
                .collect::<Vec<_>>();
            json!({"state":"observed", "source":"original_native_event_journal",
                "executor_identity":identity, "summary":page["evidence"],
                "last_sequence":page["last_sequence"], "observed_page_end":page["next_sequence"],
                "has_more":page["has_more"], "event_preview":preview,
                "command_evidence":command_evidence(page, &observations),
                "preview_truncated":observations.len() > 16 || page["has_more"] == true,
                "raw_content_included":false})
        }
        _ => json!({"state":"unavailable", "reason_code":"original_native_events_unavailable"}),
    };
    Ok(json!({
        "schema_version":"mission_host_execution_evidence.v1", "state":"observed",
        "source":"host_local_run_ledger", "authority":"observation_only",
        "mission_id":mission.mission_id, "task_id":task.id,
        "plan_sha256":mission.plan_sha256,
        "run_id":run.run_id, "local_run_id":run.run_id, "interaction_id":run.interaction_id,
        "workflow_id":run.execution_plan.as_ref().map(|plan| &plan.workflow_id),
        "workspace_ref":run.workspace_ref, "status":run.status,
        "step":step, "executor_identity":identity,
        "executor":ledger.workflow_executor_records(run).get(&step.step_id),
        "runtime_policy":completion.map(|event| json!({
            "source":"host_runtime_output", "sandbox_mode":event.payload.pointer("/output/codex/sandbox_mode"),
            "execution_profile":event.payload.pointer("/output/codex/execution_profile"),
            "model_source":event.payload.pointer("/output/codex/model_source"),
        })),
        "completion_event":completion.map(|event| json!({"event_id":event.event_id,
            "sequence":event.sequence,"occurred_at":event.occurred_at,"runtime_attempt":step.attempt})),
        "process":process.map(|observation| json!({"state":"observed","observation":observation}))
            .unwrap_or_else(|| json!({"state":"unavailable","reason_code":"host_process_not_recorded_for_original_attempt"})),
        "native_events":native,
        "grants_read_access":false, "business_completion_proven":false,
        "publication_proven":false, "automatic_retry_allowed":false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::codex_native_events::{ContentDigest, ItemStatus, Observation};

    fn event(sequence: u64, command: bool, completed: bool) -> Event {
        Event {
            sequence,
            observed_at: format!("2026-11-27T04:00:{:02}+00:00", sequence % 60),
            observation: Observation {
                event_kind: if completed {
                    EventKind::ItemCompleted
                } else {
                    EventKind::ItemStarted
                },
                item_kind: Some(if command {
                    ItemKind::CommandExecution
                } else {
                    ItemKind::FileChange
                }),
                status: Some(if completed {
                    ItemStatus::Completed
                } else {
                    ItemStatus::InProgress
                }),
                native_thread_id: Some("original-thread".into()),
                native_turn_id: None,
                native_item_id: Some(format!("item_{sequence}")),
                exit_code: completed.then_some(0),
                command: command.then(|| ContentDigest::of(b"private command bytes")),
                record: ContentDigest::of(b"private protocol record and output"),
            },
        }
    }

    fn page(last: u64, has_more: bool) -> Value {
        json!({"after_sequence":0,"next_sequence":last.min(500),
            "last_sequence":last,"has_more":has_more})
    }

    #[test]
    fn command_evidence_keeps_early_start_and_completion_outside_general_tail() {
        let mut events = (1..=28)
            .map(|sequence| event(sequence, (7..=8).contains(&sequence), sequence == 8))
            .collect::<Vec<_>>();
        events[6].observation.native_item_id = Some("item_5".into());
        events[7].observation.native_item_id = Some("item_5".into());
        events[6].observed_at = "2026-11-27T04:00:00.000+00:00".into();
        events[7].observed_at = "2026-11-27T04:02:00.210+00:00".into();
        assert!(events.iter().rev().take(16).all(|event| event.sequence > 8));
        let evidence = command_evidence(&page(28, false), &events);
        assert_eq!(evidence["observed_command_event_count"], 2);
        assert_eq!(evidence["all_command_event_observations_included"], true);
        assert_eq!(evidence["events"][0]["sequence"], 7);
        assert_eq!(evidence["events"][1]["sequence"], 8);
        assert_eq!(evidence["events"][1]["exit_code"], 0);
        assert_eq!(
            evidence["events"][0]["command_digest"],
            evidence["events"][1]["command_digest"]
        );
        for (index, original) in [&events[6], &events[7]].iter().enumerate() {
            assert_eq!(
                evidence["events"][index]["observed_at"],
                original.observed_at
            );
            assert_eq!(evidence["events"][index]["native_item_id"], "item_5");
        }
        assert_eq!(evidence["exact_command_text_available"], false);
        assert!(!evidence.to_string().contains("private command bytes"));
        assert!(!evidence.to_string().contains("private protocol record"));
        assert!(!evidence.to_string().contains("record"));
    }

    #[test]
    fn command_evidence_bounds_head_and_tail_without_claiming_complete_history() {
        let events = (1..=100)
            .map(|sequence| event(sequence, true, false))
            .collect::<Vec<_>>();
        let evidence = command_evidence(&page(100, false), &events);
        let selected = evidence["events"].as_array().unwrap();
        assert_eq!(selected.len(), COMMAND_EVENT_LIMIT);
        assert_eq!(selected[0]["sequence"], 1);
        assert_eq!(selected[31]["sequence"], 32);
        assert_eq!(selected[32]["sequence"], 69);
        assert_eq!(selected[63]["sequence"], 100);
        assert_eq!(evidence["omitted_command_event_count_in_page"], 36);
        assert_eq!(evidence["all_command_event_observations_included"], false);
        assert!(selected.windows(2).all(|pair| {
            pair[0]["sequence"].as_u64().unwrap() < pair[1]["sequence"].as_u64().unwrap()
        }));
    }

    #[test]
    fn command_evidence_reports_page_and_cursor_limits_even_with_no_commands() {
        for (after, more) in [(0, true), (500, false)] {
            let mut snapshot = page(700, more);
            snapshot["after_sequence"] = json!(after);
            let evidence = command_evidence(&snapshot, &[]);
            assert_eq!(evidence["events"], json!([]));
            assert_eq!(evidence["observed_command_event_count"], 0);
            assert_eq!(evidence["all_command_event_observations_included"], false);
            assert_eq!(evidence["after_sequence"], after);
            assert_eq!(evidence["last_sequence"], 700);
        }
        assert_eq!(
            command_evidence(&page(0, false), &[])["all_command_event_observations_included"],
            true
        );
    }

    #[test]
    fn command_evidence_preserves_missing_and_conflicting_observations() {
        let mut events = vec![event(1, true, false), event(2, true, true)];
        events[0].observation.native_item_id = None;
        events[0].observation.command = None;
        events[1].observation.command = Some(ContentDigest::of(b"different command"));
        events[1].observation.exit_code = Some(9);
        let evidence = command_evidence(&page(2, false), &events);
        assert_eq!(evidence["events"][0]["native_item_id"], Value::Null);
        assert_eq!(evidence["events"][0]["command_digest"], Value::Null);
        assert_eq!(evidence["events"][0]["exit_code"], Value::Null);
        assert_eq!(evidence["events"][1]["exit_code"], 9);
        assert_ne!(
            evidence["events"][0]["command_digest"],
            evidence["events"][1]["command_digest"]
        );
        assert!(evidence.get("duration_ms").is_none());
        assert!(evidence.get("business_completion_proven").is_none());
    }
}
