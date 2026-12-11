use serde_json::Value;
use std::error::Error;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent_core_contracts::{
    InteractionEnvelope, InteractionPrincipal, InteractionSource, InteractionTransport, LocalRun,
    LocalRunParentKind, LocalRunStatus, LocalRunStep, LocalStepStatus, RunProjection, RuntimeEvent,
    RuntimeEventType, CHANNEL_INTERACTION_SCHEMA_VERSION, CHANNEL_LOCAL_RUN_SCHEMA_VERSION,
    CHANNEL_RUN_PROJECTION_SCHEMA_VERSION, INTERACTION_ENVELOPE_SCHEMA_VERSION,
    LOCAL_RUN_SCHEMA_VERSION, RUNTIME_EVENT_SCHEMA_VERSION, RUN_PROJECTION_SCHEMA_VERSION,
};
use crate::capability::types::{InvocationContext, InvocationSource, InvocationTransport};
use crate::store::local_runs::{CapabilityRunLease, LocalRunLedger};

pub(crate) fn current_agent_attribution(state_path: &Path) -> (String, String) {
    let state = crate::api::client::load_agent_state(state_path).ok();
    let agent_id = state
        .as_ref()
        .map(|state| state.agent_id.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or("local-agent")
        .to_string();
    let device_id = state
        .as_ref()
        .map(|state| state.device_id.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("HIMIND_AGENT_DEVICE_ID")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default();
    (agent_id, device_id)
}

pub(crate) fn current_device_id(state_path: &Path) -> String {
    current_agent_attribution(state_path).1
}

#[allow(dead_code)]
pub(crate) struct AgentCoreRunRecorder {
    ledger: LocalRunLedger,
}

impl AgentCoreRunRecorder {
    pub(crate) fn open_default() -> Result<Self, Box<dyn Error>> {
        #[cfg(test)]
        {
            return Err("default Agent Core ledger is disabled in unit tests".into());
        }
        #[cfg(not(test))]
        Ok(Self {
            ledger: LocalRunLedger::open_default_best_effort()?,
        })
    }

    pub(crate) fn with_ledger(ledger: LocalRunLedger) -> Self {
        Self { ledger }
    }

    pub(crate) fn begin(
        &self,
        agent_id: &str,
        context: &InvocationContext,
        capability_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        let (interaction, run, started) = self.initial_audit(agent_id, context, capability_id)?;
        self.ledger.record_interaction(&interaction)?;
        self.ledger.save_capability_run(&run)?;
        self.ledger.append_event(&started)?;
        Ok(run)
    }

    pub(crate) fn begin_leased_capability(
        &self,
        agent_id: &str,
        context: &InvocationContext,
        capability_id: &str,
    ) -> Result<(LocalRun, CapabilityRunLease), Box<dyn Error>> {
        let (interaction, run, started) = self.initial_audit(agent_id, context, capability_id)?;
        let lease = self
            .ledger
            .begin_leased_capability_run(&interaction, &run, &started)?;
        Ok((run, lease))
    }

    fn initial_audit(
        &self,
        agent_id: &str,
        context: &InvocationContext,
        capability_id: &str,
    ) -> Result<(InteractionEnvelope, LocalRun, RuntimeEvent), Box<dyn Error>> {
        let mut interaction = self.interaction(agent_id, context)?;
        // A channel request can be recovered after the interaction insert but
        // before the run insert. Preserve its original timestamp.
        if context.source == InvocationSource::Channel {
            if let Some(existing) = self.ledger.get_interaction(&interaction.interaction_id)? {
                interaction.created_at = existing.created_at;
                interaction.agent_id = existing.agent_id;
            }
        }
        let now = interaction.created_at.clone();
        let step_id = "capability".to_string();
        let run = LocalRun {
            schema_version: if context.source == InvocationSource::Channel {
                CHANNEL_LOCAL_RUN_SCHEMA_VERSION.to_string()
            } else {
                LOCAL_RUN_SCHEMA_VERSION.to_string()
            },
            run_id: format!("run_{}", context.request_id),
            interaction_id: interaction.interaction_id.clone(),
            parent_run_id: String::new(),
            parent_kind: LocalRunParentKind::Unspecified,
            source: interaction.source.clone(),
            transport: interaction.transport.clone(),
            status: LocalRunStatus::Running,
            runtime_provider: "himind.agent".to_string(),
            workspace_ref: context.workspace_ref.clone(),
            current_step_id: step_id.clone(),
            pause_kind: crate::agent_core_contracts::RunPauseKind::None,
            completion_mode: "full".to_string(),
            execution_plan: None,
            steps: vec![LocalRunStep {
                step_id,
                title: capability_id.to_string(),
                status: LocalStepStatus::Running,
                capability_id: capability_id.to_string(),
                runtime_provider: "himind.agent".to_string(),
                model: String::new(),
                role_id: String::new(),
                attempt: 1,
                started_at: now.clone(),
                finished_at: String::new(),
                error: String::new(),
            }],
            approvals: Vec::new(),
            artifacts: Vec::new(),
            usage: None,
            error: String::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        let started = RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("event_{}_started", context.request_id),
            run_id: run.run_id.clone(),
            step_id: "capability".to_string(),
            capability_id: capability_id.to_string(),
            sequence: 0,
            occurred_at: run.created_at.clone(),
            provider: "himind.agent".to_string(),
            event_type: RuntimeEventType::ToolStarted,
            payload: Value::Object(serde_json::Map::new()),
        };
        Ok((interaction, run, started))
    }

    pub(crate) fn complete(
        &self,
        mut run: LocalRun,
        result: &Value,
    ) -> Result<LocalRun, Box<dyn Error>> {
        let now = unix_timestamp_string();
        run.status = LocalRunStatus::Succeeded;
        run.current_step_id.clear();
        run.updated_at = now.clone();
        if let Some(step) = run.steps.first_mut() {
            step.status = LocalStepStatus::Succeeded;
            step.finished_at = now.clone();
        }
        self.ledger.save_capability_run(&run)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("event_{}_completed", run.run_id),
            run_id: run.run_id.clone(),
            step_id: "capability".to_string(),
            capability_id: run
                .steps
                .first()
                .map(|step| step.capability_id.clone())
                .unwrap_or_default(),
            sequence: 1,
            occurred_at: now,
            provider: "himind.agent".to_string(),
            event_type: RuntimeEventType::ToolCompleted,
            payload: serde_json::json!({"result_recorded": !result.is_null()}),
        })?;
        self.project(&run)?;
        Ok(run)
    }

    pub(crate) fn fail(&self, mut run: LocalRun, error: &str) -> Result<LocalRun, Box<dyn Error>> {
        let now = unix_timestamp_string();
        run.status = LocalRunStatus::Failed;
        run.current_step_id.clear();
        run.error = error.to_string();
        run.updated_at = now.clone();
        if let Some(step) = run.steps.first_mut() {
            step.status = LocalStepStatus::Failed;
            step.finished_at = now.clone();
            step.error = error.to_string();
        }
        self.ledger.save_capability_run(&run)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("event_{}_failed", run.run_id),
            run_id: run.run_id.clone(),
            step_id: "capability".to_string(),
            capability_id: run
                .steps
                .first()
                .map(|step| step.capability_id.clone())
                .unwrap_or_default(),
            sequence: 1,
            occurred_at: now,
            provider: "himind.agent".to_string(),
            event_type: RuntimeEventType::Error,
            payload: serde_json::json!({"error": error}),
        })?;
        self.project(&run)?;
        Ok(run)
    }

    pub(crate) fn cancel(
        &self,
        mut run: LocalRun,
        reason: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        let now = unix_timestamp_string();
        run.status = LocalRunStatus::Canceled;
        run.current_step_id.clear();
        run.error = reason.to_string();
        run.updated_at = now.clone();
        if let Some(step) = run.steps.first_mut() {
            step.status = LocalStepStatus::Canceled;
            step.finished_at = now.clone();
            step.error = reason.to_string();
        }
        self.ledger.save_capability_run(&run)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("event_{}_canceled", run.run_id),
            run_id: run.run_id.clone(),
            step_id: "capability".to_string(),
            capability_id: run
                .steps
                .first()
                .map(|step| step.capability_id.clone())
                .unwrap_or_default(),
            sequence: 1,
            occurred_at: now,
            provider: "himind.agent".to_string(),
            event_type: RuntimeEventType::Error,
            payload: serde_json::json!({"canceled": true, "reason": reason}),
        })?;
        self.project(&run)?;
        Ok(run)
    }

    pub(crate) fn project(&self, run: &LocalRun) -> Result<(), Box<dyn Error>> {
        // Channel v2 records stay local until Dashboard negotiation and explicit
        // organization egress consent exist. Personal channels never opt in here.
        if run.source == InteractionSource::Channel {
            return Ok(());
        }
        let interaction = self
            .ledger
            .get_interaction(&run.interaction_id)?
            .ok_or("local run interaction is missing")?;
        let projection = RunProjection {
            schema_version: if run.source == InteractionSource::Channel {
                CHANNEL_RUN_PROJECTION_SCHEMA_VERSION.to_string()
            } else {
                RUN_PROJECTION_SCHEMA_VERSION.to_string()
            },
            projection_id: format!("projection_{}_{}", run.run_id, run.updated_at),
            idempotency_key: format!("projection:{}:{}", run.run_id, run.updated_at),
            sent_at: unix_timestamp_string(),
            interaction,
            run: run.clone(),
        };
        projection.validate().map_err(std::io::Error::other)?;
        let idempotency_key = projection.idempotency_key.clone();
        let payload = serde_json::to_value(projection)?;
        self.ledger.enqueue_projection(
            "run_projection",
            &run.run_id,
            &idempotency_key,
            &payload,
        )?;
        Ok(())
    }

    fn interaction(
        &self,
        agent_id: &str,
        context: &InvocationContext,
    ) -> Result<InteractionEnvelope, Box<dyn Error>> {
        let channel_origin = if context.source == InvocationSource::Channel {
            let origin = context
                .channel_origin
                .clone()
                .ok_or("CHANNEL_ORIGIN_REQUIRED")?;
            origin.validate().map_err(std::io::Error::other)?;
            if origin.request_id != context.request_id {
                return Err("CHANNEL_ORIGIN_CORRELATION_MISMATCH".into());
            }
            Some(origin)
        } else {
            if context.channel_origin.is_some() {
                return Err("CHANNEL_ORIGIN_SOURCE_MISMATCH".into());
            }
            None
        };
        let source = match context.source {
            InvocationSource::LocalHttp => InteractionSource::Local,
            InvocationSource::Tauri => InteractionSource::Tauri,
            InvocationSource::DashboardWorker => InteractionSource::Dashboard,
            InvocationSource::Cli => InteractionSource::Cli,
            InvocationSource::Mcp => InteractionSource::Mcp,
            InvocationSource::Acp => InteractionSource::Acp,
            InvocationSource::Workflow => InteractionSource::Workflow,
            InvocationSource::Plugin => InteractionSource::Workflow,
            InvocationSource::Scheduler => InteractionSource::Cron,
            InvocationSource::Channel | InvocationSource::ChannelAction => {
                InteractionSource::Channel
            }
        };
        let transport = match context.transport {
            InvocationTransport::LocalHttp => InteractionTransport::Http,
            InvocationTransport::Stdio => InteractionTransport::Stdio,
            InvocationTransport::Tauri => InteractionTransport::Local,
            InvocationTransport::Cli => InteractionTransport::Local,
            InvocationTransport::Internal => InteractionTransport::Queue,
        };
        Ok(InteractionEnvelope {
            schema_version: if channel_origin.is_some() {
                CHANNEL_INTERACTION_SCHEMA_VERSION.to_string()
            } else {
                INTERACTION_ENVELOPE_SCHEMA_VERSION.to_string()
            },
            interaction_id: format!("int_{}", context.request_id),
            correlation_id: context.request_id.clone(),
            idempotency_key: format!("interaction:{}", context.request_id),
            source,
            transport,
            principal: InteractionPrincipal {
                local_principal_id: context.principal.clone(),
                delegated_user_id: context.delegated_user_id.clone(),
                ai_client_id: context.ai_client_id.clone(),
            },
            agent_id: agent_id.to_string(),
            device_id: context.device_id.clone(),
            workspace_ref: context.workspace_ref.clone(),
            business_context: context.business_context.clone(),
            reply_target: Value::Object(serde_json::Map::new()),
            attachments: Vec::new(),
            policy_context: channel_origin
                .map(|origin| serde_json::json!({"channel_origin": origin}))
                .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
            runtime_hint: "himind.agent".to_string(),
            created_at: unix_timestamp_string(),
        })
    }
}

fn unix_timestamp_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_core_contracts::{
        ChannelOriginReference, LocalRunStatus, CHANNEL_ORIGIN_SCHEMA_VERSION,
    };
    use rusqlite::{Connection, TransactionBehavior};
    use std::time::{Duration, Instant};

    fn ledger(name: &str) -> LocalRunLedger {
        LocalRunLedger::new(
            std::env::temp_dir()
                .join(format!(
                    "himind-agent-core-service-{name}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ))
                .join("local-runs.sqlite3"),
        )
    }

    #[test]
    fn recorder_completes_and_projects_run() {
        let ledger = ledger("complete");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger);
        let context = InvocationContext::local_http();
        let run = recorder
            .begin("agent-1", &context, "workspace.inspect")
            .unwrap();
        let completed = recorder
            .complete(run, &serde_json::json!({"ok": true}))
            .unwrap();
        assert_eq!(completed.status, LocalRunStatus::Succeeded);
        assert_eq!(recorder.ledger.pending_projections(10).unwrap().len(), 1);
    }

    #[test]
    fn live_capability_run_survives_stale_sweep_and_records_handler_failure() {
        let ledger = ledger("live-capability-sweep");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger.clone());
        let context = InvocationContext::new(InvocationSource::Mcp, "test-client");
        let (run, lease) = recorder
            .begin_leased_capability("agent-1", &context, "fixture.long_operation")
            .unwrap();

        // Inject expiry while the synchronous handler still owns the lease.
        let connection = Connection::open(ledger.path()).unwrap();
        assert_eq!(
            connection
                .execute(
                    "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                    [&run.run_id]
                )
                .unwrap(),
            1
        );
        assert!(ledger
            .abandon_stale_runs("worker gone", 0, 1)
            .unwrap()
            .is_empty());
        assert_eq!(
            ledger.get_run(&run.run_id).unwrap().unwrap().status,
            LocalRunStatus::Running
        );

        let failed = recorder.fail(run, "actual failure from handler").unwrap();
        drop(lease);
        assert_eq!(failed.status, LocalRunStatus::Failed);
        assert_eq!(failed.error, "actual failure from handler");
        let events = ledger.list_events(&failed.run_id).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].payload["error"], "actual failure from handler");
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM local_run_leases WHERE run_id=?1",
                    [&failed.run_id],
                    |row| row.get::<_, usize>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn recorder_does_not_hold_capability_response_on_a_locked_ledger() {
        let default_ledger = ledger("busy");
        default_ledger.projection_outbox_summary().unwrap();
        let ledger_path = default_ledger.path().to_path_buf();
        let recorder =
            AgentCoreRunRecorder::with_ledger(LocalRunLedger::new_best_effort(ledger_path.clone()));
        let mut blocker = Connection::open(&ledger_path).unwrap();
        blocker.busy_timeout(Duration::from_secs(1)).unwrap();
        let transaction = blocker
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();

        let started = Instant::now();
        let blocked = recorder.begin(
            "agent-1",
            &InvocationContext::local_http(),
            "media.workbench.candidate.promote",
        );
        let elapsed = started.elapsed();
        assert!(blocked.is_err());
        // Best-effort audit writes have a three-second busy budget. Allow
        // scheduling headroom while rejecting the default 30-second wait.
        assert!(elapsed < Duration::from_secs(5), "waited {elapsed:?}");

        drop(transaction);
        let run = recorder
            .begin(
                "agent-1",
                &InvocationContext::local_http(),
                "media.workbench.candidate.promote",
            )
            .unwrap();
        let completed = recorder
            .complete(run, &serde_json::json!({"promoted": true}))
            .unwrap();
        assert_eq!(completed.status, LocalRunStatus::Succeeded);
    }

    #[test]
    fn recorder_failure_is_terminal_and_projected() {
        let ledger = ledger("failure");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger);
        let context = InvocationContext::local_http();
        let run = recorder
            .begin("agent-1", &context, "workspace.inspect")
            .unwrap();
        let failed = recorder.fail(run, "boom").unwrap();
        assert_eq!(failed.status, LocalRunStatus::Failed);
        assert_eq!(failed.error, "boom");
    }

    #[test]
    fn recorder_persists_delegated_client_and_device_attribution() {
        let ledger = ledger("attribution");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger);
        let context = InvocationContext::new(InvocationSource::Mcp, "ai-client:codex")
            .with_ai_client_id("mcp:codex")
            .with_device_id("dev-test");
        let run = recorder
            .begin("agent-1", &context, "workspace.inspect")
            .unwrap();
        let interaction = recorder
            .ledger
            .get_interaction(&run.interaction_id)
            .unwrap()
            .unwrap();
        assert_eq!(interaction.principal.local_principal_id, "ai-client:codex");
        assert_eq!(interaction.principal.ai_client_id, "mcp:codex");
        assert_eq!(interaction.device_id, "dev-test");
    }

    fn admitted_channel_context() -> InvocationContext {
        let mut context = InvocationContext::new(InvocationSource::Channel, "personal-owner");
        context.request_id = format!("im:{}", "a".repeat(64));
        context.channel_origin = Some(ChannelOriginReference {
            schema_version: CHANNEL_ORIGIN_SCHEMA_VERSION.into(),
            request_id: context.request_id.clone(),
            provider_id: "org.example.weixin".into(),
            instance_id: "personal-instance".into(),
            instance_generation: 1,
            principal_binding_id: "owner-binding".into(),
            principal_binding_revision: 1,
            endpoint_revision: 1,
            realm: crate::channels::contracts::ChannelRealm::Personal,
        });
        context.managed_session_id = "managed:personal".into();
        context
    }

    #[test]
    fn channel_admission_writes_v2_local_audit_without_dashboard_projection() {
        let ledger = ledger("channel-local-audit");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger.clone());
        let context = admitted_channel_context();

        let run = recorder
            .begin("agent-1", &context, "workspace.session.managed.send")
            .unwrap();
        assert_eq!(run.schema_version, CHANNEL_LOCAL_RUN_SCHEMA_VERSION);
        assert_eq!(run.source, InteractionSource::Channel);
        let interaction = ledger
            .get_interaction(&run.interaction_id)
            .unwrap()
            .unwrap();
        interaction.validate().unwrap();
        assert_eq!(
            interaction.schema_version,
            CHANNEL_INTERACTION_SCHEMA_VERSION
        );
        assert_eq!(
            interaction.channel_origin().unwrap().unwrap().instance_id,
            "personal-instance"
        );

        let completed = recorder
            .complete(run, &serde_json::json!({"accepted": true}))
            .unwrap();
        assert_eq!(completed.status, LocalRunStatus::Succeeded);
        assert_eq!(ledger.pending_projections(10).unwrap().len(), 0);
    }

    #[test]
    fn channel_capability_recorder_settles_failure_and_cancel_without_workflow_authority() {
        for canceled in [false, true] {
            let ledger = ledger("channel-recorder-terminal");
            let recorder = AgentCoreRunRecorder::with_ledger(ledger.clone());
            let context = admitted_channel_context();
            let run = recorder
                .begin("agent-1", &context, "workspace.session.managed.send")
                .unwrap();
            let mut generic = run.clone();
            generic.status = LocalRunStatus::Canceled;
            assert!(ledger
                .save_run(&generic)
                .unwrap_err()
                .to_string()
                .contains("channel"));
            assert_eq!(ledger.get_run(&run.run_id).unwrap().unwrap(), run);
            let settled = if canceled {
                recorder.cancel(run, "operator stop").unwrap()
            } else {
                recorder.fail(run, "native admission rejected").unwrap()
            };
            assert_eq!(
                settled.status,
                if canceled {
                    LocalRunStatus::Canceled
                } else {
                    LocalRunStatus::Failed
                }
            );
            assert_eq!(ledger.get_run(&settled.run_id).unwrap().unwrap(), settled);
            assert_eq!(ledger.list_events(&settled.run_id).unwrap().len(), 2);
            assert!(ledger.pending_projections(10).unwrap().is_empty());
        }
    }

    #[test]
    fn channel_capability_recorder_rejects_binding_drift_and_terminal_reopen() {
        let ledger = ledger("channel-recorder-binding");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger.clone());
        let run = recorder
            .begin(
                "agent-1",
                &admitted_channel_context(),
                "workspace.session.managed.send",
            )
            .unwrap();
        for drift in 0..6 {
            let mut changed = run.clone();
            changed.status = LocalRunStatus::Canceled;
            changed.current_step_id.clear();
            changed.error = "canceled".into();
            changed.steps[0].status = LocalStepStatus::Canceled;
            changed.steps[0].finished_at = changed.updated_at.clone();
            changed.steps[0].error = changed.error.clone();
            match drift {
                0 => changed.workspace_ref = "another-workspace".into(),
                1 => changed.run_id = "run_another-admission".into(),
                2 => changed.runtime_provider = "personal.codex".into(),
                3 => changed.steps[0].capability_id = "another.capability".into(),
                4 => changed.created_at = "other-time".into(),
                _ => changed.completion_mode = "partial".into(),
            }
            assert!(ledger.save_capability_run(&changed).is_err());
            assert_eq!(ledger.get_run(&run.run_id).unwrap().unwrap(), run);
        }
        let completed = recorder
            .complete(run.clone(), &serde_json::json!({"accepted":true}))
            .unwrap();
        assert!(!ledger.save_capability_run(&completed).unwrap());
        assert!(ledger.save_capability_run(&run).is_err());
        assert_eq!(ledger.get_run(&run.run_id).unwrap().unwrap(), completed);
        assert!(ledger.pending_projections(10).unwrap().is_empty());
    }

    #[test]
    fn recorder_persists_work_item_and_workspace_context() {
        let ledger = ledger("business-context");
        let recorder = AgentCoreRunRecorder::with_ledger(ledger);
        let context =
            InvocationContext::new(InvocationSource::DashboardWorker, "dashboard-user:usr_123")
                .with_workspace_ref("/workspace/project")
                .with_business_context(serde_json::json!({
                    "agent_run": {
                        "run_id": "agent_run_1",
                        "work_item_id": "ai_work_1",
                        "task_id": "tsk_1",
                        "attempt_no": 2
                    }
                }));
        let run = recorder
            .begin("agent-1", &context, "personal.codex")
            .unwrap();
        assert_eq!(run.workspace_ref, "/workspace/project");
        let interaction = recorder
            .ledger
            .get_interaction(&run.interaction_id)
            .unwrap()
            .unwrap();
        assert_eq!(interaction.workspace_ref, "/workspace/project");
        assert_eq!(
            interaction.business_context["agent_run"]["work_item_id"],
            "ai_work_1"
        );
    }
}
