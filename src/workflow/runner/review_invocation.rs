//! A view of the current review's existing reservation and native selections.
//! It is assembled by adapters, never deserialized from Workflow/model input.
use super::WorkflowExecutorContext;
use crate::store::local_runs::session_executor::{ExecutionType, SessionExecutorBinding};
use serde_json::{json, Value};

pub(crate) enum ReviewInvocation<'a> {
    Codex {
        model: Option<&'a str>,
        sandbox: &'a str,
        approval: &'a str,
    },
    Acp {
        session_id: &'a str,
        model: &'a str,
        permission_policy: &'a str,
        native_permission_mode: Option<&'a str>,
    },
}

impl WorkflowExecutorContext {
    pub(crate) fn review_prompt(
        &self,
        prompt: &str,
        binding: &SessionExecutorBinding,
        invocation: ReviewInvocation<'_>,
    ) -> Result<(String, Option<Value>), String> {
        // Scope comes from the original Runner plan/attempt, not a field in the
        // prompt or a caller-provided `host_*` object. This grants no authority.
        if self.step_id != "VERIFY"
            || !self
                .plan
                .workflow_id
                .strip_prefix("com.himind.mission.verify.")
                .is_some_and(|id| !id.is_empty())
        {
            return Ok((prompt.to_owned(), None));
        }
        let (initialized, stage, selection) = match invocation {
            ReviewInvocation::Codex {
                model,
                sandbox,
                approval,
            } if binding.instance.provider_id == "personal.codex"
                && binding.instance.execution_type == ExecutionType::Cli =>
            {
                (
                    false,
                    "before_cli_spawn",
                    json!({
                        "selected_model": model,
                        "model_selection_source": if model.is_some() { "explicit_cli_option" } else { "native_default_not_inspected" },
                        "sandbox_mode": sandbox, "approval_policy": approval,
                        "network_configuration": "native_configuration_not_inspected"
                    }),
                )
            }
            ReviewInvocation::Acp {
                session_id,
                model,
                permission_policy,
                native_permission_mode,
            } if binding.instance.execution_type == ExecutionType::Acp => (
                true,
                "after_acp_configuration_before_prompt",
                json!({
                    "session_id": session_id,
                    "selected_model": (!model.is_empty()).then_some(model),
                    "model_selection_source": if model.is_empty() { "unknown" } else { "acp_session_config" },
                    "permission_policy": permission_policy,
                    "native_permission_mode": native_permission_mode,
                    "network_configuration": "native_configuration_not_inspected"
                }),
            ),
            _ => return Err("WORKFLOW_REVIEW_INVOCATION_PROVIDER_MISMATCH".into()),
        };
        // Reuse the ledger's atomic live owner/state/plan/binding check. The
        // returned binding preserves the stored observation, including version.
        let observed = self.observe(binding, initialized)?;
        let observation = json!({
            "schema_version": "workflow_review_invocation.v1",
            "source": "host_bound_workflow_runtime",
            "workflow_id": self.plan.workflow_id,
            "run_id": self.run_id, "step_id": self.step_id, "attempt": self.attempt,
            "observed_at": chrono::Utc::now().to_rfc3339(),
            "stage": stage, "executor_binding": observed, "selection": selection,
            "evidence_scope": "host reservation, frozen launcher/configuration identity and native invocation selections only",
            "not_proven": [
                "actual reasoning model or remote backend identity",
                "prompt delivery, execution success or reviewer completion",
                "process liveness, duration, descendants or termination",
                "business acceptance, result publication or notification delivery"
            ]
        });
        let text = format!(
            "{prompt}\n\n宿主当前复核调用观测 current_review_invocation（在原始输入生成后、当前原生调用前追加）：\n{}\n这是当前 VERIFY 原 run/step/attempt 的宿主绑定及调用选择，不属于原实现的 host_execution_evidence，也不是模型自报。CLI 记录是启动前参数选择；ACP 记录是握手与会话配置确认后、prompt 前的观测。只按 evidence_scope 解释，not_proven 各项仍未知，当前复核的完成和原生回执应在本次运行终态另行核对，不能用本记录替代独立代码审查、宿主检查、实际模型回执、停止或正式发布证据。它不增加读取或写入授权。",
            serde_json::to_string(&observation).map_err(|error| error.to_string())?
        );
        Ok((text, Some(observation)))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::store::local_runs::{session_executor::*, LocalRunLedger};
    use crate::workflow::{
        WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStepAttempt, WorkflowStepExecution,
        WorkflowStepExecutor,
    };
    use std::error::Error;

    struct Probe {
        acp: bool,
        scoped: bool,
        reject_drift: bool,
    }
    impl WorkflowStepExecutor for Probe {
        fn execute(
            &self,
            _: &WorkflowPackage,
            _: &WorkflowStep,
            _: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            panic!("original Runner attempt required")
        }
        fn execute_attempt(
            &self,
            package: &WorkflowPackage,
            step: &WorkflowStep,
            input: &Value,
            attempt: &WorkflowStepAttempt<'_>,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            let context = attempt.executor_context(package, step, input)?;
            let mut binding = SessionExecutorBinding {
                schema_version: BindingSchema::V1,
                instance: ExecutorInstance {
                    provider_id: if self.acp {
                        "acp.test"
                    } else {
                        "personal.codex"
                    }
                    .into(),
                    instance_id: if self.acp {
                        "acp.test"
                    } else {
                        "personal.codex"
                    }
                    .into(),
                    execution_type: if self.acp {
                        ExecutionType::Acp
                    } else {
                        ExecutionType::Cli
                    },
                    configuration_source: "synthetic_only".into(),
                    configuration_sha256: "a".repeat(64),
                    executable: std::env::current_exe()?.canonicalize()?,
                    executable_sha256: "b".repeat(64),
                    executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
                },
                version: ExecutorVersion {
                    configured: None,
                    reported_name: None,
                    reported_version: (!self.acp).then(|| "synthetic-cli".into()),
                    source: (!self.acp).then_some(VersionSource::CliVersion),
                },
                observed_at: chrono::Utc::now().to_rfc3339(),
            };
            context.observe(&binding, false)?;
            if self.acp {
                binding.version.reported_version = Some("initialized-peer".into());
                binding.version.source = Some(VersionSource::AcpInitialize);
                context.observe(&binding, true)?;
            }
            let selection = || {
                if self.acp {
                    ReviewInvocation::Acp {
                        session_id: "peer-session",
                        model: "confirmed-model",
                        permission_policy: "deny",
                        native_permission_mode: Some("read_only"),
                    }
                } else {
                    ReviewInvocation::Codex {
                        model: Some("selected-model"),
                        sandbox: "read-only",
                        approval: "never",
                    }
                }
            };
            let (prompt, observation) =
                context.review_prompt("original review prompt", &binding, selection())?;
            if !self.scoped {
                assert_eq!(prompt, "original review prompt");
                assert!(observation.is_none());
                return Ok(WorkflowStepExecution::output(Value::Null));
            }
            let observation = observation.unwrap();
            assert_eq!(observation["run_id"], context.run_id);
            assert_eq!(observation["step_id"], "VERIFY");
            assert_eq!(observation["attempt"], 1);
            assert_eq!(observation["workflow_id"], package.id);
            assert_eq!(
                observation["executor_binding"],
                serde_json::to_value(
                    context
                        .ledger
                        .workflow_executor_binding(&context.run_id, &context.step_id)?
                        .unwrap()
                )?
            );
            let serialized = serde_json::to_string(&observation)?;
            assert!(prompt.contains(&serialized));
            assert!(!serialized.contains(&context.owner));
            assert!(!serialized.contains("untrusted-input-marker"));
            assert_eq!(observation["not_proven"].as_array().unwrap().len(), 4);
            if self.acp {
                assert_eq!(
                    observation["executor_binding"]["version"]["reported_version"],
                    "initialized-peer"
                );
                assert_eq!(
                    observation["selection"]["selected_model"],
                    "confirmed-model"
                );
            }
            let unknown_selection = if self.acp {
                ReviewInvocation::Acp {
                    session_id: "peer-session",
                    model: "",
                    permission_policy: "deny",
                    native_permission_mode: None,
                }
            } else {
                ReviewInvocation::Codex {
                    model: None,
                    sandbox: "read-only",
                    approval: "never",
                }
            };
            let (_, unknown) = context.review_prompt("review", &binding, unknown_selection)?;
            assert!(unknown.unwrap()["selection"]["selected_model"].is_null());
            if self.reject_drift {
                let mut changed = binding.clone();
                changed.instance.executable_sha256 = "c".repeat(64);
                assert!(context
                    .review_prompt("review", &changed, selection())
                    .unwrap_err()
                    .contains("CONFLICT"));
                let mut changed_plan = attempt.executor_context(package, step, input)?;
                changed_plan.plan.workflow_id.push_str("-different-plan");
                assert!(changed_plan
                    .review_prompt("review", &binding, selection())
                    .unwrap_err()
                    .contains("LIVE_ATTEMPT_REQUIRED"));
                let db = rusqlite::Connection::open(context.ledger.path())?;
                db.execute(
                    "UPDATE local_run_leases SET owner='successor' WHERE run_id=?1",
                    [&context.run_id],
                )?;
                assert!(context
                    .review_prompt("review", &binding, selection())
                    .unwrap_err()
                    .contains("LIVE_ATTEMPT_REQUIRED"));
                db.execute(
                    "UPDATE local_run_leases SET owner=?2 WHERE run_id=?1",
                    rusqlite::params![context.run_id, context.owner],
                )?;
                context.review_prompt("review", &binding, selection())?;
            }
            Ok(WorkflowStepExecution::output(Value::Null))
        }
    }

    fn run_probe(acp: bool, workflow: &str, step: &str, scoped: bool, reject_drift: bool) {
        let _lock = crate::store::paths::test_env_lock();
        let _environment = crate::runtime::process::codex_test_support::Environment::new();
        let request_id = format!("synthetic-current-review-{}", rand::random::<u64>());
        let provider = if acp { "acp.test" } else { "personal.codex" };
        let package: WorkflowPackage = serde_json::from_value(json!({
            "schema_version":"workflow_package.v1", "id":workflow, "version":"1.0.0",
            "name":"Synthetic current review observation", "min_agent_version":"0.3.90",
            "steps":[{"id":step,"title":"Review","kind":"runtime","execution_mode":"sync","risk_level":"read_only","runtime":{"provider":provider,"prompt":"review"}}],
            "supported_runtimes":[provider],"artifacts":[],"ui":{"mode":"standard"}
        })).unwrap();
        let ledger = LocalRunLedger::new(
            std::env::temp_dir()
                .join(format!(
                    "himind-review-invocation-{}-{}",
                    std::process::id(),
                    rand::random::<u64>()
                ))
                .join("runs.sqlite3"),
        );
        let runner = WorkflowRunner::with_ledger(ledger);
        let input = json!({"current_review_invocation":{"run_id":"untrusted-input-marker"},"owner":"untrusted-input-marker"});
        let run = runner
            .start("fixture", &package, &request_id, &input)
            .unwrap();
        let result = runner
            .run_ready(
                &package,
                run,
                &input,
                &Probe {
                    acp,
                    scoped,
                    reject_drift,
                },
            )
            .unwrap();
        assert_eq!(
            result.run.status,
            crate::agent_core_contracts::LocalRunStatus::Succeeded,
            "{:?}",
            result.run
        );
    }

    #[test]
    fn current_review_codex_observation_uses_original_reservation_without_owner_or_input() {
        run_probe(
            false,
            "com.himind.mission.verify.synthetic",
            "VERIFY",
            true,
            false,
        );
    }
    #[test]
    fn current_review_acp_observation_uses_initialized_binding_and_selected_model() {
        run_probe(
            true,
            "com.himind.mission.verify.synthetic",
            "VERIFY",
            true,
            false,
        );
    }
    #[test]
    fn current_review_observation_rejects_binding_plan_and_live_owner_drift() {
        for acp in [false, true] {
            run_probe(
                acp,
                "com.himind.mission.verify.synthetic",
                "VERIFY",
                true,
                true,
            );
        }
    }
    #[test]
    fn current_review_observation_leaves_ordinary_and_implementation_prompts_unchanged() {
        for (workflow, step) in [
            ("ordinary.workflow", "VERIFY"),
            ("com.himind.mission.synthetic", "VERIFY"),
            ("com.himind.mission.verify.synthetic", "IMPLEMENT"),
            ("com.himind.mission.verify.", "VERIFY"),
        ] {
            run_probe(false, workflow, step, false, false);
        }
    }
}
