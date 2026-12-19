use serde_json::{json, Value};
use std::error::Error;
use std::process::{Command, Stdio};

use super::{WorkflowPackage, WorkflowStep, WorkflowStepAttempt, WorkflowStepExecution};
use crate::runtime::{codex, copilot, process};
use crate::Options;

mod mission_codex_authority;
mod mission_native_authority;
#[cfg(windows)]
pub(crate) use mission_codex_authority::ConfirmedCodexImplementation;

const RUNTIME_OUTPUT_LIMIT: usize = 64 * 1024;
const DEFAULT_RUNTIME_TIMEOUT_SECONDS: u64 = 2 * 60 * 60;

/// A host-observed native request without an accepted result. This routes to
/// the existing LocalRun uncertainty hold; it cannot authorize a replacement.
#[derive(Debug)]
pub(super) struct NativeDeliveryUncertain {
    pub(super) provider: String,
    pub(super) identity: String,
    pub(super) failure: crate::runtime::deepseek_harness::WorkflowRuntimeFailure,
}

impl std::fmt::Display for NativeDeliveryUncertain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.failure, formatter)
    }
}

impl Error for NativeDeliveryUncertain {}

fn acp_workflow_failure(
    provider: &str,
    error: Box<dyn Error>,
    observation: Option<&crate::runtime::acp::workflow_events::Binding>,
    native_tools: bool,
) -> Box<dyn Error> {
    let Some(failure) = error.downcast_ref::<crate::runtime::acp::AcpWorkflowFailure>() else {
        return error;
    };
    let report = crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
        message: failure.message.clone(),
        report: None,
        usage: failure.usage.clone(),
        provenance: Some(json!({"provider":provider,"session_id":failure.session_id,
            "native_events":failure.native_events,"prompt_dispatched":failure.prompt_dispatched,
            "installation":failure.installation,
            "native_stop_proven":false,"automatic_retry_allowed":false})),
    };
    if failure.prompt_dispatched && native_tools {
        if let Some(observation) = observation.filter(|binding| binding.provider == provider) {
            return Box::new(NativeDeliveryUncertain {
                provider: provider.into(),
                identity: observation.identity.clone(),
                failure: report,
            });
        }
    }
    Box::new(report)
}

/// Pure ACP declaration check used by the existing native-event/uncertainty
/// guards. It must not probe or broaden those guards to another transport.
pub(super) fn declared_acp_provider<'a>(
    package: &'a WorkflowPackage,
    step: &'a WorkflowStep,
) -> Option<&'a str> {
    let runtime = step.runtime.as_ref()?;
    let provider = resolve_role(package, step)
        .map(|role| role.runtime_provider.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.provider.trim());
    crate::runtime::acp::is_provider(provider).then_some(provider)
}

/// The same role-over-step precedence used by execution. Resolve auto only for
/// prelaunch provenance; execution still validates availability and authority.
pub(super) fn declared_executor_provider(
    package: &WorkflowPackage,
    step: &WorkflowStep,
) -> Option<String> {
    let runtime = step.runtime.as_ref()?;
    let provider = resolve_role(package, step)
        .map(|role| role.runtime_provider.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.provider.trim());
    let tool_policy = resolve_role(package, step)
        .map(|role| role.tool_policy.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.tool_policy.trim());
    let provider = if provider == "auto" {
        resolve_provider(provider, tool_policy).ok()?
    } else {
        provider.to_owned()
    };
    (crate::runtime::acp::is_provider(&provider) || provider == "personal.codex")
        .then_some(provider)
}

/// Only the host-held active reservation can name a durable ACP attempt.
/// Unbound legacy callers retain their previous, non-journalled execution.
fn acp_observation_binding(
    provider: &str,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    attempt: Option<&WorkflowStepAttempt<'_>>,
) -> Result<Option<crate::runtime::acp::workflow_events::Binding>, Box<dyn Error>> {
    if !matches!(
        provider,
        "acp.opencode" | "acp.claude" | "acp.deepseek-harness"
    ) {
        return Ok(None);
    }
    let Some(attempt) = attempt else {
        return Ok(None);
    };
    if declared_acp_provider(package, step) != Some(provider) {
        return Err("ACP_NATIVE_EVENTS_PROVIDER_MISMATCH".into());
    }
    let ledger = attempt.original_ledger();
    let run = attempt.require_active(ledger, package, step, input)?;
    let row = run
        .steps
        .iter()
        .find(|row| row.step_id == step.id)
        .ok_or("ACP_NATIVE_EVENTS_STEP_MISSING")?;
    if row.runtime_provider != provider {
        return Err("ACP_NATIVE_EVENTS_PROVIDER_MISMATCH".into());
    }
    if package.id.starts_with("com.himind.mission.") {
        let mission_id = input
            .get("mission_id")
            .and_then(Value::as_str)
            .ok_or("native Mission event binding is missing its Mission identity")?;
        let store = crate::mission::MissionStore::open_default()?;
        let mission = store.get(mission_id)?;
        if mission.workspace.execution_mode == "native_tools" {
            let task_id = input
                .get("task_id")
                .and_then(Value::as_str)
                .ok_or("native Mission event binding is missing its task identity")?;
            let task = mission
                .tasks
                .iter()
                .find(|task| task.spec.id == task_id)
                .ok_or("native Mission event task is absent from its plan")?;
            let runtime = step
                .runtime
                .as_ref()
                .ok_or("native Mission runtime is missing")?;
            let model = resolve_role(package, step)
                .map(|role| role.model.trim())
                .filter(|model| !model.is_empty())
                .unwrap_or(runtime.model.trim());
            mission_native_authority::check_task(
                package,
                step,
                input,
                &mission,
                task,
                provider,
                Some(model),
                mission
                    .assignment
                    .as_ref()
                    .map(|assignment| assignment.roles.as_slice())
                    .unwrap_or_default(),
                false,
            )?;
            mission_native_authority::require_original_localrun(
                crate::mission::native_runtime::Provider::from_id(provider)
                    .ok_or("native Mission executor is unsupported")?,
                ledger,
                &run,
                package,
                step,
                mission_id,
                task_id,
                &mission.workspace.root,
            )?;
        }
    }
    Ok(Some(crate::runtime::acp::workflow_events::Binding::new(
        provider,
        &run.run_id,
        &step.id,
        row.attempt,
    )?))
}

#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_NATIVE_RESULT_ACCEPT: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn execute_runtime_step(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    options: Option<&Options>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<WorkflowStepExecution, Box<dyn Error>> {
    execute_runtime_step_with_resources(package, step, input, options, is_canceled, None)
}

pub(crate) fn execute_runtime_step_with_resources(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    options: Option<&Options>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    resources: Option<&crate::mission::CheckRuntimeResources>,
) -> Result<WorkflowStepExecution, Box<dyn Error>> {
    execute_runtime_step_with_mission_lease(
        package,
        step,
        input,
        options,
        is_canceled,
        resources,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_runtime_step_with_mission_lease(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    options: Option<&Options>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    resources: Option<&crate::mission::CheckRuntimeResources>,
    mission_lease_id: Option<&str>,
    step_attempt: Option<&WorkflowStepAttempt<'_>>,
) -> Result<WorkflowStepExecution, Box<dyn Error>> {
    let runtime = step
        .runtime
        .as_ref()
        .ok_or_else(|| format!("workflow runtime step {} is missing runtime", step.id))?;
    // 角色可以覆盖 provider / prompt / tool_policy；未覆盖的沿用步骤声明。
    // 这不是「换了个 Agent」——同一条运行、同一份台账，只是这一段的执行配置不同。
    let role = resolve_role(package, step);
    let provider_name = role
        .map(|role| role.runtime_provider.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.provider.trim());
    super::validate_runtime_instance(provider_name, runtime.runtime_instance_id.as_deref())?;
    let tool_policy = role
        .map(|role| role.tool_policy.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.tool_policy.trim());
    let base_prompt = role
        .map(|role| role.prompt.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(runtime.prompt.trim());
    // 模型覆盖与 provider / tool_policy 同一优先级：角色优先于步骤。
    // 两者都声明时角色说了算，否则会出现「角色把 provider 换到 builtin、模型却
    // 还留在 acp 命名空间」这种谁也执行不了组合。
    let model_alias = role
        .map(|role| role.model.trim())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            let value = runtime.model.trim();
            (!value.is_empty()).then_some(value)
        });
    // auto 的含义是「挑一个能干这活的本机 Runtime」——干不了的就不该成为候选。
    // 传 tool_policy 进去，让 none 约束参与候选筛选，而不是先挑中再报错。
    // Mission admission precedes both provider auto-discovery and the AI
    // Service fast path. A generic Workflow call does not carry a host lease.
    let scheduled = scheduled_candidate_runtime(
        package,
        step,
        input,
        provider_name,
        model_alias,
        tool_policy,
        mission_lease_id,
        step_attempt,
    )?;
    let provider = if let Some(binding) = &scheduled {
        binding.provider.id().to_owned()
    } else if provider_name == "auto" && step_attempt.is_some() {
        let attempt = step_attempt.unwrap();
        let ledger = attempt.original_ledger();
        let run = attempt.require_active(ledger, package, step, input)?;
        // Auto is an initial selection policy, not authority to replace an
        // already bound executor after an environment/availability change.
        match ledger.workflow_executor_binding(&run.run_id, &step.id)? {
            Some(binding) => binding.instance.provider_id,
            None => resolve_provider(provider_name, tool_policy)?,
        }
    } else {
        resolve_provider(provider_name, tool_policy)?
    };
    if let Some(attempt) = step_attempt {
        let ledger = attempt.original_ledger();
        let run = attempt.require_active(ledger, package, step, input)?;
        if ledger
            .workflow_executor_binding(&run.run_id, &step.id)?
            .is_some_and(|binding| binding.instance.provider_id != provider)
        {
            return Err("WORKFLOW_EXECUTOR_BINDING_CONFLICT".into());
        }
    }
    if provider == super::ai_service::PROVIDER {
        if runtime.provider.trim() != super::ai_service::PROVIDER {
            return Err(
                "AI Service must be explicitly declared on the Workflow runtime step".into(),
            );
        }
        return super::ai_service::execute(
            package,
            step,
            runtime,
            tool_policy,
            base_prompt,
            input,
            model_alias,
            is_canceled,
        );
    }
    super::validate_runtime_permission_mode(&provider, &runtime.permission_mode)?;
    if !scheduled.as_ref().is_some_and(|binding| {
        !binding.native_tools
            && binding.admission == crate::runtime::codex_candidate::Admission::HumanConfirmed
    }) {
        enforce_runtime_network_policy(&provider, runtime.allow_network)?;
    }
    let disable_tools = enforce_runtime_tool_policy(&provider, tool_policy)?;
    enforce_model_namespace(&provider, model_alias)?;
    let workspace = match &scheduled {
        Some(binding) => binding.workspace.clone(),
        None => resolve_workspace(&runtime.workspace_path, input)?,
    };
    // 声明了 input_artifacts 的步骤不从提示词里带上游输出：数据已经以文件路径
    // 注入 input_artifacts，提示词长度因此与 Artifact 体量无关。
    let mut prompt_input = if !runtime.output_artifact.is_empty() {
        let mut selected = report_prompt_input(&step.input, input, &runtime.input_artifacts);
        selected["result_schema"] =
            super::ai_service::schema_value(package, &runtime.result_schema)?;
        selected
    } else if runtime.input_artifacts.is_empty() {
        input.clone()
    } else {
        without_step_outputs(input)
    };
    if disable_tools && !runtime.input_artifacts.is_empty() {
        inline_input_artifacts(&mut prompt_input)?;
    }
    let mut prompt = match role {
        Some(role) => build_runtime_prompt(
            &package.id,
            &format!("{}{}", role_prompt_prefix(role), base_prompt),
            &prompt_input,
        ),
        None => build_runtime_prompt(&package.id, base_prompt, &prompt_input),
    };
    if scheduled
        .as_ref()
        .is_some_and(|binding| binding.native_tools)
    {
        prompt.push_str("\n本次是使用执行器原生工具的定时开发任务。按已确认的工作区、权限模式和任务目标自行读取项目、开发并运行真实检查；检查失败时只在任务预算和策略内处理。最终 JSON 是真实工作结果报告，不是由宿主代写文件的补丁。独立复核阶段只读审查已有变更与真实检查证据，不得修改交付。完全访问使用当前用户的原生权限，候选目录用于组织交付和运行归属，不是文件系统沙箱；不要把模型自报当作宿主复核、发布或通知成功。");
    } else if scheduled.as_ref().is_some_and(|binding| {
        binding.admission == crate::runtime::codex_candidate::Admission::Preauthorized
    }) {
        prompt.push_str("\n本次是预授权隔离代码候选。只在候选目录内按任务范围读取和编辑文件；不得应用到源目录、运行项目脚本、安装依赖、访问网络、操作Git元数据或写宿主资源目录。required_checks由宿主下一阶段固定执行，本阶段evidence应如实标记pending_host_checks，不因尚未执行宿主检查拒绝已就绪交付。只读复核阶段只引用host_checks并审阅文件。read_paths是业务策略，不是操作系统读取白名单。此约束优先于通用任务和专家方法中的冲突建议。");
    } else if scheduled.is_some() {
        prompt.push_str("\n本次定时任务已人工确认，只在已确认的候选工作区按任务范围操作。不得写回源工作区、操作 Git 元数据、安装依赖或访问网络。宿主会独立运行 required_checks，报告尚未执行的检查时标记 pending_host_checks。独立审阅仅查看候选和宿主检查证据。此运行配置不授予外部宿主资源目录写权限。read_paths 是业务策略，不是操作系统读取白名单。此约束优先于通用任务说明。");
    }
    validate_prompt_transport(&provider, &step.id, &prompt)?;
    let mut timeout_seconds = if runtime.timeout_seconds == 0 {
        DEFAULT_RUNTIME_TIMEOUT_SECONDS
    } else {
        runtime.timeout_seconds
    };
    if let Some(binding) = &scheduled {
        timeout_seconds = timeout_seconds.min(binding.remaining_seconds);
    }
    let run_id = input
        .pointer("/workflow_context/run/run_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut runtime_facts: Option<(String, String, String)> = None;
    let mut acp_facts: Option<Value> = None;
    let mut codex_facts: Option<Value> = None;
    let mut usage = None;
    // The same host-held authority stays live before spawn, during transport
    // polling and at result acceptance. This neither reacquires a lease nor
    // turns the persisted attempt locator into a replacement reservation.
    let native_is_canceled = || -> Result<bool, Box<dyn Error>> {
        if is_canceled()? {
            return Ok(true);
        }
        if let Some(binding) = scheduled.as_ref().filter(|binding| binding.native_tools) {
            recheck_native_runtime_authority(binding, package, step, input, step_attempt)?;
        }
        Ok(false)
    };
    let transport_is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>> = if scheduled
        .as_ref()
        .is_some_and(|binding| binding.native_tools)
    {
        &native_is_canceled
    } else {
        is_canceled
    };
    let output = match provider.as_str() {
        "personal.codex" => {
            let executor = step_attempt
                .map(|attempt| attempt.executor_context(package, step, input))
                .transpose()?;
            // `cli:codex:<id>` 里的 id 原样转给 Codex；没声明就沿用 Codex 自己的默认模型。
            let cli_model = strip_cli_model_prefix(model_alias);
            let output_schema = mission_codex_report_schema(package, input);
            let outcome = if let Some(binding) = &scheduled {
                let attempt = step_attempt
                    .ok_or("scheduled Codex requires its host WorkflowRunner attempt")?;
                attempt.require_active(attempt.original_ledger(), package, step, input)?;
                if binding.native_tools {
                    execute_codex_outcome_with_resources(
                        &workspace,
                        &prompt,
                        timeout_seconds,
                        cli_model,
                        binding.native_access,
                        transport_is_canceled,
                        std::time::Duration::from_secs(15),
                        resources,
                        Some(&format!(
                            "{run_id}:{}:{}",
                            step.id,
                            input
                                .pointer("/workflow_context/runtime_attempt")
                                .and_then(Value::as_u64)
                                .ok_or("scheduled native Codex attempt identity is missing")?
                        )),
                        output_schema.as_ref(),
                        executor.as_ref(),
                    )?
                } else {
                    crate::runtime::codex_candidate::execute_with_admission(
                        binding.admission,
                        &workspace,
                        &binding.source_root,
                        &prompt,
                        cli_model.ok_or("scheduled candidate model is missing")?,
                        timeout_seconds,
                        binding.read_only,
                        is_canceled,
                        &format!(
                            "{run_id}:{}:{}",
                            step.id,
                            input
                                .pointer("/workflow_context/runtime_attempt")
                                .and_then(Value::as_u64)
                                .unwrap_or(1)
                        ),
                        output_schema.as_ref(),
                    )?
                }
            } else {
                execute_codex_outcome_with_resources(
                    &workspace,
                    &prompt,
                    timeout_seconds,
                    cli_model,
                    workflow_access_with_permission(
                        &step.risk_level,
                        tool_policy,
                        &runtime.permission_mode,
                    ),
                    is_canceled,
                    std::time::Duration::from_secs(15),
                    resources,
                    Some(&format!(
                        "{run_id}:{}:{}",
                        step.id,
                        input
                            .pointer("/workflow_context/runtime_attempt")
                            .and_then(Value::as_u64)
                            .unwrap_or(1)
                    )),
                    output_schema.as_ref(),
                    executor.as_ref(),
                )?
            };
            if let Some(model) = cli_model {
                runtime_facts = Some((model.to_string(), "cli".to_string(), String::new()));
            }
            usage = outcome.usage;
            let mut facts = json!({"provider":"personal.codex","session_id":outcome.session_id,
                "version":outcome.version,"usage_receipt":outcome.usage_receipt,
                "model_source":if cli_model.is_some() {"explicit_cli"} else {"personal_cli_config"},
                "cost":null,"cost_status":"unknown"});
            if let Some(binding) = &scheduled {
                facts["model_source"] = json!(binding.admission.model_source());
                facts["execution_profile"] = json!(if binding.native_tools {
                    "codex_native_tools.v1"
                } else {
                    "codex_candidate.v1"
                });
                facts["sandbox_mode"] = json!(if binding.native_tools {
                    codex_workflow_sandbox(binding.native_access)?
                } else if binding.read_only {
                    "read-only"
                } else {
                    "workspace-write"
                });
                facts["provider_source"] = json!(if binding.native_tools {
                    "native_cli_config"
                } else {
                    "native_config_projection"
                });
            }
            if let Some(policy) = outcome.execution_provenance {
                facts["candidate_policy"] = policy;
            }
            codex_facts = Some(facts);
            outcome.text
        }
        "personal.github-copilot" => {
            let cli_model = strip_cli_model_prefix(model_alias);
            let text =
                execute_copilot(&workspace, &prompt, timeout_seconds, cli_model, is_canceled)?;
            if let Some(model) = cli_model {
                runtime_facts = Some((model.to_string(), "cli".to_string(), String::new()));
            }
            text
        }
        "himind.fixture" => fixture_runtime_output(&step.id, &workspace, input)?,
        "himind.builtin" => return Err("BUILTIN_RUNTIME_RETIRED".into()),
        provider if crate::runtime::acp::is_provider(provider) => {
            // acp 别名形如 `acp:<provider>:<model>`，只把 model 段交给会话；
            // provider 段必须与当前步骤的 provider 一致，否则是包写错了。
            let acp_model = strip_acp_model_prefix(provider, model_alias)?;
            let observation =
                acp_observation_binding(provider, package, step, input, step_attempt)?;
            let executor = step_attempt
                .map(|attempt| attempt.executor_context(package, step, input))
                .transpose()?;
            let execution = crate::runtime::acp::execute_workflow_observed(
                provider,
                &workspace,
                &prompt,
                timeout_seconds,
                run_id,
                acp_model,
                acp_permission_mode(&step.risk_level, &runtime.permission_mode),
                options,
                transport_is_canceled,
                observation.clone(),
                executor,
                runtime.runtime_instance_id.as_deref(),
                scheduled
                    .as_ref()
                    .and_then(|binding| binding.native_profile),
            )
            .map_err(|error| {
                acp_workflow_failure(
                    provider,
                    error,
                    observation.as_ref(),
                    scheduled
                        .as_ref()
                        .is_some_and(|binding| binding.native_tools),
                )
            })?;
            // ACP 步骤把真实会话事实留痕：工作台需要能回答“这一步由哪个 ACP 会话
            // 执行、真实 Agent 发起了多少次工具调用与权限请求”，否则链路不可审计。
            if !execution.model.trim().is_empty() {
                runtime_facts = Some((execution.model.clone(), "acp".to_string(), String::new()));
            }
            acp_facts = Some(json!({
                "provider": provider,
                "model": execution.model,
                "native_permission_mode": execution.native_permission_mode,
                "model_source": (!execution.model.is_empty()).then_some("acp_session_config"),
                "session_id": execution.session_id,
                "stop_reason": execution.stop_reason,
                "update_count": execution.update_count,
                "tool_call_count": execution.tool_call_count,
                "permission_request_count": execution.permission_requests.len(),
                "denied_client_methods": execution.denied_client_methods,
                "log_path": execution.log_path,
                "native_events": execution.native_events,
                "installation": execution.installation,
            }));
            if let Some(binding) = scheduled.as_ref().filter(|binding| binding.native_tools) {
                mission_native_authority::require_acp_model_receipt(
                    binding.provider,
                    model_alias,
                    &execution.model,
                )
                .map_err(|error| {
                    Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                        message: error.to_string(),
                        report: None,
                        usage: execution.usage.clone(),
                        provenance: acp_facts.clone(),
                    }) as Box<dyn Error>
                })?;
            }
            usage = execution.usage;
            execution.final_text
        }
        value => return Err(format!("unsupported workflow runtime provider: {value}").into()),
    };
    // Mission's declared final is a JSON report. Do not salvage an inner/last
    // line from a truncated outer object using the text-friendly Workflow
    // fallback. Ordinary workflows retain their existing text semantics.
    let structured = if package.id.starts_with("com.himind.mission.") {
        let report = parse_mission_report(&output);
        if report.is_none() {
            return Err(Box::new(
                crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                    provenance: codex_facts.clone().or_else(|| acp_facts.clone()),
                    message:
                        "Mission runtime requires one complete JSON report with boolean passed"
                            .into(),
                    usage,
                    report: None,
                },
            ));
        }
        report
    } else {
        parse_runtime_payload(&output)
    };
    if (!runtime.result_schema.trim().is_empty() && structured.is_none())
        || structured
            .as_ref()
            .is_some_and(|value| value.get("passed").and_then(Value::as_bool) == Some(false))
    {
        return Err(Box::new(
            crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                provenance: codex_facts.clone().or_else(|| acp_facts.clone()),
                message: "Runtime returned an invalid structured result or passed=false".into(),
                usage,
                report: structured,
            },
        ));
    }
    let mut result = json!({
        "schema_version": "workflow_runtime_result.v1",
        "provider": provider,
        "workspace": workspace,
        "summary": output,
        "final_message": output,
    });
    if let Some((model, service_source, endpoint)) = runtime_facts {
        if let Some(object) = result.as_object_mut() {
            object.insert("model".to_string(), json!(model));
            object.insert("service_source".to_string(), json!(service_source));
            object.insert("endpoint".to_string(), json!(endpoint));
        }
    }
    if let Some(facts) = acp_facts {
        if let Some(object) = result.as_object_mut() {
            object.insert("acp".to_string(), facts);
        }
    }
    if let Some(facts) = codex_facts {
        result
            .as_object_mut()
            .unwrap()
            .insert("codex".to_string(), facts);
    }
    if let Some(structured) = structured {
        result["report"] = structured.clone();
        if let (Some(result), Some(structured)) = (result.as_object_mut(), structured.as_object()) {
            for (key, value) in structured {
                if [
                    "schema_version",
                    "report",
                    "provider",
                    "workspace",
                    "model",
                    "service_source",
                    "endpoint",
                    "acp",
                    "codex",
                    "final_message",
                ]
                .contains(&key.as_str())
                {
                    continue;
                }
                result.insert(key.clone(), value.clone());
            }
        }
    }
    validate_runtime_output(package, runtime.result_schema.trim(), &result).map_err(|error|
        Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
            message:error.to_string(),report:None,usage:usage.clone(),
            provenance:Some({
                let mut facts = json!({"provider":provider,"codex":result.get("codex"),"model":result.get("model")});
                if let Some(acp) = result.get("acp") { facts["acp"] = acp.clone(); }
                facts
            }),
        }) as Box<dyn Error>)?;
    if scheduled
        .as_ref()
        .is_some_and(|binding| binding.native_tools)
    {
        #[cfg(test)]
        BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });
        let acceptance = (|| -> Result<(), Box<dyn Error>> {
            if transport_is_canceled()? {
                return Err("scheduled native Codex result was stopped before acceptance".into());
            }
            Ok(())
        })();
        acceptance.map_err(|error| {
            Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                message: error.to_string(),
                report: None,
                usage: usage.clone(),
                provenance: Some({
                    let mut facts = json!({"provider":provider,"codex":result.get("codex"),
                        "native_result_acceptance":"rejected"});
                    if let Some(acp) = result.get("acp") {
                        facts["acp"] = acp.clone();
                    }
                    facts
                }),
            }) as Box<dyn Error>
        })?;
    }
    Ok(WorkflowStepExecution {
        output: result,
        artifacts: Vec::new(),
        usage,
    })
}

struct ScheduledCandidateRuntime {
    provider: crate::mission::native_runtime::Provider,
    workspace: String,
    source_root: String,
    read_only: bool,
    remaining_seconds: u64,
    admission: crate::runtime::codex_candidate::Admission,
    native_tools: bool,
    native_access: crate::runtime::deepseek_harness::WorkflowAccess,
    native_profile: Option<crate::runtime::acp::opencode_policy::NativeProfile>,
    native_lease: Option<crate::workspace_lease::WorkspaceLease>,
    native_authority: Option<NativeAuthority>,
}

struct NativeAuthority {
    mission: crate::mission::MissionView,
    source: NativeAuthoritySource,
}

enum NativeAuthoritySource {
    Prepared(Box<crate::mission::draft_workspace::PreparedWorkspace>),
    Preauthorized(crate::scheduler::authorization::Binding),
}

/// Check the original live reservation as well as the Mission/runtime lease.
/// Reading a run by ID alone would miss an expired/replaced Runner owner, a
/// different step attempt, or substituted durable provider/workspace input.
fn recheck_native_runtime_authority(
    binding: &ScheduledCandidateRuntime,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    step_attempt: Option<&WorkflowStepAttempt<'_>>,
) -> Result<(), Box<dyn Error>> {
    mission_codex_authority::recheck_runtime_lease(
        binding
            .native_lease
            .as_ref()
            .ok_or("scheduled native runtime has no original workspace lease")?,
    )?;
    recheck_native_authority(binding, input)?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = step_attempt
        .ok_or("scheduled native runtime has no original WorkflowRunner attempt")?
        .require_active(&ledger, package, step, input)?;
    mission_native_authority::require_original_localrun(
        binding.provider,
        &ledger,
        &run,
        package,
        step,
        input
            .get("mission_id")
            .and_then(Value::as_str)
            .ok_or("scheduled native runtime has no original Mission identity")?,
        input
            .get("task_id")
            .and_then(Value::as_str)
            .ok_or("scheduled native runtime has no original task identity")?,
        &binding.workspace,
    )
}

/// Rechecking never reacquires a lease or resets a deadline. Native tools may
/// have edited the candidate, so this checks authority, not its initial bytes.
fn recheck_native_authority(
    binding: &ScheduledCandidateRuntime,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    let authority = binding
        .native_authority
        .as_ref()
        .ok_or("native scheduled Codex authority snapshot is missing")?;
    let task_id = input
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or("native scheduled Codex task identity is missing")?;
    let task = authority
        .mission
        .tasks
        .iter()
        .find(|task| task.spec.id == task_id)
        .ok_or("native scheduled Codex task is absent from its original Mission")?;
    let store = crate::mission::MissionStore::open_default()?;
    match &authority.source {
        NativeAuthoritySource::Prepared(prepared) => {
            crate::mission::draft_workspace::require_native_candidate_origin(
                &authority.mission,
                prepared,
            )?;
            store.require_scheduled_claim_authority(&authority.mission, prepared, task)?;
        }
        NativeAuthoritySource::Preauthorized(original) => {
            store.require_native_candidate_claim_authority(
                &authority.mission,
                task,
                &binding.workspace,
                &original.occurrence_id,
            )?;
            let current = crate::scheduler::authorization::gate(
                &authority.mission,
                chrono::Utc::now().timestamp().max(0) as u64,
            )?
            .ok_or("native scheduled Codex authorization binding disappeared")?;
            if current.authorization != original.authorization
                || current.occurrence_id != original.occurrence_id
                || current.schedule_id != original.schedule_id
                || current.mission_id != original.mission_id
                || current.candidate_root != original.candidate_root
                || current.source_manifest_sha256 != original.source_manifest_sha256
                || current.plan_sha256 != original.plan_sha256
                || current.deadline_at != original.deadline_at
                || current.continuation_id != original.continuation_id
            {
                return Err("native scheduled Codex original authorization binding changed".into());
            }
        }
    }
    Ok(())
}

/// Only persisted host Mission/task identities can select the restricted
/// candidate runner. No caller-provided boolean or workspace grant selects it.
#[allow(clippy::too_many_arguments)]
fn scheduled_candidate_runtime(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    provider: &str,
    model: Option<&str>,
    tool_policy: &str,
    mission_lease_id: Option<&str>,
    step_attempt: Option<&WorkflowStepAttempt<'_>>,
) -> Result<Option<ScheduledCandidateRuntime>, Box<dyn Error>> {
    if !package.id.starts_with("com.himind.mission.") {
        if mission_lease_id.is_some() {
            return Err("scheduled lease requires its host Mission workflow package".into());
        }
        return Ok(None);
    }
    let Some(id) = input.get("mission_id").and_then(Value::as_str) else {
        if mission_lease_id.is_some() {
            return Err("scheduled Mission input is missing its Mission identity".into());
        }
        return Ok(None);
    };
    if package.id != format!("com.himind.mission.{id}")
        && package.id != format!("com.himind.mission.verify.{id}")
    {
        return Err("Mission workflow package does not match the supplied Mission identity".into());
    }
    let store = crate::mission::MissionStore::open_default()?;
    let mission = store.get(id)?;
    // Direct Workflow entry must obey the same retirement boundary as Mission
    // dispatch, before candidate preparation or any native process is opened.
    if crate::mission::is_retired_scheduled_execution(&mission) {
        return Err("原有定时任务执行方式已退役，请在定时计划中选择原生执行权限".into());
    }
    if let Some(receipt) = store.require_confirmed_draft_workspace(&mission)? {
        return human_confirmed_candidate_runtime(
            package,
            step,
            input,
            &store,
            &mission,
            &receipt,
            provider,
            model,
            tool_policy,
            mission_lease_id,
            step_attempt,
        )
        .map(Some);
    }
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    let Some(binding) = crate::scheduler::authorization::gate(&mission, now)? else {
        if mission_lease_id.is_some() || !mission.workspace.execution_mode.is_empty() {
            return Err(
                "scheduled runtime lease does not match a persisted scheduled Mission".into(),
            );
        }
        return Ok(None);
    };
    let authority = crate::scheduler::authorization::authority_for_binding(&binding, now)?;
    let native_tools = authority.policy.is_native();
    // The immutable policy selects the transport. A runtime declaration cannot
    // replace that provider, and historical v1 authority remains Codex-only.
    let pinned_provider = match authority.policy.native.as_ref().filter(|_| native_tools) {
        Some(native) => native.provider()?,
        None => crate::mission::native_runtime::Provider::Codex,
    };
    let native_profile = authority
        .policy
        .native
        .as_ref()
        .filter(|_| native_tools)
        .and_then(|native| native.opencode_profile());
    if pinned_provider == crate::mission::native_runtime::Provider::OpenCode
        && native_tools
        && native_profile.is_none()
    {
        return Err("native scheduled OpenCode policy profile is unsupported".into());
    }
    if !mission.workspace.execution_mode.is_empty() && !authority.policy.is_native() {
        return Err("legacy scheduled authority cannot grant native Codex tools".into());
    }
    let runtime = step
        .runtime
        .as_ref()
        .ok_or("scheduled Codex step is missing its runtime")?;
    let workspace = resolve_workspace(&runtime.workspace_path, input)?;
    let task_id = input
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or("scheduled candidate task is missing")?;
    let task = mission
        .tasks
        .iter()
        .find(|task| task.spec.id == task_id)
        .ok_or("scheduled candidate task is not in the confirmed plan")?;
    let review = package.id == format!("com.himind.mission.verify.{id}") && step.id == "VERIFY";
    let run = input
        .pointer("/workflow_context/run/run_id")
        .and_then(Value::as_str)
        .ok_or("scheduled candidate run identity is missing")?;
    let expected_model = if review {
        if task.verification_run_id != run
            || input.get("implementation_run_id").and_then(Value::as_str)
                != Some(task.attempt_run_id.as_str())
        {
            return Err(
                "scheduled review is not bound to the persisted verification attempt".into(),
            );
        }
        &authority
            .policy
            .roles
            .iter()
            .find(|role| role.role_id == "reviewer")
            .ok_or("scheduled candidate reviewer is missing")?
            .model
    } else {
        if package.id != format!("com.himind.mission.{id}")
            || step.id != task_id
            || task.attempt_run_id != run
        {
            return Err(
                "scheduled candidate implementation is not bound to its persisted attempt".into(),
            );
        }
        &task.spec.execution.model
    };
    if mission.status != crate::mission::MissionStatus::Active
        || resolve_provider(provider, tool_policy)? != pinned_provider.id()
        || !pinned_provider.scheduled_admitted()
        || model != Some(expected_model.as_str())
        || !mission_codex_authority::same_candidate(&workspace, &binding.candidate_root)?
    {
        return Err("scheduled candidate runtime differs from its frozen authority".into());
    }
    let read_only = review || task.spec.write_paths.is_empty();
    let mut remaining_seconds = crate::scheduler::authorization::remaining_seconds(&binding, now)?;
    let (native_access, native_lease) = if native_tools {
        mission_native_authority::check_task(
            package,
            step,
            input,
            &mission,
            task,
            provider,
            model,
            &authority.policy.roles,
            false,
        )?;
        if runtime.provider != pinned_provider.id()
            || runtime.model != *expected_model
            || tool_policy != "default"
            || !runtime.input_artifacts.is_empty()
            || binding.schedule_id != authority.policy.schedule_id
            || !mission.handoff.as_ref().is_some_and(|handoff| {
                handoff.source_client == "scheduler-candidate"
                    && handoff.source_reference == binding.occurrence_id
            })
            || !mission_codex_authority::same_candidate(
                input
                    .get("workspace_root")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &binding.candidate_root,
            )?
        {
            return Err("native scheduled Codex runtime profile differs from its authority".into());
        }
        crate::workflow::validate_native_pinned_model(pinned_provider, expected_model, "")?;
        if review {
            if step.role_id != "verifier"
                || step.risk_level != "read_only"
                || task.status != crate::mission::TaskStatus::AwaitingVerification
                || input.get("expected_plan_sha256").and_then(Value::as_str)
                    != Some(mission.plan_sha256.as_str())
            {
                return Err(
                    "native scheduled Codex review differs from its original attempt".into(),
                );
            }
            store.assert_verification_ownership(id, task_id, &task.attempt_run_id)?;
        } else if step.role_id != task.spec.execution.role_id
            || step.risk_level
                != if read_only {
                    "read_only"
                } else {
                    "local_write"
                }
            || task.status != crate::mission::TaskStatus::Running
            || task.spec.execution.executor != pinned_provider.id()
        {
            return Err(
                "native scheduled Codex implementation differs from its original attempt".into(),
            );
        }
        let lease = mission_codex_authority::runtime_lease(
            &workspace,
            &binding.occurrence_id,
            id,
            task_id,
            mission_lease_id
                .ok_or("native scheduled Codex requires its host-held runtime lease")?,
        )?;
        let access = pinned_provider
            .permissions(
                &mission.workspace.execution_mode,
                &mission.workspace.permission_mode,
                &runtime.permission_mode,
                review,
                read_only,
            )?
            .ok_or("native scheduled Codex requires its persisted execution mode")?;
        let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
        let original_run = step_attempt
            .ok_or("native scheduled Codex requires its original WorkflowRunner attempt")?
            .require_active(&ledger, package, step, input)?;
        mission_native_authority::require_original_localrun(
            pinned_provider,
            &ledger,
            &original_run,
            package,
            step,
            id,
            task_id,
            &workspace,
        )?;
        store.require_native_candidate_claim_authority(
            &mission,
            task,
            &workspace,
            &binding.occurrence_id,
        )?;
        remaining_seconds = remaining_seconds.min(mission_codex_authority::remaining_seconds(
            &mission, &lease,
        )?);
        if remaining_seconds == 0 {
            return Err("native scheduled Codex runtime lease has expired".into());
        }
        (access, Some(lease))
    } else {
        (crate::runtime::deepseek_harness::WorkflowAccess::Read, None)
    };
    Ok(Some(ScheduledCandidateRuntime {
        provider: pinned_provider,
        workspace,
        source_root: authority.policy.source_root,
        read_only,
        remaining_seconds,
        admission: crate::runtime::codex_candidate::Admission::Preauthorized,
        native_tools,
        native_access,
        native_profile,
        native_lease,
        native_authority: native_tools.then(|| NativeAuthority {
            mission: mission.clone(),
            source: NativeAuthoritySource::Preauthorized(binding),
        }),
    }))
}

#[allow(clippy::too_many_arguments)]
fn human_confirmed_candidate_runtime(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    store: &crate::mission::MissionStore,
    mission: &crate::mission::MissionView,
    receipt: &crate::mission::draft_workspace::PreparedWorkspace,
    provider: &str,
    model: Option<&str>,
    tool_policy: &str,
    mission_lease_id: Option<&str>,
    step_attempt: Option<&WorkflowStepAttempt<'_>>,
) -> Result<ScheduledCandidateRuntime, Box<dyn Error>> {
    let mut checked = mission_codex_authority::check_confirmed_candidate(
        package,
        step,
        input,
        store,
        mission,
        receipt,
        provider,
        model,
        tool_policy,
        mission_lease_id,
    )?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = step_attempt
        .ok_or("scheduled Codex requires its host WorkflowRunner attempt")?
        .require_active(&ledger, package, step, input)?;
    mission_native_authority::require_original_localrun(
        checked.runtime.provider,
        &ledger,
        &run,
        package,
        step,
        &mission.mission_id,
        &checked.task.spec.id,
        &checked.runtime.workspace,
    )?;
    if checked.continuation && !checked.review && !checked.runtime.native_tools {
        crate::mission::draft_workspace::validate_initial_prepared_workspace(receipt)?;
    }
    if checked.runtime.native_tools
        && checked.runtime.provider == crate::mission::native_runtime::Provider::OpenCode
    {
        checked.runtime.native_profile = step
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.runtime_instance_id.as_deref())
            .map(crate::runtime::acp::opencode_policy::NativeProfile::for_mission_instance)
            .transpose()?;
    }
    Ok(checked.runtime)
}
fn validate_prompt_transport(
    provider: &str,
    step_id: &str,
    prompt: &str,
) -> Result<(), Box<dyn Error>> {
    // Only Copilot puts the prompt in argv (-p). Codex and builtin use stdin;
    // ACP sends a protocol message. Windows counts UTF-16 code units.
    const MAX_ARGV_PROMPT_UNITS: usize = 24_000;
    if provider == "personal.github-copilot" {
        let units = prompt.encode_utf16().count();
        if units > MAX_ARGV_PROMPT_UNITS {
            return Err(format!("workflow runtime step {step_id} prompt exceeds the {provider} command-line budget ({units} UTF-16 units, limit {MAX_ARGV_PROMPT_UNITS}): use input artifacts or a runtime with stdin/protocol input").into());
        }
    }
    Ok(())
}

fn parse_mission_report(output: &str) -> Option<Value> {
    let raw = output.trim();
    let json = if raw.starts_with("```") && raw.ends_with("```") {
        strip_code_fence(raw).unwrap_or(raw)
    } else {
        raw
    };
    serde_json::from_str::<Value>(json)
        .ok()
        .filter(|value| value.is_object() && value.get("passed").and_then(Value::as_bool).is_some())
}

pub(crate) fn parse_runtime_payload(output: &str) -> Option<Value> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 模型习惯把 JSON 包在 ``` 代码块里，这属于格式差异而不是内容错误：
    // 先剥掉围栏再解析，避免“答案正确但被判成失败”。
    serde_json::from_str::<Value>(strip_code_fence(trimmed).unwrap_or(trimmed))
        .ok()
        .filter(Value::is_object)
}

/// 去掉 ```json … ``` 围栏（含无语言标记的 ``` … ```），返回其中的内容。
fn strip_code_fence(value: &str) -> Option<&str> {
    let (opening, rest) = value.split_once('\n')?;
    if !["```", "```json", "```JSON", "```Json"].contains(&opening.trim_end_matches('\r')) {
        return None;
    }
    Some(rest.trim_end().strip_suffix("```")?.trim())
}

fn validate_runtime_output(
    package: &WorkflowPackage,
    schema: &str,
    output: &Value,
) -> Result<(), Box<dyn Error>> {
    if schema.is_empty() {
        return Ok(());
    }
    let root = package.source_root.canonicalize()?;
    let schema_path = root.join(schema).canonicalize()?;
    if !schema_path.starts_with(&root) {
        return Err("workflow runtime result schema escapes the package".into());
    }
    let schema_value: Value = serde_json::from_slice(&std::fs::read(schema_path)?)?;
    let validator = jsonschema::validator_for(&schema_value)?;
    // Preserve historical envelope schemas while allowing strict business
    // reports to keep their own schema_version and additionalProperties.
    let candidate = if validator.is_valid(output) {
        output
    } else {
        output.get("report").unwrap_or(output)
    };
    let errors = validator
        .iter_errors(candidate)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    if errors.is_empty() {
        return Ok(());
    }
    Err(format!(
        "workflow runtime result schema validation failed: {}",
        errors.join("; ")
    )
    .into())
}

fn resolve_provider(provider: &str, tool_policy: &str) -> Result<String, Box<dyn Error>> {
    let provider = provider.trim();
    if provider == crate::runtime::PROVIDER_BUILTIN {
        return Err(
            "BUILTIN_RUNTIME_RETIRED: 此工作流需要重新选择外部执行器；未自动迁移模型或工具权限"
                .into(),
        );
    }
    if provider != "auto" {
        return Ok(provider.to_string());
    }
    // 步骤要求不挂工具时，只有能强制这一点的 Runtime 才是候选。
    // 否则会出现「auto 挑中 codex，运行到一半报 cannot enforce tool_policy=none」——
    // 那是最难排查的一类失败：预检说能动、真跑才炸。
    let require_no_tools = tool_policy.trim() == "none";
    let candidate_ok = |name: &str| {
        if tool_policy.trim() == "files_only" {
            name == "himind.builtin"
        } else {
            !require_no_tools || super::runtime_supports_tool_none(name)
        }
    };

    if std::env::var("HIMIND_WORKFLOW_RUNTIME_FIXTURE").as_deref() == Ok("1")
        && candidate_ok("himind.fixture")
    {
        return Ok("himind.fixture".to_string());
    }
    if candidate_ok("personal.codex") && codex::probe().status == "ready" {
        return Ok("personal.codex".to_string());
    }
    if candidate_ok("personal.github-copilot") && copilot::probe().status == "ready" {
        return Ok("personal.github-copilot".to_string());
    }
    if require_no_tools {
        return Err(
            "no available external Runtime can enforce tool_policy=none; review the workflow tool policy explicitly"
                .into(),
        );
    }
    Err("no local AI Runtime Provider is available for runtime step".into())
}

/// 模型别名必须与解析出的 Runtime 属于同一命名空间。
///
/// 这条检查存在的意义：`himind:` 别名只有 Agent 内置 Runtime 认，`acp:` 别名
/// 只有外部 ACP 客户端认。若把两者配错，运行期的结果不是「换了个模型」，而是
/// 「这个 Runtime 上没有这个模型」——那类失败在错误信息里看起来像环境问题，
/// 实际是包写错了。所以在启动子进程之前就拒绝。
/// 从 `acp:<provider>:<model>` 里取出 `<model>`，并校验 provider 段与步骤一致。
///
/// provider 段的比对归一化：`acp:claude:...` 与步骤写 `acp.claude` 视为同一家，
/// 因为 profile id 带点、别名写法带冒号，两种都出现在包作者的自然写法里。
pub(super) fn strip_acp_model_prefix<'a>(
    provider: &str,
    model_alias: Option<&'a str>,
) -> Result<Option<&'a str>, Box<dyn Error>> {
    let Some(alias) = model_alias.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let rest = alias
        .strip_prefix("acp:")
        .ok_or_else(|| format!("acp runtime step received a non-acp model alias: {alias}"))?;
    let (alias_provider, model) = rest
        .split_once(':')
        .ok_or_else(|| format!("acp model alias requires <provider>:<model>: {alias}"))?;
    let normalize = |value: &str| {
        value
            .trim()
            .strip_prefix("acp.")
            .unwrap_or(value.trim())
            .to_ascii_lowercase()
    };
    if normalize(alias_provider) != normalize(provider) {
        return Err(format!(
            "workflow runtime {provider} cannot execute model alias {alias}: provider segment does not match the step's ACP client"
        )
        .into());
    }
    let model = model.trim();
    if model.is_empty() {
        return Err(format!("acp model alias has an empty model segment: {alias}").into());
    }
    Ok(Some(model))
}

fn enforce_model_namespace(
    provider: &str,
    model_alias: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let Some(alias) = model_alias.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let namespace = super::model_alias_namespace(alias).ok_or_else(|| {
        format!("workflow runtime model alias must start with `himind:` or `acp:` (got {alias})")
    })?;
    // 与契约层同一判据：这里复用 `model_alias_matches_provider`，避免两处规则走偏。
    super::model_alias_matches_provider(provider, alias)
        .map_err(|error| format!("workflow runtime: {error}"))?;
    Ok(())
}

/// 从 `cli:<target>:<model>` 取出要原样转给 CLI 的模型 id。
pub(super) fn strip_cli_model_prefix<'a>(alias: Option<&'a str>) -> Option<&'a str> {
    let alias = alias.map(str::trim).filter(|value| !value.is_empty())?;
    alias
        .strip_prefix("cli:")
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, model)| model.trim())
        .filter(|model| !model.is_empty())
}

/// 步骤风险等级 -> 实际需要的文件访问级别。
///
/// 只读步骤必须走 DSH 的 `read-only`：它不创建写授权，也就不要求调用方拥有
/// 目标目录的 WRITE_DAC / WRITE_OWNER。把只读步骤也按 workspace-write 跑，
/// 会让「只做审查」的任务在 ACL 受限的机器上直接失败。
///
/// 判定用白名单倒推：只有明确声明为只读的才降级，其余一律按可写处理——
/// 宁可多要权限，也不能让需要写盘的步骤静默变成只读。
fn workflow_access_for_risk(risk_level: &str) -> crate::runtime::deepseek_harness::WorkflowAccess {
    use crate::runtime::deepseek_harness::WorkflowAccess;
    match risk_level.trim().to_ascii_uppercase().as_str() {
        "READ_ONLY" | "R1" => WorkflowAccess::Read,
        _ => WorkflowAccess::Write,
    }
}

fn workflow_access_for_policy(
    risk_level: &str,
    tool_policy: &str,
) -> crate::runtime::deepseek_harness::WorkflowAccess {
    use crate::runtime::deepseek_harness::WorkflowAccess;
    match (workflow_access_for_risk(risk_level), tool_policy.trim()) {
        (WorkflowAccess::Write, "files_only") => WorkflowAccess::FilesOnly,
        (access, _) => access,
    }
}

fn workflow_access_with_permission(
    risk_level: &str,
    tool_policy: &str,
    permission_mode: &str,
) -> crate::runtime::deepseek_harness::WorkflowAccess {
    use crate::runtime::deepseek_harness::WorkflowAccess;
    match workflow_access_for_policy(risk_level, tool_policy) {
        WorkflowAccess::Write if permission_mode == "full_access" => WorkflowAccess::Full,
        access => access,
    }
}

fn acp_permission_mode<'a>(risk_level: &str, declared: &'a str) -> &'a str {
    // Mission VERIFY deliberately leaves permission_mode empty. Honor its
    // read-only risk before the ACP driver can inherit a profile/native default.
    if workflow_access_for_risk(risk_level)
        == crate::runtime::deepseek_harness::WorkflowAccess::Read
    {
        "read_only"
    } else {
        declared
    }
}

fn enforce_runtime_network_policy(
    provider: &str,
    allow_network: Option<bool>,
) -> Result<(), Box<dyn Error>> {
    // 只有显式声明 `allow_network: false` 的步骤才要求 Runtime 提供网络隔离；
    // 不声明表示作者没有提出这项约束。
    if allow_network != Some(false) || provider == "himind.fixture" {
        return Ok(());
    }
    Err(format!(
        "workflow runtime provider {provider} cannot enforce allow_network=false; configure a Runtime that advertises network isolation or explicitly allow network access"
    )
    .into())
}

/// 解析 `runtime.tool_policy` 并判断当前 Provider 能否兑现。
///
/// 只有能真正控制模型可见工具的 Provider 才允许声明 `none`：拿不到保证时
/// 直接失败，而不是让“禁用工具”退化成一句 prompt 约定。
fn enforce_runtime_tool_policy(provider: &str, tool_policy: &str) -> Result<bool, Box<dyn Error>> {
    match tool_policy.trim() {
        "" | "default" => Ok(false),
        "files_only" if provider == "himind.builtin" => Ok(false),
        "none" => {
            // 与预检共用同一份判据：预检说能跑、运行期才拒绝，是最难排查的一类失败。
            if super::runtime_supports_tool_none(provider) {
                Ok(true)
            } else {
                Err(format!(
                    "workflow runtime provider {provider} cannot enforce tool_policy=none; use a Runtime that can mount the step without model-facing tools"
                )
                .into())
            }
        }
        other => Err(format!("unsupported workflow runtime tool_policy: {other}").into()),
    }
}

fn fixture_runtime_output(
    step_id: &str,
    workspace: &str,
    input: &Value,
) -> Result<String, Box<dyn Error>> {
    let iteration = input
        .get("workflow_context")
        .and_then(|context| context.get("loops"))
        .and_then(|loops| loops.get("DEV-LOOP"))
        .and_then(|loop_state| loop_state.get("iteration"))
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if step_id.contains("REVIEW") {
        return Ok(serde_json::json!({
            "feedback": {
                "decision": if iteration >= 2 { "accepted" } else { "rejected" },
                "reason": if iteration >= 2 {
                    "fixture review accepted the current change"
                } else {
                    "fixture review requests another iteration"
                }
            }
        })
        .to_string());
    }
    // Mission verification is a deterministic host-bound fixture. It echoes
    // only identities and host checks supplied in the run input; it can never
    // turn an arbitrary implementation into a pass.
    if step_id == "VERIFY" {
        let input_checks = input
            .get("host_checks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let checks = input_checks
            .iter()
            .filter_map(|check| {
                let command = check.get("command")?.as_str()?;
                let exit_code = check.get("exit_code")?.as_i64()?;
                let digest = check.get("output_sha256")?.as_str().unwrap_or_default();
                Some(serde_json::json!({
                    "command": command,
                    "exit_code": exit_code,
                    "detail": format!("source=host; output_sha256={digest}")
                }))
            })
            .collect::<Vec<_>>();
        let host_passed = !checks.is_empty() && checks.iter().all(|check| check["exit_code"] == 0);
        let candidate = input
            .get("candidate_before")
            .cloned()
            .unwrap_or(Value::Null);
        return Ok(serde_json::json!({
            "passed": host_passed && candidate.get("candidate_id").and_then(Value::as_str).is_some_and(|value| !value.is_empty()),
            "verified_task_ids": [input.get("task_id").cloned().unwrap_or(Value::Null)],
            "plan_sha256": input.get("expected_plan_sha256").cloned().unwrap_or(Value::Null),
            "candidate": candidate,
            "checks": checks,
            "reasons": if host_passed { Vec::<String>::new() } else { vec!["host checks incomplete or failed".to_string()] }
        }).to_string());
    }
    let state_dir = std::path::Path::new(workspace).join(".himind-workflow-fixture");
    std::fs::create_dir_all(&state_dir)?;
    let relative_state_path =
        std::path::Path::new(".himind-workflow-fixture").join("development.json");
    let state_path = state_dir.join("development.json");
    let state = serde_json::json!({
        "schema_version": "workflow_runtime_fixture_state.v1",
        "step_id": step_id,
        "iteration": iteration,
        "applied_at": crate::approval::manager::unix_now(),
    });
    std::fs::write(&state_path, serde_json::to_vec_pretty(&state)?)?;
    let mut report = serde_json::json!({
        "summary": "fixture runtime applied the requested development change",
        "changes": [format!("updated {}", relative_state_path.to_string_lossy())],
        "verification": [{"name": "fixture", "status": "passed"}],
        "fixture_iteration": iteration,
        "fixture_state_path": relative_state_path.to_string_lossy(),
    });
    // The explicit fixture still has to satisfy Mission's strict final report
    // contract after its actual write succeeds. Ordinary workflow output keeps
    // its original shape; independent VERIFY remains host-bound above.
    if ["mission_id", "task_id"].iter().all(|key| {
        input
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    }) {
        report["passed"] = json!(true);
    }
    Ok(report.to_string())
}

fn resolve_workspace(template: &str, input: &Value) -> Result<String, Box<dyn Error>> {
    let template = template.trim();
    // 工作区按优先级回退：显式声明 → run 输入里的项目/工作区 → Agent 当前工作区 → Agent 目录。
    // 这样“没有可省略参数就起不来”的问题不会再把简单工作流的启动成本抬高；
    // 实际使用的目录会写进步骤输出，事后可核对。
    let explicit = if template.is_empty() {
        None
    } else if let Some(key) = template.strip_prefix("input.") {
        input.get(key).and_then(Value::as_str)
    } else if let Some(key) = template.strip_prefix("workflow_context.") {
        input
            .get("workflow_context")
            .and_then(|context| context.get(key))
            .and_then(Value::as_str)
    } else {
        Some(template)
    };
    let candidate = explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            input
                .get("project_root")
                .or_else(|| input.get("workspace_root"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            crate::extension_projects::current_workspace_path()
                .ok()
                .map(|path| path.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| {
            crate::store::paths::agent_home()
                .to_string_lossy()
                .to_string()
        });
    let workspace = process::canonical_workspace(&candidate)?;
    Ok(workspace.to_string_lossy().to_string())
}

/// A producer sees only its own declared parameters and verified material paths.
/// Never pass the launch form, parent steps, sibling reports or loop history.
fn report_prompt_input(parameters: &Value, input: &Value, artifacts: &[String]) -> Value {
    let mut selected = json!({});
    if let Some(fields) = parameters.as_object() {
        for name in fields.keys() {
            if name != "workflow_context" && name != "input_artifacts" && !name.starts_with('_') {
                selected[name] = input[name].clone();
            }
        }
    }
    for id in artifacts {
        selected["input_artifacts"][id.trim()] = input["input_artifacts"][id.trim()].clone();
    }
    selected
}

/// 去掉 `workflow_context.steps`（上游步骤输出），保留运行元数据与 input_artifacts。
///
/// 上游输出可能很大（几十 KB 的 Artifact），把它塞进提示词等于用命令行当数据通道；
/// 需要数据的步骤应该声明 `input_artifacts` 并读文件。
fn without_step_outputs(input: &Value) -> Value {
    let mut value = input.clone();
    if let Some(context) = value
        .get_mut("workflow_context")
        .and_then(Value::as_object_mut)
    {
        context.remove("steps");
    }
    value
}

/// 解析步骤实际生效的角色配置。
///
/// 角色在 package.roles 里按 ID 声明；步骤只带 ID。找不到就返回 None——
/// 允许「步骤写了角色但包没定义」的中间状态，那是渐进迁移，不该让运行失败。
fn resolve_role<'a>(
    package: &'a WorkflowPackage,
    step: &WorkflowStep,
) -> Option<&'a super::WorkflowRole> {
    let role_id = step.role_id.trim();
    if role_id.is_empty() {
        return None;
    }
    package.roles.get(role_id).filter(|role| {
        // 空配置的角色等价于「只标注负责人」，不产生任何覆盖。
        !role.brief.trim().is_empty()
            || !role.runtime_provider.trim().is_empty()
            || !role.prompt.trim().is_empty()
            || !role.tool_policy.trim().is_empty()
    })
}

/// 角色 brief 拼成提示词前缀。
///
/// 用独立段落而不是塞进 base prompt：Runtime 看到的是「你是这个角色」+「这一步要做
/// 什么」两段，角色职责不会因为步骤提示词被改而丢失。
fn role_prompt_prefix(role: &super::WorkflowRole) -> String {
    let brief = role.brief.trim();
    if brief.is_empty() {
        return String::new();
    }
    format!("【你的角色】{brief}\n\n")
}

const MISSION_FINAL_REPORT_CONTRACT: &str = "\n\nMission final response contract (host protocol):\n\
Your final response MUST be exactly one complete JSON object with a boolean \"passed\" and all other fields required by this stage, including its required evidence and identity fields. \
Do not include prose, headings, Markdown, code fences, or next-step commentary before or after that object. \
This final response format takes precedence over expert/role presentation methods and formatting suggestions in the context above. \
It does not change task scope, required checks, evidence truth, or acceptance authority. \
Report passed=false honestly when this stage's requirements are not met. \
An implementation report states readiness for separate host verification; only the assigned independent verification stage may return its scoped verification verdict. \
Never fabricate success or claim Mission-wide acceptance.";

fn build_runtime_prompt(package_id: &str, base: &str, input: &Value) -> String {
    let mut prompt = build_prompt(base, input);
    // Append after the serialized expert/task/feedback context so presentation
    // methods cannot replace Mission's machine-readable result protocol.
    if package_id.starts_with("com.himind.mission.") {
        prompt.push_str(MISSION_FINAL_REPORT_CONTRACT);
    }
    prompt
}

fn build_prompt(base: &str, input: &Value) -> String {
    let mut prompt = base.trim().to_string();
    prompt.push_str("\n\nWorkflow context (JSON):\n");
    // 紧凑 JSON：提示词最终要通过命令行传给 Runtime（Windows 整条命令行 ~32KB），
    // 缩进展开会让大 Artifact 白白多花三成体积。
    prompt.push_str(&serde_json::to_string(&redact_runtime_context(input)).unwrap_or_default());
    prompt
}

/// 无工具 Runtime 不能再通过文件工具读取 Artifact，因此由 Agent 在启动前
/// 以只读方式把声明过的 JSON Artifact 注入上下文。对科技雷达这类列表型
/// Artifact 只保留提示词真正需要的字段，避免 Windows 命令行长度上限。
fn inline_input_artifacts(input: &mut Value) -> Result<(), Box<dyn Error>> {
    const MAX_INLINE_ARTIFACT_CHARS: usize = 16_000;
    let Some(artifacts) = input
        .get_mut("input_artifacts")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    for (artifact_id, value) in artifacts.iter_mut() {
        let Some(path) = value
            .as_str()
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            continue;
        };
        let raw = std::fs::read_to_string(path).map_err(|error| {
            format!("workflow runtime cannot inline artifact {artifact_id}: {error}")
        })?;
        let parsed = serde_json::from_str::<Value>(&raw).map_err(|error| {
            format!("workflow runtime artifact {artifact_id} is not valid JSON: {error}")
        })?;
        let compact = compact_artifact_for_prompt(&parsed);
        let encoded = serde_json::to_string(&compact)?;
        if encoded.chars().count() > MAX_INLINE_ARTIFACT_CHARS {
            return Err(format!(
                "workflow runtime artifact {artifact_id} is too large for no-tools execution ({} chars, limit {}); reduce the upstream artifact or use an interactive Runtime",
                encoded.chars().count(),
                MAX_INLINE_ARTIFACT_CHARS
            )
            .into());
        }
        *value = compact;
    }
    Ok(())
}

pub(super) fn compact_artifact_for_prompt(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    // Tech Radar 快照包含 URL、主题和趋势辅助字段；这些字段对解读不是必需，
    // 且会把原本可控的 headless prompt 撑过 Windows 命令行限制。
    if let Some(entries) = object.get("entries").and_then(Value::as_array) {
        let mut result = serde_json::Map::new();
        for key in [
            "generated_at",
            "rule_version",
            "window_days",
            "domains",
            "lanes",
            "min_stars",
            "new_min_stars",
        ] {
            if let Some(value) = object.get(key) {
                result.insert(key.to_string(), value.clone());
            }
        }
        let entries = entries
            .iter()
            .map(|entry| {
                let Some(entry) = entry.as_object() else {
                    return entry.clone();
                };
                let mut compact = serde_json::Map::new();
                for key in [
                    "entry_id",
                    "full_name",
                    "description",
                    "language",
                    "stars",
                    "stars_gained",
                    "pushed_at",
                    "license",
                    "domains",
                    "lanes",
                    "is_new",
                ] {
                    if let Some(value) = entry.get(key) {
                        compact.insert(key.to_string(), value.clone());
                    }
                }
                Value::Object(compact)
            })
            .collect();
        result.insert("entries".to_string(), Value::Array(entries));
        return Value::Object(result);
    }
    value.clone()
}

fn redact_runtime_context(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    let normalized = key.to_ascii_lowercase();
                    if normalized.contains("secret")
                        || normalized.contains("password")
                        || normalized.contains("token")
                        || normalized.contains("private_key")
                        || normalized.contains("apikey")
                        || normalized.contains("api_key")
                    {
                        (key.clone(), Value::String("[redacted]".to_string()))
                    } else {
                        (key.clone(), redact_runtime_context(value))
                    }
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_runtime_context).collect()),
        _ => value.clone(),
    }
}

#[cfg(test)]
use crate::runtime::codex_transport::{codex_error_class, CodexCompletion};

fn execute_codex(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    access: crate::runtime::deepseek_harness::WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<String, Box<dyn Error>> {
    execute_codex_with_shutdown_limit(
        workspace,
        prompt,
        timeout_seconds,
        model,
        access,
        is_canceled,
        std::time::Duration::from_secs(15),
    )
}

fn execute_codex_with_shutdown_limit(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    access: crate::runtime::deepseek_harness::WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    shutdown_limit: std::time::Duration,
) -> Result<String, Box<dyn Error>> {
    execute_codex_with_resources(
        workspace,
        prompt,
        timeout_seconds,
        model,
        access,
        is_canceled,
        shutdown_limit,
        None,
    )
}

fn execute_codex_with_resources(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    access: crate::runtime::deepseek_harness::WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    shutdown_limit: std::time::Duration,
    resources: Option<&crate::mission::CheckRuntimeResources>,
) -> Result<String, Box<dyn Error>> {
    execute_codex_outcome_with_resources(
        workspace,
        prompt,
        timeout_seconds,
        model,
        access,
        is_canceled,
        shutdown_limit,
        resources,
        None,
        None,
        None,
    )
    .map(|outcome| outcome.text)
}

fn mission_codex_report_schema(package: &WorkflowPackage, input: &Value) -> Option<Value> {
    if !package.id.starts_with("com.himind.mission.") {
        return None;
    }
    let strings = json!({"type":"array","items":{"type":"string"}});
    Some(
        if input.get("candidate_before").is_some() && input.get("host_checks").is_some() {
            json!({"type":"object","additionalProperties":false,
            "required":["passed","verified_task_ids","plan_sha256","candidate","checks","reasons"],
            "properties":{
                "passed":{"type":"boolean"},"verified_task_ids":strings,
                "plan_sha256":{"type":"string"},
                "candidate":{"type":"object","additionalProperties":false,
                    "required":["candidate_id","commit_sha","tree_digest","status_digest"],
                    "properties":{"candidate_id":{"type":"string"},"commit_sha":{"type":"string"},
                        "tree_digest":{"type":"string"},"status_digest":{"type":"string"}}},
                "checks":{"type":"array","items":{"type":"object","additionalProperties":false,
                    "required":["command","exit_code","detail"],
                    "properties":{"command":{"type":"string"},"exit_code":{"type":"integer"},"detail":{"type":"string"}}}},
                "reasons":strings}})
        } else {
            json!({"type":"object","additionalProperties":false,
            "required":["passed","summary","evidence"],
            "properties":{"passed":{"type":"boolean"},"summary":{"type":"string"},"evidence":strings}})
        },
    )
}

fn execute_codex_outcome_with_resources(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    access: crate::runtime::deepseek_harness::WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    shutdown_limit: std::time::Duration,
    resources: Option<&crate::mission::CheckRuntimeResources>,
    run_identity: Option<&str>,
    output_schema: Option<&Value>,
    executor: Option<&super::runner::WorkflowExecutorContext>,
) -> Result<crate::runtime::codex_transport::CodexOutcome, Box<dyn Error>> {
    let installation = codex::resolve_codex_installation_with_cancel(is_canceled)?;
    let sandbox = codex_workflow_sandbox(access)?;
    let approval = crate::runtime::codex_policy::approval_policy();
    let model = model.map(str::trim).filter(|value| !value.is_empty());
    let observed = executor
        .map(
            |executor| -> Result<
                crate::store::local_runs::session_executor::SessionExecutorBinding,
                Box<dyn Error>,
            > {
                use crate::store::local_runs::session_executor::*;
                use sha2::Digest;
                // Stable invocation contract only. Native personal config is opaque;
                // random output paths and per-attempt resource ports are not installs.
                let workspace = std::path::Path::new(workspace).canonicalize()?;
                let binding = SessionExecutorBinding {
                    schema_version: BindingSchema::V1,
                    instance: ExecutorInstance {
                        provider_id: "personal.codex".into(),
                        instance_id: "personal.codex".into(),
                        execution_type: ExecutionType::Cli,
                        configuration_source: "codex_workflow_cli".into(),
                        configuration_sha256: format!(
                            "{:x}",
                            sha2::Sha256::digest(serde_json::to_vec(&(
                                "codex_workflow_cli.v1",
                                &workspace,
                                sandbox,
                                approval,
                                model,
                                output_schema
                            ))?)
                        ),
                        executable: installation.executable.path().to_owned(),
                        executable_sha256: installation.executable.sha256().into(),
                        executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
                    },
                    version: ExecutorVersion {
                        configured: None,
                        reported_name: None,
                        reported_version: Some(installation.version.trim().into()),
                        source: Some(VersionSource::CliVersion),
                    },
                    observed_at: chrono::Utc::now().to_rfc3339(),
                };
                executor.observe(&binding, false).map_err(Into::into)
            },
        )
        .transpose()?;
    let (prompt, review_invocation) = match (executor, observed.as_ref()) {
        (Some(executor), Some(binding)) => executor.review_prompt(
            prompt,
            binding,
            super::ReviewInvocation::Codex {
                model,
                sandbox,
                approval,
            },
        )?,
        _ => (prompt.to_owned(), None),
    };
    let result_path = process::safe_temp_path(
        &format!("workflow-codex-{}", rand::random::<u64>()),
        "result.txt",
    )?;
    process::remove_file_if_present(&result_path);
    let schema_path = result_path.with_extension("schema.json");
    let mut command = codex::standalone_command(installation.executable.path());
    command.args(["-C", workspace, "-s", sandbox, "-a", approval]);
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    command
        .args([
            "exec",
            "--json",
            "--color",
            "never",
            "--skip-git-repo-check",
            "-o",
        ])
        .arg(&result_path);
    if output_schema.is_some() {
        command.arg("--output-schema").arg(&schema_path);
    }
    command
        .arg("-")
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(resources) = resources {
        resources.apply(&mut command)?;
    }
    process::remove_himind_secret_environment(&mut command);
    process::configure_hidden_process(&mut command);
    if let Some(schema) = output_schema {
        crate::store::atomic_file::atomic_write(&schema_path, &serde_json::to_vec(schema)?)?;
    }
    let launch_checked = std::cell::Cell::new(false);
    let guarded_cancel = || -> Result<bool, Box<dyn Error>> {
        if is_canceled()? {
            return Ok(true);
        }
        // Recheck the same file and live original lease at the transport's
        // prelaunch callback, without rehashing the launcher on every poll.
        if !launch_checked.get() {
            installation
                .executable
                .validate()
                .map_err(|_| "CODEX_EXECUTABLE_CHANGED")?;
            if let (Some(executor), Some(binding)) = (executor, observed.as_ref()) {
                executor.observe(binding, false)?;
            }
            launch_checked.set(true);
        }
        Ok(false)
    };
    let outcome = crate::runtime::codex_transport::execute(
        &mut command,
        &prompt,
        &result_path,
        timeout_seconds,
        &guarded_cancel,
        shutdown_limit,
        run_identity.unwrap_or(
            result_path
                .to_str()
                .ok_or("Codex result identity is not UTF-8")?,
        ),
        "",
    );
    process::remove_file_if_present(&result_path);
    if output_schema.is_some() {
        process::remove_file_if_present(&schema_path);
    }
    match outcome {
        Ok(mut outcome) => {
            outcome.version = installation.version.trim().to_string();
            if let Some(observation) = review_invocation {
                outcome
                    .execution_provenance
                    .get_or_insert_with(|| json!({}))["current_review_invocation"] = observation;
            }
            Ok(outcome)
        }
        Err(error) => {
            match error.downcast::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>() {
                Ok(mut failure) => {
                    if let Some(observation) = review_invocation {
                        failure.provenance.get_or_insert_with(|| json!({}))
                            ["current_review_invocation"] = observation;
                    }
                    Err(failure)
                }
                Err(error) => Err(error),
            }
        }
    }
}

pub(crate) fn execute_readonly_codex(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    run_id: &str,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<crate::runtime::codex_transport::CodexOutcome, Box<dyn Error>> {
    execute_codex_outcome_with_resources(
        workspace,
        prompt,
        timeout_seconds,
        model,
        crate::runtime::deepseek_harness::WorkflowAccess::Read,
        is_canceled,
        std::time::Duration::from_secs(15),
        None,
        Some(run_id),
        None,
        None,
    )
}

fn codex_workflow_sandbox(
    access: crate::runtime::deepseek_harness::WorkflowAccess,
) -> Result<&'static str, Box<dyn Error>> {
    use crate::runtime::{codex_policy::Sandbox, deepseek_harness::WorkflowAccess};
    Ok(match access {
        WorkflowAccess::Read => Sandbox::ReadOnly,
        WorkflowAccess::Write => Sandbox::WorkspaceWrite,
        WorkflowAccess::Full => Sandbox::FullAccess,
        WorkflowAccess::FilesOnly => return Err("Codex cannot enforce files_only access".into()),
    }
    .cli_sandbox())
}

fn execute_copilot(
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    model: Option<&str>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<String, Box<dyn Error>> {
    let (executable, _) = copilot::resolve_copilot_executable()?;
    let mut command = Command::new(executable);
    command.args(["-p", prompt, "-s", "--no-ask-user", "--allow-all-tools"]);
    if let Some(model) = model.map(str::trim).filter(|value| !value.is_empty()) {
        command.arg("--model").arg(model);
    }
    command
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process::remove_himind_secret_environment(&mut command);
    process::configure_hidden_process(&mut command);
    let (mut child, _tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)?;
    let stdout = child.stdout.take().map(process::capture_output);
    let stderr = child.stderr.take().map(process::capture_output);
    let status = process::wait_for_child_with_timeout_and_cancel(
        &mut child,
        "HIMIND_GITHUB_COPILOT_TIMEOUT_SECONDS",
        timeout_seconds,
        "GitHub Copilot workflow runtime",
        || is_canceled(),
    )?;
    drop(_tree);
    let stdout = process::join_output(stdout);
    let stderr = process::join_output(stderr);
    if !status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        return Err(format!(
            "GitHub Copilot runtime step failed: {}",
            process::summarize_output(detail.trim(), RUNTIME_OUTPUT_LIMIT)
        )
        .into());
    }
    Ok(process::summarize_output(
        stdout.trim(),
        RUNTIME_OUTPUT_LIMIT,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_native_failure_routes_only_original_observed_post_dispatch_identity() {
        for provider in ["acp.opencode", "acp.claude", "acp.deepseek-harness"] {
            let binding =
                crate::runtime::acp::workflow_events::Binding::new(provider, "run", "STEP", 2)
                    .unwrap();
            for (dispatched, observed, native) in [
                (false, true, true),
                (true, false, true),
                (true, true, false),
                (true, true, true),
            ] {
                let error = acp_workflow_failure(
                    provider,
                    Box::new(crate::runtime::acp::AcpWorkflowFailure {
                        message: "original transport failure".into(),
                        prompt_dispatched: dispatched,
                        session_id: Some("original-session".into()),
                        native_events: Some(json!({"last_sequence":2})),
                        usage: None,
                        installation: Some(
                            json!({"schema_version":"runtime_launch.v1","instance_id":provider,"executable":"synthetic-original.exe"}),
                        ),
                    }),
                    observed.then_some(&binding),
                    native,
                );
                assert_eq!(error.to_string(), "original transport failure");
                let report = if dispatched && observed && native {
                    let held = error.downcast_ref::<NativeDeliveryUncertain>().unwrap();
                    assert_eq!(held.provider, provider);
                    assert_eq!(held.identity, "run:STEP:2");
                    &held.failure
                } else {
                    assert!(!error.is::<NativeDeliveryUncertain>());
                    error
                        .downcast_ref::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
                        .unwrap()
                };
                let facts = report.provenance.as_ref().unwrap();
                assert_eq!(facts["prompt_dispatched"], dispatched);
                assert_eq!(facts["session_id"], "original-session");
                assert_eq!(facts["native_events"]["last_sequence"], 2);
                assert_eq!(facts["installation"]["instance_id"], provider);
                assert_eq!(
                    facts["installation"]["executable"],
                    "synthetic-original.exe"
                );
                assert_eq!(facts["native_stop_proven"], false);
                assert_eq!(facts["automatic_retry_allowed"], false);
            }
        }
        let error = acp_workflow_failure("acp.opencode", "preprocess failure".into(), None, true);
        assert_eq!(error.to_string(), "preprocess failure");
        assert!(!error.is::<NativeDeliveryUncertain>());
    }

    #[cfg(windows)]
    #[test]
    fn acp_event_binding_uses_original_runner_attempt_and_role_provider_before_transport() {
        use crate::store::local_runs::LocalRunLedger;
        use crate::workflow::{WorkflowRunner, WorkflowStepExecutor};
        struct Inspect;
        impl WorkflowStepExecutor for Inspect {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("runner must supply its host-held attempt");
            }
            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let provider = declared_acp_provider(package, step).unwrap();
                let ledger = LocalRunLedger::open_default()?;
                let active = attempt.require_active(&ledger, package, step, input)?;
                assert_eq!(active.runtime_provider, "personal.codex");
                assert_eq!(active.steps[0].runtime_provider, provider);
                let binding =
                    acp_observation_binding(provider, package, step, input, Some(attempt))?
                        .unwrap();
                assert_eq!(binding.provider, provider);
                assert_eq!(binding.identity, format!("{}:STEP:1", active.run_id));
                // Merely constructing the locator must never create a journal.
                assert!(!crate::store::paths::agent_home()
                    .join("acp-native-events")
                    .exists());
                for (pointer, value) in [
                    ("/workflow_context/runtime_attempt", json!(2)),
                    ("/workflow_context/run/run_id", json!("foreign-run")),
                ] {
                    let mut substituted = input.clone();
                    *substituted.pointer_mut(pointer).unwrap() = value;
                    assert!(acp_observation_binding(
                        provider,
                        package,
                        step,
                        &substituted,
                        Some(attempt)
                    )
                    .is_err());
                }
                let other = if provider == "acp.opencode" {
                    "acp.claude"
                } else {
                    "acp.opencode"
                };
                assert!(
                    acp_observation_binding(other, package, step, input, Some(attempt)).is_err()
                );
                assert!(acp_observation_binding(provider, package, step, input, None)?.is_none());
                let db = rusqlite::Connection::open(ledger.path())?;
                let expiry: i64 = db.query_row(
                    "SELECT expires_at FROM local_run_leases WHERE run_id=?1",
                    [&active.run_id],
                    |row| row.get(0),
                )?;
                db.execute(
                    "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                    [&active.run_id],
                )?;
                assert!(
                    acp_observation_binding(provider, package, step, input, Some(attempt)).is_err()
                );
                db.execute(
                    "UPDATE local_run_leases SET expires_at=?2 WHERE run_id=?1",
                    rusqlite::params![active.run_id, expiry],
                )?;
                WorkflowRunner::with_ledger(ledger).cancel(active, "fixture cancellation")?;
                assert!(
                    acp_observation_binding(provider, package, step, input, Some(attempt)).is_err()
                );
                Ok(WorkflowStepExecution::output(Value::Null))
            }
        }
        let _lock = crate::store::paths::test_env_lock();
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        for (index, provider) in ["acp.opencode", "acp.claude"].iter().enumerate() {
            let role = super::super::WorkflowRole {
                runtime_provider: (*provider).into(),
                ..Default::default()
            };
            let mut package = role_package(&[("worker", role)]);
            package.supported_runtimes = vec!["personal.codex".into(), (*provider).into()];
            package.steps = vec![role_step(
                "worker",
                "personal.codex",
                "default",
                "Synthetic inspection only",
            )];
            let ledger = LocalRunLedger::open_default().unwrap();
            let runner = WorkflowRunner::with_ledger(ledger);
            let input = json!({});
            let run = runner
                .start("fixture", &package, &format!("acp-bound-{index}"), &input)
                .unwrap();
            let outcome = runner.run_ready(&package, run, &input, &Inspect).unwrap();
            assert_eq!(
                outcome.run.status,
                crate::agent_core_contracts::LocalRunStatus::Canceled
            );
        }
        let package = role_package(&[]);
        assert_eq!(
            declared_acp_provider(
                &package,
                &role_step("", " acp.opencode ", "default", "fixture")
            ),
            Some("acp.opencode")
        );
        assert_eq!(
            declared_acp_provider(&package, &role_step("", "auto", "default", "fixture")),
            None
        );
    }

    #[test]
    fn executor_prompt_transport_and_strict_payload() {
        let prompt = "中文😀\"$()\\shell\n".repeat(9000);
        assert!(prompt.encode_utf16().count() > 32767);
        for provider in ["personal.codex", "himind.builtin", "acp.claude"] {
            validate_prompt_transport(provider, "step", &prompt).unwrap();
        }
        assert!(validate_prompt_transport("personal.github-copilot", "step", &prompt).is_err());
        for bad in [
            "{\"passed\":false,\"details\":\n{\"passed\":true}",
            "```json\n{\"passed\":true}\n```\ntrailing",
            "prefix\n{\"passed\":true}",
        ] {
            assert!(parse_runtime_payload(bad).is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn workflow_codex_original_attempt_pins_custom_ledger_before_exec_and_refuses_drift() {
        use crate::store::local_runs::{session_executor::VersionSource, LocalRunLedger};
        use crate::workflow::{WorkflowRunner, WorkflowStepExecutor};
        use std::io::Write;
        struct Inspect {
            mode: &'static str,
            ledger: LocalRunLedger,
        }
        impl WorkflowStepExecutor for Inspect {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("original Runner reservation required")
            }
            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let run = attempt.require_active(&self.ledger, package, step, input)?;
                let workspace =
                    std::path::Path::new(&step.runtime.as_ref().unwrap().workspace_path);
                let file =
                    std::path::PathBuf::from(std::env::var_os("HIMIND_CODEX_EXECUTABLE").unwrap());
                let root = file.parent().unwrap().parent().unwrap();
                let connection = rusqlite::Connection::open(self.ledger.path())?;
                if self.mode == "storage" {
                    connection.execute_batch("CREATE TRIGGER reject_executor BEFORE INSERT ON workflow_step_executors BEGIN SELECT RAISE(ABORT,'synthetic storage failure'); END;")?;
                }
                let mutated = std::cell::Cell::new(false);
                let canceled = || -> Result<bool, Box<dyn Error>> {
                    if self.mode.ends_with("before-spawn")
                        && !mutated.get()
                        && self
                            .ledger
                            .workflow_executor_binding(&run.run_id, &step.id)?
                            .is_some()
                    {
                        if self.mode == "file-before-spawn" {
                            std::fs::OpenOptions::new()
                                .append(true)
                                .open(&file)?
                                .write_all(b"changed")?;
                        } else {
                            connection.execute(
                                "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                                [&run.run_id],
                            )?;
                        }
                        mutated.set(true);
                    }
                    Ok(false)
                };
                let execute = |step: &WorkflowStep| {
                    execute_runtime_step_with_mission_lease(
                        package,
                        step,
                        input,
                        None,
                        &canceled,
                        None,
                        None,
                        Some(attempt),
                    )
                };
                if self.mode == "auto-runner-retry"
                    && run
                        .steps
                        .iter()
                        .any(|row| row.step_id == step.id && row.attempt == 2)
                {
                    assert_eq!(
                        run.steps.iter().find(|row| row.step_id == step.id).unwrap().runtime_provider,
                        "personal.codex",
                        "R374-F1: auto retry must retain the original bound provider before execution"
                    );
                    let original = self
                        .ledger
                        .workflow_executor_binding(&run.run_id, &step.id)?
                        .unwrap();
                    let error = execute(step)
                        .err()
                        .expect("missing original Codex must fail closed")
                        .to_string();
                    assert!(error.contains("CODEX_EXECUTABLE_UNAVAILABLE"), "{error}");
                    assert_eq!(
                        self.ledger
                            .workflow_executor_binding(&run.run_id, &step.id)?,
                        Some(original)
                    );
                    return Err(error.into());
                }
                let first = execute(step);
                if self.mode == "storage" || self.mode.ends_with("before-spawn") {
                    let error = first.err().expect("must refuse before work").to_string();
                    assert!(
                        error.contains(match self.mode {
                            "storage" => "synthetic storage failure",
                            "file-before-spawn" => "CODEX_EXECUTABLE_CHANGED",
                            _ => "WORKFLOW_EXECUTOR_LIVE_ATTEMPT_REQUIRED",
                        }),
                        "{}: {error}",
                        self.mode
                    );
                    assert!(!workspace.join("provider.invocations").exists());
                    if self.mode == "storage" {
                        assert!(self
                            .ledger
                            .workflow_executor_binding(&run.run_id, &step.id)?
                            .is_none());
                    } else {
                        assert!(mutated.get());
                    }
                    connection.execute(
                        "UPDATE local_run_leases SET expires_at=?2 WHERE run_id=?1",
                        rusqlite::params![run.run_id, chrono::Utc::now().timestamp() + 300],
                    )?;
                    return Err(error.into());
                }
                let first = first?;
                let original = self
                    .ledger
                    .workflow_executor_binding(&run.run_id, &step.id)?
                    .unwrap();
                assert_eq!(original.instance.executable, file.canonicalize()?);
                assert_eq!(original.instance.instance_id, "personal.codex");
                assert_eq!(original.version.source, Some(VersionSource::CliVersion));
                assert_eq!(
                    original.version.reported_version.as_deref(),
                    Some("codex-cli 0.167.0-fixture")
                );
                assert!(LocalRunLedger::open_default()?
                    .workflow_executor_binding(&run.run_id, &step.id)?
                    .is_none());
                if self.mode == "review" {
                    let observation =
                        &first.output["codex"]["candidate_policy"]["current_review_invocation"];
                    assert_eq!(observation["run_id"], run.run_id);
                    assert_eq!(observation["step_id"], "VERIFY");
                    assert_eq!(observation["attempt"], 1);
                    assert_eq!(
                        observation["executor_binding"],
                        serde_json::to_value(&original)?
                    );
                    assert_eq!(
                        observation["selection"]["selected_model"],
                        "selected-review-model"
                    );
                    assert_eq!(observation["selection"]["sandbox_mode"], "read-only");
                    let prompt = std::fs::read_to_string(workspace.join("provider.prompt"))?;
                    assert!(prompt.contains(&serde_json::to_string(observation)?));
                }
                if self.mode == "auto-runner-retry" {
                    return Ok(first);
                }
                let mut changed_step = step.clone();
                match self.mode {
                    "path" => {
                        let other = workspace.join("other.exe");
                        std::fs::copy(&file, &other)?;
                        std::env::set_var("HIMIND_CODEX_EXECUTABLE", other);
                    }
                    "launcher" => std::fs::OpenOptions::new()
                        .append(true)
                        .open(&file)?
                        .write_all(b"changed")?,
                    "version" => {
                        std::fs::write(root.join("version.txt"), "codex-cli 0.168.0-fixture")?
                    }
                    "configuration" => {
                        changed_step.runtime.as_mut().unwrap().model = "cli:codex:other".into()
                    }
                    "provider" => {
                        changed_step.runtime.as_mut().unwrap().provider =
                            "personal.github-copilot".into()
                    }
                    "ai-service" => {
                        changed_step.runtime.as_mut().unwrap().provider =
                            super::super::ai_service::PROVIDER.into()
                    }
                    "auto-missing" => {
                        std::env::set_var("HIMIND_CODEX_EXECUTABLE", workspace.join("missing.exe"))
                    }
                    "lease" => {
                        connection.execute(
                            "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                            [&run.run_id],
                        )?;
                    }
                    _ => {}
                }
                let error = execute(&changed_step)
                    .err()
                    .expect("must not repeat work")
                    .to_string();
                assert!(
                    error.contains(match self.mode {
                        "review" | "replay" | "mixed" | "auto" =>
                            "refusing duplicate provider execution",
                        "auto-missing" => "CODEX_EXECUTABLE_UNAVAILABLE",
                        "lease" => "WORKFLOW_ACTIVE_ATTEMPT_LEASE_REQUIRED",
                        _ => "WORKFLOW_EXECUTOR_BINDING_CONFLICT",
                    }),
                    "{}: {error}",
                    self.mode
                );
                assert_eq!(
                    std::fs::read_to_string(workspace.join("provider.invocations"))?
                        .lines()
                        .count(),
                    1
                );
                assert_eq!(
                    self.ledger
                        .workflow_executor_binding(&run.run_id, &step.id)?,
                    Some(original)
                );
                connection.execute(
                    "UPDATE local_run_leases SET expires_at=?2 WHERE run_id=?1",
                    rusqlite::params![run.run_id, chrono::Utc::now().timestamp() + 300],
                )?;
                Ok(first)
            }
        }
        let _lock = crate::store::paths::test_env_lock();
        let env = crate::runtime::process::codex_test_support::Environment::new();
        struct RestoreCopilot(Option<std::ffi::OsString>);
        impl Drop for RestoreCopilot {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("HIMIND_GITHUB_COPILOT_EXECUTABLE", value),
                    None => std::env::remove_var("HIMIND_GITHUB_COPILOT_EXECUTABLE"),
                }
            }
        }
        let _restore_copilot = RestoreCopilot(std::env::var_os("HIMIND_GITHUB_COPILOT_EXECUTABLE"));
        let source = env.root.join("binding-cli.rs");
        std::fs::write(&source, r##"
use std::{env,fs,io::{Read,Write}};
fn main(){
 let args:Vec<String>=env::args().collect();
 if args.iter().any(|a|a=="help" || a=="--help"){
  fs::write(env::current_exe().unwrap().parent().unwrap().join("copilot.probed"),b"probe").unwrap();
  println!("GitHub Copilot -p -s --no-ask-user --allow-all-tools");return;
 }
 if args.iter().any(|a|a=="--version"){
  let root=std::path::PathBuf::from(env::var_os("HIMIND_AGENT_HOME").unwrap()).parent().unwrap().to_path_buf();
  println!("{}",fs::read_to_string(root.join("version.txt")).unwrap());return;
 }
 let root=env::current_dir().unwrap();
 writeln!(fs::OpenOptions::new().append(true).create(true).open(root.join("provider.invocations")).unwrap(),"exec").unwrap();
 let mut input=String::new();std::io::stdin().read_to_string(&mut input).unwrap();fs::write(root.join("provider.prompt"),&input).unwrap();
 let result=&args.windows(2).find(|a|a[0]=="-o").unwrap()[1];fs::write(result,"{\"passed\":true}").unwrap();
 let session=root.file_name().unwrap().to_string_lossy();
 println!("{{\"type\":\"thread.started\",\"thread_id\":\"binding-fixture-{session}\"}}");
 println!("{{\"type\":\"item.completed\",\"item\":{{\"id\":\"final\",\"type\":\"agent_message\",\"text\":\"{{\\\"passed\\\":true}}\"}}}}");
 println!("{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}");
}
"##).unwrap();
        let binary = env.root.join("synthetic.exe");
        let output = process::hidden_command("rustc")
            .arg(&source)
            .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for mode in [
            "review",
            "replay",
            "mixed",
            "auto",
            "auto-missing",
            "storage",
            "path",
            "launcher",
            "version",
            "configuration",
            "provider",
            "ai-service",
            "lease",
            "file-before-spawn",
            "lease-before-spawn",
            "auto-runner-retry",
        ] {
            let workspace = env.root.join(mode);
            std::fs::create_dir_all(&workspace).unwrap();
            let file = workspace.join("Codex 测试 launcher.exe");
            std::fs::copy(&binary, &file).unwrap();
            std::env::set_var("HIMIND_CODEX_EXECUTABLE", &file);
            std::fs::write(env.root.join("version.txt"), "codex-cli 0.167.0-fixture").unwrap();
            let ledger = LocalRunLedger::new(workspace.join("original.sqlite3"));
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let mut package = role_package(&[]);
            let mut step = role_step("", "personal.codex", "default", "Synthetic CLI only");
            if mode == "review" {
                package.id = "com.himind.mission.verify.synthetic-current-review".into();
                step.id = "VERIFY".into();
                step.risk_level = "read_only".into();
                step.runtime.as_mut().unwrap().model = "cli:codex:selected-review-model".into();
            }
            if mode.starts_with("auto") {
                step.runtime.as_mut().unwrap().provider = "auto".into();
            }
            step.runtime.as_mut().unwrap().workspace_path =
                workspace.to_string_lossy().into_owned();
            package.supported_runtimes = if mode == "mixed" || mode.starts_with("auto") {
                vec!["personal.github-copilot".into(), "personal.codex".into()]
            } else {
                vec!["personal.codex".into()]
            };
            package.steps = vec![step];
            if mode == "auto-runner-retry" {
                package.steps[0].on_failure = "continue".into();
                let mut approve = package.steps[0].clone();
                approve.id = "APPROVE".into();
                approve.kind = "manual".into();
                approve.capability_id.clear();
                approve.runtime = None;
                approve.approval_required = true;
                approve.risk_level = "R3".into();
                approve.on_failure.clear();
                approve.depends_on = vec![package.steps[0].id.clone()];
                package.steps.push(approve);
            }
            let input = json!({});
            let run = runner
                .start(
                    "fixture",
                    &package,
                    &format!("codex-binding-{mode}"),
                    &input,
                )
                .unwrap();
            let outcome = runner
                .run_ready(
                    &package,
                    run,
                    &input,
                    &Inspect {
                        mode,
                        ledger: ledger.clone(),
                    },
                )
                .unwrap();
            assert_eq!(
                outcome.run.status,
                if mode == "storage" || mode.ends_with("before-spawn") {
                    crate::agent_core_contracts::LocalRunStatus::Failed
                } else if mode == "auto-runner-retry" {
                    crate::agent_core_contracts::LocalRunStatus::Waiting
                } else {
                    crate::agent_core_contracts::LocalRunStatus::Succeeded
                },
                "{mode}: {:?}",
                outcome.run
            );
            if mode == "auto-runner-retry" {
                let step_id = &package.steps[0].id;
                let original = ledger
                    .workflow_executor_binding(&outcome.run.run_id, step_id)
                    .unwrap()
                    .unwrap();
                let copilot = workspace.join("synthetic-copilot.exe");
                std::fs::copy(&binary, &copilot).unwrap();
                std::env::set_var("HIMIND_CODEX_EXECUTABLE", workspace.join("missing.exe"));
                std::env::set_var("HIMIND_GITHUB_COPILOT_EXECUTABLE", &copilot);
                assert_eq!(
                    resolve_provider("auto", "default").unwrap(),
                    "personal.github-copilot"
                );
                std::fs::remove_file(workspace.join("copilot.probed")).unwrap();
                let retry = runner.retry_step(outcome.run, step_id).unwrap();
                let reopened = WorkflowRunner::with_ledger(LocalRunLedger::new(ledger.path()));
                let retried = reopened
                    .run_ready(
                        &package,
                        retry,
                        &input,
                        &Inspect {
                            mode,
                            ledger: ledger.clone(),
                        },
                    )
                    .unwrap();
                assert_eq!(
                    retried.run.status,
                    crate::agent_core_contracts::LocalRunStatus::Waiting
                );
                assert_eq!(retried.run.steps[0].attempt, 2);
                assert_eq!(retried.run.steps[0].runtime_provider, "personal.codex");
                assert!(retried.run.steps[0]
                    .error
                    .contains("CODEX_EXECUTABLE_UNAVAILABLE"));
                assert_eq!(
                    ledger
                        .workflow_executor_binding(&retried.run.run_id, step_id)
                        .unwrap(),
                    Some(original)
                );
                let records =
                    serde_json::to_value(ledger.workflow_executor_records(&retried.run)).unwrap();
                assert_eq!(records[step_id]["state"], "bound");
                assert_eq!(
                    std::fs::read_to_string(workspace.join("provider.invocations"))
                        .unwrap()
                        .lines()
                        .count(),
                    1
                );
                assert!(
                    !workspace.join("copilot.probed").exists(),
                    "bound retry must not probe an alternative provider"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn workflow_acp_original_attempt_pins_custom_profile_before_spawn_and_peer_before_new_session()
    {
        use crate::store::local_runs::LocalRunLedger;
        use crate::workflow::{WorkflowRunner, WorkflowStepExecutor};
        fn provider(mode: &str) -> &'static str {
            match mode {
                "unsupported" | "custom-ledger-claude" => "acp.claude",
                "selected-opencode" | "selected-opencode-invalid" | "custom-ledger-opencode" => {
                    "acp.opencode"
                }
                _ => "acp.workflow-binding-test",
            }
        }
        struct Inspect {
            mode: &'static str,
            ledger: LocalRunLedger,
        }
        impl WorkflowStepExecutor for Inspect {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("original host attempt required");
            }
            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let ledger = self.ledger.clone();
                let run = attempt.require_active(&ledger, package, step, input)?;
                let workspace =
                    std::path::Path::new(&step.runtime.as_ref().unwrap().workspace_path);
                let provider = provider(self.mode);
                assert_eq!(run.steps[0].runtime_provider, provider);
                assert!(ledger
                    .workflow_executor_binding(&run.run_id, &step.id)?
                    .is_none());
                let execute = || {
                    execute_runtime_step_with_mission_lease(
                        package,
                        step,
                        input,
                        None,
                        &|| Ok(false),
                        None,
                        None,
                        Some(attempt),
                    )
                };
                if self.mode == "storage" {
                    let connection = rusqlite::Connection::open(ledger.path())?;
                    connection.execute_batch("CREATE TRIGGER reject_executor BEFORE INSERT ON workflow_step_executors BEGIN SELECT RAISE(ABORT,'synthetic storage failure'); END;")?;
                    assert!(execute()
                        .unwrap_err()
                        .to_string()
                        .contains("synthetic storage failure"));
                    assert!(!workspace.join("methods.jsonl").exists());
                    connection.execute_batch("DROP TRIGGER reject_executor")?;
                }
                if self.mode == "selected-opencode-invalid" {
                    let error = execute().unwrap_err();
                    assert!(
                        error
                            .to_string()
                            .contains("OPENCODE_NATIVE_EXECUTABLE_REQUIRED"),
                        "{error}"
                    );
                    assert!(!workspace.join("methods.jsonl").exists());
                    assert!(ledger
                        .workflow_executor_binding(&run.run_id, &step.id)?
                        .is_none());
                    return Err(error);
                }
                if self.mode == "unsupported" {
                    let error = execute().unwrap_err();
                    assert!(
                        error.to_string().contains("ACP_CLAUDE_ADAPTER_UNSUPPORTED"),
                        "{error}"
                    );
                    let retained = ledger
                        .workflow_executor_binding(&run.run_id, &step.id)?
                        .unwrap();
                    assert_eq!(
                        retained.version.reported_name.as_deref(),
                        Some("Synthetic ACP")
                    );
                    assert_eq!(
                        retained.version.reported_version.as_deref(),
                        Some("peer-one")
                    );
                    let methods = std::fs::read_to_string(workspace.join("methods.jsonl"))?;
                    assert_eq!(methods.lines().collect::<Vec<_>>(), vec!["initialize"]);
                    return Err(error);
                }
                let original = execute()?;
                let bound = ledger
                    .workflow_executor_binding(&run.run_id, &step.id)?
                    .unwrap();
                assert_eq!(bound.instance.provider_id, provider);
                if self.mode == "review" {
                    let observation =
                        &original.output["acp"]["installation"]["current_review_invocation"];
                    assert_eq!(observation["run_id"], run.run_id);
                    assert_eq!(
                        observation["executor_binding"],
                        serde_json::to_value(&bound)?
                    );
                    assert_eq!(
                        observation["executor_binding"]["version"]["reported_version"],
                        "peer-one"
                    );
                    assert_eq!(
                        observation["stage"],
                        "after_acp_configuration_before_prompt"
                    );
                    assert_eq!(observation["selection"]["selected_model"], "fixture-model");
                    assert_eq!(observation["selection"]["permission_policy"], "deny");
                    let prompt = std::fs::read_to_string(workspace.join("provider.prompt"))?;
                    assert!(prompt.contains(&serde_json::to_string(observation)?));
                }
                assert_eq!(
                    bound.instance.instance_id,
                    if self.mode == "selected-opencode" {
                        "acp.selected-opencode"
                    } else {
                        provider
                    }
                );
                if self.mode == "selected-opencode" {
                    assert_eq!(
                        original.output["acp"]["installation"]["instance_id"],
                        "acp.selected-opencode"
                    );
                }
                assert!(bound.instance.executable.is_absolute());
                assert_eq!(
                    bound.version.reported_version.as_deref(),
                    if self.mode == "unknown" {
                        None
                    } else {
                        Some("peer-one")
                    }
                );
                let initial = std::fs::read_to_string(workspace.join("methods.jsonl"))?;
                assert_eq!(
                    initial
                        .lines()
                        .filter(|line| *line == "session/prompt")
                        .count(),
                    1
                );
                match self.mode {
                    "selected-opencode" => {
                        std::env::set_var("HIMIND_ACP_STDIO_PROFILES_JSON", "{}")
                    }
                    "configuration" => {
                        let mut profiles: Value = serde_json::from_str(&std::env::var(
                            "HIMIND_ACP_STDIO_PROFILES_JSON",
                        )?)?;
                        profiles["workflow-binding-test"]["version"] =
                            json!("changed-configured-version");
                        std::env::set_var("HIMIND_ACP_STDIO_PROFILES_JSON", profiles.to_string());
                    }
                    "peer" => std::fs::write(workspace.join("peer-version.txt"), "peer-two")?,
                    "lease" => {
                        rusqlite::Connection::open(ledger.path())?.execute(
                            "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                            [&run.run_id],
                        )?;
                    }
                    _ => return Ok(original),
                }
                let error = execute().unwrap_err().to_string();
                assert!(
                    error.contains(if self.mode == "selected-opencode" {
                        "OPENCODE_PROFILE_UNAVAILABLE"
                    } else if self.mode == "lease" {
                        "WORKFLOW_ACTIVE_ATTEMPT_LEASE_REQUIRED"
                    } else {
                        "WORKFLOW_EXECUTOR_BINDING_CONFLICT"
                    }),
                    "{error}"
                );
                let methods = std::fs::read_to_string(workspace.join("methods.jsonl"))?;
                assert_eq!(
                    methods
                        .lines()
                        .filter(|line| *line == "session/new")
                        .count(),
                    1
                );
                assert_eq!(
                    methods
                        .lines()
                        .filter(|line| *line == "session/prompt")
                        .count(),
                    1
                );
                assert_eq!(
                    methods.lines().filter(|line| *line == "initialize").count(),
                    if self.mode == "peer" { 2 } else { 1 }
                );
                assert_eq!(
                    ledger.workflow_executor_binding(&run.run_id, &step.id)?,
                    Some(bound)
                );
                if self.mode == "lease" {
                    rusqlite::Connection::open(ledger.path())?.execute(
                        "UPDATE local_run_leases SET expires_at=?2 WHERE run_id=?1",
                        rusqlite::params![run.run_id, chrono::Utc::now().timestamp() + 300],
                    )?;
                }
                Ok(original)
            }
        }
        let _lock = crate::store::paths::test_env_lock();
        let env = crate::runtime::process::codex_test_support::Environment::new();
        struct ProfileEnv(Option<std::ffi::OsString>);
        impl Drop for ProfileEnv {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("HIMIND_ACP_STDIO_PROFILES_JSON", value),
                    None => std::env::remove_var("HIMIND_ACP_STDIO_PROFILES_JSON"),
                }
            }
        }
        let _profile = ProfileEnv(std::env::var_os("HIMIND_ACP_STDIO_PROFILES_JSON"));
        for mode in [
            "review",
            "selected-opencode",
            "selected-opencode-invalid",
            "custom-ledger-claude",
            "custom-ledger-opencode",
            "storage",
            "configuration",
            "peer",
            "lease",
            "unknown",
            "unsupported",
            "custom-ledger",
        ] {
            let workspace = env.root.join(mode);
            std::fs::create_dir_all(&workspace).unwrap();
            let script = workspace.join(if mode.starts_with("selected-opencode") {
                "acp"
            } else {
                "peer.mjs"
            });
            std::fs::write(
                workspace.join("peer-version.txt"),
                if mode == "unknown" {
                    "unknown"
                } else {
                    "peer-one"
                },
            )
            .unwrap();
            std::fs::write(&script,r#"import fs from 'node:fs';import readline from 'node:readline';
const emit=v=>process.stdout.write(JSON.stringify(v)+'\n');
for await(const line of readline.createInterface({input:process.stdin})){const r=JSON.parse(line);fs.appendFileSync('methods.jsonl',r.method+'\n');let result;
if(r.method==='initialize'){const version=fs.readFileSync('peer-version.txt','utf8');result={protocolVersion:1,agentCapabilities:{},...(version==='unknown'?{}:{agentInfo:{name:'Synthetic ACP',version}})};}
else if(r.method==='session/new')result={sessionId:'fixture-session',...(process.cwd().endsWith('review')?{configOptions:[{id:'model',name:'Model',category:'model',type:'select',currentValue:'fixture-model',options:[{value:'fixture-model',name:'Fixture'}]}]}:{})};
else if(r.method==='session/prompt'){fs.writeFileSync('provider.prompt',r.params.prompt[0].text);emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text:'{"passed":true}'}}}});result={stopReason:'end_turn'};}
else continue;emit({jsonrpc:'2.0',id:r.id,result});}"#).unwrap();
            let key = provider(mode).strip_prefix("acp.").unwrap();
            std::env::set_var("HIMIND_ACP_STDIO_PROFILES_JSON",json!({(key):{"executable":"node","args":[script],"version":"configured-only","permission_policy":"deny"}}).to_string());
            if mode.starts_with("selected-opencode") {
                let node = crate::runtime::process::resolve_executable("node").unwrap();
                let executable = workspace.join(if cfg!(windows) {
                    "opencode.exe"
                } else {
                    "opencode"
                });
                std::fs::copy(node, &executable).unwrap();
                let selected_executable = if mode.ends_with("invalid") {
                    "node".to_string()
                } else {
                    executable.to_string_lossy().into_owned()
                };
                std::env::set_var("HIMIND_ACP_STDIO_PROFILES_JSON", json!({
                    "opencode":{"executable":"missing-default-opencode","args":["acp"],"permission_policy":"deny"},
                    "selected-opencode":{"executable":selected_executable,"args":["acp"],"version":"configured-only","permission_policy":"deny"}
                }).to_string());
            }
            let mut package = role_package(&[]);
            let mut step = role_step("", provider(mode), "default", "Synthetic protocol only");
            if mode == "review" {
                package.id = "com.himind.mission.verify.synthetic-acp-review".into();
                step.id = "VERIFY".into();
                step.risk_level = "read_only".into();
                step.runtime.as_mut().unwrap().model =
                    "acp:workflow-binding-test:fixture-model".into();
            }
            step.runtime.as_mut().unwrap().workspace_path =
                workspace.to_string_lossy().into_owned();
            if mode.starts_with("selected-opencode") {
                step.runtime.as_mut().unwrap().runtime_instance_id =
                    Some("acp.selected-opencode".into());
            }
            if mode == "unsupported" {
                step.runtime.as_mut().unwrap().permission_mode = "full_access".into();
            }
            package.supported_runtimes = vec![step.runtime.as_ref().unwrap().provider.clone()];
            package.steps = vec![step];
            let ledger = if mode.starts_with("custom-ledger") {
                LocalRunLedger::new(workspace.join("workflow.sqlite3"))
            } else {
                LocalRunLedger::open_default().unwrap()
            };
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let input = json!({});
            let run = runner
                .start("fixture", &package, &format!("workflow-pin-{mode}"), &input)
                .unwrap();
            let outcome = runner
                .run_ready(&package, run, &input, &Inspect { mode, ledger })
                .unwrap();
            assert_eq!(
                outcome.run.status,
                if mode == "unsupported" || mode == "selected-opencode-invalid" {
                    crate::agent_core_contracts::LocalRunStatus::Failed
                } else {
                    crate::agent_core_contracts::LocalRunStatus::Succeeded
                },
                "{mode}: {:?}",
                outcome.run
            );
        }
    }

    #[test]
    fn ai_service_cannot_bypass_a_mismatched_mission_workflow_identity() {
        let mut package = role_package(&[]);
        package.id = "com.himind.mission.verify.expected-mission".to_owned();
        let step = role_step("", super::super::ai_service::PROVIDER, "default", "Review");

        let result = execute_runtime_step(
            &package,
            &step,
            &json!({"mission_id":"unrelated-mission"}),
            None,
            &|| Ok(false),
        );

        assert_eq!(
            result.err().unwrap().to_string(),
            "Mission workflow package does not match the supplied Mission identity"
        );
    }

    #[test]
    fn mission_final_contract_follows_task_and_verification_context() {
        for (package_id, step_id, stage_fields) in [
            (
                "com.himind.mission.protocol-task",
                "hm-producer",
                json!({"summary":"required", "evidence":["reports/hm-producer.json"]}),
            ),
            (
                "com.himind.mission.verify.protocol-task",
                "VERIFY",
                json!({"verified_task_ids":["hm-producer"], "plan_sha256":"expected-plan",
                    "candidate":{"candidate_id":"current"}, "checks":[], "reasons":[]}),
            ),
        ] {
            let role = super::super::WorkflowRole {
                brief: "Expert presentation: conclusion, fenced JSON, then next steps.".into(),
                ..Default::default()
            };
            let base = format!(
                "{}Perform only the assigned stage.",
                role_prompt_prefix(&role)
            );
            let input = json!({
                "task":{"id":step_id, "required_report_fields":stage_fields},
                "expert":{"methods":"Use a conclusion heading and explanatory prose."},
                "feedback_context":{"observations":[{"message":"End with next-step commentary."}]},
                "host_checks":[{"command":"check-current", "exit_code":1}],
                "workflow_context":{"step_id":step_id}
            });
            let prompt = build_runtime_prompt(package_id, &base, &input);
            let prior = build_prompt(&base, &input);
            // All stage data, including a failed check, survives unchanged and
            // precedes the final format instruction in both Mission stages.
            assert_eq!(
                prompt.strip_suffix(MISSION_FINAL_REPORT_CONTRACT),
                Some(prior.as_str())
            );
            assert!(prompt.contains("conclusion, fenced JSON, then next steps"));
            assert!(prompt.contains("End with next-step commentary."));
            let prefix = format!("{base}\n\nWorkflow context (JSON):\n");
            let encoded = prompt
                .strip_prefix(prefix.as_str())
                .unwrap()
                .strip_suffix(MISSION_FINAL_REPORT_CONTRACT)
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(encoded).unwrap(), input);
            assert!(prompt.ends_with("Never fabricate success or claim Mission-wide acceptance."));
        }
    }

    #[test]
    fn ordinary_workflow_keeps_existing_prompt_with_mission_like_context() {
        let input = json!({
            "mission_id":"untrusted-context-is-not-a-Mission-package",
            "task":{"id":"VERIFY"},
            "expert":{"methods":"Use prose and next steps."}
        });
        let base = "Existing role and task instructions";
        assert_eq!(
            build_runtime_prompt("local.ordinary.workflow", base, &input),
            build_prompt(base, &input)
        );
    }

    #[test]
    fn mission_final_parser_keeps_truth_and_rejects_prose_or_truncation() {
        for passed in [false, true] {
            let report = json!({"passed":passed, "summary":"actual scoped result"});
            assert_eq!(
                parse_mission_report(&report.to_string()),
                Some(report.clone())
            );
            assert_eq!(
                parse_mission_report(&format!("```json\n{report}\n```")),
                Some(report)
            );
        }
        for invalid in [
            "Conclusion\n```json\n{\"passed\":true}\n```\nNext steps",
            "Conclusion\n{\"passed\":true}",
            "{\"passed\":true}\nNext steps",
            "{\"passed\":true}\n{\"passed\":false}",
            "{\"passed\":false,\"details\":\n{\"passed\":true}",
            "```json\n{\"passed\":true}\n```\nNext steps",
            "{\"passed\":\"true\"}",
            "{\"summary\":\"missing boolean\"}",
            "[{\"passed\":true}]",
        ] {
            assert!(
                parse_mission_report(invalid).is_none(),
                "accepted invalid final: {invalid}"
            );
        }
    }

    #[cfg(windows)]
    struct FixtureTerminateHook(Option<Box<dyn FnOnce()>>);
    #[cfg(windows)]
    impl FixtureTerminateHook {
        fn install(hook: impl FnOnce() + 'static) -> Self {
            Self(
                crate::runtime::owned_tree::BEFORE_TERMINATE
                    .with(|slot| slot.replace(Some(Box::new(hook)))),
            )
        }
    }
    #[cfg(windows)]
    impl Drop for FixtureTerminateHook {
        fn drop(&mut self) {
            crate::runtime::owned_tree::BEFORE_TERMINATE.with(|slot| {
                slot.replace(self.0.take());
            });
        }
    }

    #[cfg(windows)]
    #[test]
    fn executor_workflow_large_input_no_reader_cancel_timeout_and_output_first() {
        use crate::runtime::process::codex_test_support::{Environment, ProcessProbe};
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        };
        let _lock = crate::store::paths::test_env_lock();
        let prompt = "中文😀\"$()\\shell\n".repeat(90000);
        for cancel in [false, true] {
            let env = Environment::new();
            env.case(&json!({"no_reader":true}));
            let root = env.root.clone();
            let observed = Arc::new(AtomicBool::new(false));
            let signal = observed.clone();
            let (ready, retained) = mpsc::sync_channel(1);
            let _terminate_hook = FixtureTerminateHook::install(move || {
                // A PID receipt does not retain a process. Observe both handles
                // before cancellation or the deadline destroys this fixture tree.
                retained
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .expect("fixture observer did not retain parent and child before termination");
            });
            let probe = std::thread::spawn(move || {
                let parent = ProcessProbe::open(&root.join("root.pid"));
                let child = ProcessProbe::open(&root.join("child.pid"));
                assert!(parent.is_alive());
                assert!(child.is_alive());
                signal.store(true, Ordering::Release);
                ready
                    .send(())
                    .expect("fixture termination handshake disconnected");
                parent.assert_exited();
                child.assert_exited();
            });
            let started = std::time::Instant::now();
            let error = execute_codex(
                env.root.to_str().unwrap(),
                &prompt,
                if cancel { 15 } else { 1 },
                None,
                crate::runtime::deepseek_harness::WorkflowAccess::Full,
                &|| Ok(cancel && observed.load(Ordering::Acquire)),
            )
            .unwrap_err();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(4),
                "{error}"
            );
            assert!(
                error
                    .to_string()
                    .contains(if cancel { "canceled" } else { "exceeded" }),
                "{error}"
            );
            probe.join().unwrap();
        }
        let env = Environment::new();
        env.case(&json!({"output_before_input":true}));
        execute_codex(
            env.root.to_str().unwrap(),
            &prompt,
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(env.root.join("stdin.txt")).unwrap(),
            prompt
        );
    }

    #[cfg(windows)]
    #[test]
    fn executor_discovery_cancel_and_timeout_do_not_launch_exec() {
        use crate::runtime::process::codex_test_support::{Environment, ProcessProbe};
        let _lock = crate::store::paths::test_env_lock();
        for cancel in [false, true] {
            let env = Environment::new();
            env.case(&json!({"version_hang":true}));
            let root = env.root.clone();
            let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let signal = observed.clone();
            let (ready, retained) = std::sync::mpsc::sync_channel(1);
            let _terminate_hook = FixtureTerminateHook::install(move || {
                retained
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .expect("fixture observer did not retain discovery process before termination");
            });
            let probe = std::thread::spawn(move || {
                let process = ProcessProbe::open(&root.join("version.pid"));
                assert!(process.is_alive());
                signal.store(true, std::sync::atomic::Ordering::Release);
                ready
                    .send(())
                    .expect("discovery termination handshake disconnected");
                process.assert_exited();
            });
            let exe = std::env::var_os("HIMIND_CODEX_EXECUTABLE").unwrap();
            let started = std::time::Instant::now();
            let error = process::verify_command_with_cancel(
                &exe,
                &["--version"],
                std::time::Duration::from_millis(300),
                &|| Ok(cancel && observed.load(std::sync::atomic::Ordering::Acquire)),
            )
            .unwrap_err();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(3),
                "{error}"
            );
            assert!(!env.root.join("root.pid").exists());
            probe.join().unwrap();
        }
        let env = Environment::new();
        env.case(&json!({"version_tree":true}));
        let root = env.root.clone();
        let (ready, retained) = std::sync::mpsc::sync_channel(1);
        let terminate_hook = FixtureTerminateHook::install(move || {
            retained
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("fixture observer did not retain discovery child before termination");
        });
        let probe = std::thread::spawn(move || {
            let child = ProcessProbe::open(&root.join("child.pid"));
            assert!(child.is_alive());
            ready
                .send(())
                .expect("discovery child termination handshake disconnected");
            child.assert_exited();
        });
        let error = execute_codex(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
        )
        .unwrap_err();
        assert!(error.to_string().contains("drain deadline"), "{error}");
        assert!(!env.root.join("root.pid").exists());
        probe.join().unwrap();
        drop(terminate_hook);
        let env = Environment::new();
        env.case(&json!({"version_hang":true}));
        let error = execute_codex(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(env.root.join("version.pid").exists()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("canceled"), "{error}");
        assert!(!env.root.join("root.pid").exists());
    }

    #[test]
    fn codex_completion_error_notification_is_not_terminal() {
        let mut state = CodexCompletion::default();
        state.observe(br#"{"type":"turn.started"}"#);
        state.observe(br#"{"type":"error","message":"fixture retry notification"}"#);
        assert!(!state.failed, "a CLI notification is not turn.failed");
        assert!(
            state.terminal_at.is_none(),
            "a notification must not start the shutdown deadline"
        );
        assert_eq!(state.error_notifications, 1);
        assert!(state
            .diagnostics()
            .contains("cli_error_event=error; error_notifications=1; terminal_event=none"));
        assert!(!state.diagnostics().contains("fixture retry notification"));
        state.observe(
            br#"{"type":"item.completed","item":{"type":"agent_message","text":"valid final"}}"#,
        );
        state.observe(br#"{"type":"turn.completed"}"#);
        assert!(state.completed && !state.failed);
        assert_eq!(state.final_message.as_deref(), Some("valid final"));
        assert!(state.terminal_at.is_some());
    }

    #[test]
    fn codex_completion_completed_requires_prior_final_for_shutdown() {
        let mut state = CodexCompletion::default();
        state.observe(br#"{"type":"turn.completed"}"#);
        assert!(
            state.terminal_at.is_none(),
            "completed without a final must not claim a bound terminal turn"
        );
        state.observe(
            br#"{"type":"item.completed","item":{"type":"agent_message","text":"late final"}}"#,
        );
        assert!(
            state.final_message.is_none(),
            "an out-of-order final must not retroactively bind completion"
        );
        state.observe(br#"{"type":"turn.failed"}"#);
        assert!(state.failed && state.terminal_at.is_some());
    }

    #[test]
    fn codex_protocol_projects_large_tool_output_and_validates_its_tail() {
        let mut state = CodexCompletion::default();
        let line = json!({"type":"item.completed","item":{"type":"command_execution",
            "aggregated_output":format!("{}{}", "x".repeat(900*1024), r#"{"type":"turn.failed"}"#)}}).to_string();
        assert!(state.observe_reader(&mut line.as_bytes()));
        assert!(!state.failed && !state.completed && state.final_message.is_none());
        assert!(!state.observe_reader(&mut format!("{line}junk").as_bytes()));
        assert!(!state.observe_reader(&mut &line.as_bytes()[..line.len() - 1]));
        assert!(!state.observe_reader(&mut br#"{"type":"turn.completed"}{}"#.as_slice()));
        assert!(
            !state.completed,
            "valid prefix of a malformed record cannot complete a turn"
        );
        let oversized = json!({"type":"item.completed","item":{"type":"agent_message","text":"x".repeat(RUNTIME_OUTPUT_LIMIT+1)}}).to_string();
        assert!(state.observe_reader(&mut oversized.as_bytes()));
        assert!(
            state.final_message.is_none(),
            "spooling must not expand the final answer limit"
        );
    }

    #[test]
    fn codex_failure_classification_retains_no_arbitrary_error_message() {
        let mut state = CodexCompletion::default();
        state.observe(br#"{"type":"error","message":"Reconnecting status 503 Service Unavailable, secret=fixture-private"}"#);
        assert!(state
            .diagnostics()
            .contains("error_class=upstream_service_unavailable"));
        state.observe(br#"{"type":"turn.failed","error":{"message":"unexpected status 503 Service Unavailable, secret=fixture-private"}}"#);
        assert!(state.failed);
        assert!(!state.diagnostics().contains("fixture-private"));
        assert_eq!(codex_error_class("secret503"), "unclassified");
    }

    #[test]
    fn codex_control_protocol_requires_object_event_item_and_error() {
        let mut state = CodexCompletion::default();
        for invalid in [
            r#"["turn.completed",null,null,null]"#,
            r#"{"type":"item.completed","item":["agent_message",null,"final"]}"#,
            r#"{"type":"turn.failed","error":["failure"]}"#,
        ] {
            assert!(!state.observe_reader(&mut invalid.as_bytes()));
        }
        assert!(!state.failed && !state.completed && state.final_message.is_none());
    }

    #[cfg(windows)]
    fn recoverable_error_cli_fixture() -> crate::runtime::process::codex_test_support::Environment {
        // Event order/shapes bound to the installed Codex synthetic-upstream
        // probe stdout SHA256 15ed4d543a3b2d3f6315156b3542a3d6f82fa0d2e036a60be29776b6c8bbed1d
        // (control/codex-recoverable-cli-probe/1794494556233699500-ef98ee).
        // Test text/ids are synthetic; this is not repair1's missing stdout.
        use std::sync::LazyLock;
        static EXECUTABLE: LazyLock<std::path::PathBuf> = LazyLock::new(|| {
            let root =
                std::env::temp_dir().join(format!("codex-retry-fixture-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&root).unwrap();
            let source = root.join("fake.rs");
            std::fs::write(&source, r##"
use std::{env,fs,io::{Read,Write},thread,time::Duration};
fn main() {
 let args:Vec<String>=env::args().collect();
 if args.iter().any(|a|a=="--version") {println!("codex-cli 0.167.0-retry-fixture");return;}
 let root=env::current_dir().unwrap();
 let case=fs::read_to_string(root.join("case.json")).unwrap();
 let has=|name:&str|case.contains(&format!("\"{name}\":true"));
 let mut input=String::new();std::io::stdin().read_to_string(&mut input).unwrap();
 fs::write(root.join("root.pid"),std::process::id().to_string()).unwrap();
 println!("{{\"type\":\"thread.started\",\"thread_id\":\"fixture-thread\"}}");
 for id in ["notice-1","notice-2"] {println!("{{\"type\":\"item.completed\",\"item\":{{\"id\":\"{id}\",\"type\":\"error\",\"message\":\"fixture notice\"}}}}");}
 println!("{{\"type\":\"turn.started\"}}");
 for n in 1..=2 {println!("{{\"type\":\"error\",\"message\":\"Reconnecting... {n}/3 (fixture synthetic stream closed)\"}}");}
 std::io::stdout().flush().unwrap();
 fs::write(root.join("notification"),b"ready").unwrap();
 if has("wait_for_cancel") {
  // The caller cancels after observing notification. Hold this boundary
  // until it actually terminates the owned process; scheduler/taskkill
  // latency must not turn the fixture's 900ms work into a completion race.
  let started=std::time::Instant::now();
  while !root.join("release_work").exists() {
   assert!(started.elapsed()<Duration::from_secs(8),"cancel was not delivered");
   thread::sleep(Duration::from_millis(5));
  }
 }
 if has("turn_failed") {
  println!("{{\"type\":\"turn.failed\",\"error\":{{\"message\":\"fixture failed turn\"}}}}");
  std::io::stdout().flush().unwrap();thread::sleep(Duration::from_secs(8));return;
 }
 // Work for 900ms after notification, well past the test's 200ms shutdown
 // grace. These are complete protocol events, not a simulated state assertion.
 for _ in 0..if has("long_work"){40}else{12} {
  thread::sleep(Duration::from_millis(75));
  println!("{{\"type\":\"item.started\",\"item\":{{\"id\":\"working\",\"type\":\"command_execution\"}}}}");
  std::io::stdout().flush().unwrap();
 }
 let text=r#"{"passed":true,"summary":"fixture recovered"}"#;
 let path=&args.windows(2).find(|a|a[0]=="-o").unwrap()[1];
 if !has("no_final") {fs::write(path,format!("{text}\r\n")).unwrap();}
 let escaped=text.replace('"',"\\\"");
 if !has("no_final") {println!("{{\"type\":\"item.completed\",\"item\":{{\"id\":\"final\",\"type\":\"agent_message\",\"text\":\"{}\"}}}}",escaped);}
 // Complete fixture filesystem work before publishing the terminal event.
 // The real 200ms shutdown deadline must measure process shutdown, not a
 // post-terminal fixture disk write contending with other regression suites.
 fs::write(root.join("finished"),b"complete").unwrap();
 if !has("no_completed") {println!("{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}");}
 std::io::stdout().flush().unwrap();
}
"##).unwrap();
            let exe = root.join("fake-codex-retry.exe");
            let output = process::hidden_command("rustc")
                .arg(&source)
                .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
                .arg(&exe)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "fixture compile: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            exe
        });
        let env = crate::runtime::process::codex_test_support::Environment::new();
        std::env::set_var("HIMIND_CODEX_EXECUTABLE", &*EXECUTABLE);
        env
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_recoverable_error_keeps_working_past_shutdown_grace() {
        let _lock = crate::store::paths::test_env_lock();
        let env = recoverable_error_cli_fixture();
        env.case(&json!({}));
        let started = std::time::Instant::now();
        let text = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
            std::time::Duration::from_millis(200),
        )
        .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(800));
        assert!(
            env.root.join("finished").is_file(),
            "CLI must reach its real final and zero exit"
        );
        assert_eq!(parse_runtime_payload(&text).unwrap()["passed"], true);
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_turn_failed_after_notification_still_has_bounded_shutdown() {
        use crate::runtime::process::codex_test_support::ProcessProbe;
        let _lock = crate::store::paths::test_env_lock();
        let env = recoverable_error_cli_fixture();
        env.case(&json!({"turn_failed":true}));
        let root = env.root.clone();
        let probe = std::thread::spawn(move || {
            let process = ProcessProbe::open(&root.join("root.pid"));
            process.assert_exited();
        });
        let started = std::time::Instant::now();
        let error = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
            std::time::Duration::from_millis(200),
        )
        .unwrap_err();
        probe.join().unwrap();
        println!(
            "failed_notification_shutdown_elapsed_ms={}",
            started.elapsed().as_millis()
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(error.to_string().contains("shutdown deadline"), "{error}");
        assert!(
            error
                .to_string()
                .contains("error_notifications=2; terminal_event=turn.failed"),
            "{error}"
        );
        assert!(!env.root.join("finished").exists());
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_cancel_after_recoverable_notification_remains_canceled() {
        let _lock = crate::store::paths::test_env_lock();
        let env = recoverable_error_cli_fixture();
        env.case(&json!({"wait_for_cancel":true}));
        let error = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(env.root.join("notification").is_file()),
            std::time::Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(env.root.join("notification").exists());
        assert!(error.to_string().contains("was canceled"), "{error}");
        assert!(!env.root.join("finished").exists());
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_recoverable_notifications_zero_exit_without_bound_final_is_rejected() {
        let _lock = crate::store::paths::test_env_lock();
        for case in [
            json!({"no_final":true}),
            json!({"no_completed":true}),
            json!({"no_final":true,"no_completed":true}),
        ] {
            let env = recoverable_error_cli_fixture();
            env.case(&case);
            let error = execute_codex_with_shutdown_limit(
                env.root.to_str().unwrap(),
                "fixture",
                5,
                None,
                crate::runtime::deepseek_harness::WorkflowAccess::Read,
                &|| Ok(false),
                std::time::Duration::from_millis(200),
            )
            .unwrap_err();
            assert!(
                env.root.join("finished").exists(),
                "CLI must finish normally, not be killed on notification"
            );
            assert!(!error.to_string().contains("shutdown deadline"), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("error_notifications=2; terminal_event=none"),
                "{error}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_recoverable_notification_obeys_execution_timeout() {
        let _lock = crate::store::paths::test_env_lock();
        let env = recoverable_error_cli_fixture();
        env.case(&json!({"long_work":true}));
        let error = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            1,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
            std::time::Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(error.to_string().contains("exceeded 1 seconds"), "{error}");
        assert!(
            error
                .to_string()
                .contains("error_notifications=2; terminal_event=none"),
            "{error}"
        );
        assert!(!env.root.join("finished").exists());
    }

    #[test]
    fn codex_terminal_protocol_requires_complete_agent_message_and_turn() {
        let mut state = CodexCompletion::default();
        state.observe(br#"{"type":"turn.completed"}"#);
        assert!(state.completed);
        assert!(state.final_message.is_none());
        let mut state = CodexCompletion::default();
        state.observe(br#"{"type":"turn.started"}"#);
        state.observe(br#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"not a final"}}"#);
        assert!(state.final_message.is_none());
        state.observe(
            br#"{"type":"item.completed","item":{"type":"agent_message","text":"final"}}"#,
        );
        assert!(!state.completed);
        state.observe(br#"{"type":"turn.completed"}"#);
        assert_eq!(state.final_message.as_deref(), Some("final"));
        state.observe(br#"{"type":"turn.failed"}"#);
        assert!(state.failed);
        state.observe(br#"{"type":"turn.completed"}"#);
        assert!(
            state.failed,
            "a later completed event cannot reverse failure"
        );
        state.observe(br#"{"type":"turn.started"}"#);
        assert!(
            state.failed,
            "another turn cannot erase the terminal failure"
        );
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_final_protocol_and_shutdown_are_fail_closed() {
        use crate::runtime::process::codex_test_support::{Environment, ProcessProbe};
        let _lock = crate::store::paths::test_env_lock();
        for (name, case, expected) in [
            ("positive", json!({}), "positive"),
            ("negative", json!({"negative":true}), "negative"),
            ("missing", json!({"missing":true}), "error"),
            ("truncated", json!({"truncated":true}), "error"),
            ("nonzero", json!({"nonzero":true,"negative":true}), "error"),
            ("no-turn", json!({"no_turn":true}), "error"),
            ("no-agent", json!({"no_agent":true}), "error"),
            ("many-events", json!({"many_events":true}), "positive"),
            (
                "stderr-no-newline",
                json!({"stderr_no_newline":true}),
                "positive",
            ),
            ("large-line", json!({"large_line":true}), "positive"),
            (
                "large-line-negative",
                json!({"large_line":true,"negative":true}),
                "negative",
            ),
            (
                "malformed-large-line",
                json!({"bad_large_line":true}),
                "error",
            ),
            (
                "large-line-missing-final",
                json!({"large_line":true,"missing":true}),
                "error",
            ),
            ("truncated-event", json!({"truncated_event":true}), "error"),
            ("shutdown-hang", json!({"hang":true,"tree":true}), "error"),
        ] {
            let env = Environment::new();
            env.case(&case);
            let root = env.root.clone();
            let probes = if case["tree"] == true {
                Some(std::thread::spawn(move || {
                    let parent = ProcessProbe::open(&root.join("root.pid"));
                    let child = ProcessProbe::open(&root.join("child.pid"));
                    parent.assert_exited();
                    child.assert_exited();
                }))
            } else {
                None
            };
            let started = std::time::Instant::now();
            // This case persists 1,200 records with an OS sync for each
            // event. Its I/O budget is independent of the shutdown grace.
            let execution_seconds = if name == "many-events" { 120 } else { 5 };
            let result = execute_codex_with_shutdown_limit(
                env.root.to_str().unwrap(),
                "fixture",
                execution_seconds,
                None,
                crate::runtime::deepseek_harness::WorkflowAccess::Read,
                &|| Ok(false),
                std::time::Duration::from_millis(500),
            );
            if let Some(probes) = probes {
                probes.join().unwrap();
            }
            if name != "many-events" {
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(5),
                    "{name}: unbounded shutdown"
                );
            }
            match expected {
                "positive" => assert_eq!(
                    parse_runtime_payload(&result.unwrap()).unwrap()["passed"],
                    true
                ),
                "negative" => assert_eq!(
                    parse_runtime_payload(&result.unwrap()).unwrap()["passed"],
                    false
                ),
                _ => {
                    let error = result.unwrap_err();
                    if name == "nonzero" {
                        let failure = error.downcast_ref::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>().unwrap();
                        assert_eq!(failure.report.as_ref().unwrap()["passed"], false);
                        assert!(failure.message.contains("exit=7"));
                    }
                    if name == "shutdown-hang" {
                        assert!(error.to_string().contains("shutdown deadline"));
                    }
                    if name == "shutdown-hang" {
                        assert!(error.to_string().contains("terminal_event=turn.completed"));
                    }
                    if name == "malformed-large-line" {
                        assert!(error.to_string().contains("could not be read"));
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_exited_root_with_inherited_pipes_does_not_block_dispatch() {
        use crate::runtime::process::codex_test_support::{Environment, ProcessProbe};
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        env.case(&json!({"tree":true,"inherit_writer":true}));
        let root = env.root.clone();
        let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal = observed.clone();
        let probe = std::thread::spawn(move || {
            let parent = ProcessProbe::open(&root.join("root.pid"));
            let child = ProcessProbe::open(&root.join("child.pid"));
            parent.assert_exited();
            assert!(
                child.is_alive(),
                "test must hold both inherited pipe writers after root exit"
            );
            signal.store(true, std::sync::atomic::Ordering::SeqCst);
            // Retain the exact descendant handle across product cleanup.
            child.assert_exited();
        });
        crate::runtime::codex_transport::AFTER_ROOT_EXIT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let started = std::time::Instant::now();
                while !observed.load(std::sync::atomic::Ordering::SeqCst) {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(3),
                        "descendant was not independently observed"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }))
        });
        let started = std::time::Instant::now();
        let result = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            6,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
            std::time::Duration::from_millis(500),
        );
        crate::runtime::codex_transport::AFTER_ROOT_EXIT.with(|hook| *hook.borrow_mut() = None);
        let error = result.unwrap_err();
        assert!(error.to_string().contains("drain deadline"), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        probe.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn codex_cli_cancel_wins_over_emitted_final_and_exit() {
        use crate::runtime::process::codex_test_support::Environment;
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        env.case(&json!({}));
        let error = execute_codex_with_shutdown_limit(
            env.root.to_str().unwrap(),
            "fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(env.root.join("emitted").exists()),
            std::time::Duration::from_millis(500),
        )
        .unwrap_err();
        assert!(
            env.root.join("emitted").is_file(),
            "the CLI must really have emitted its final"
        );
        assert!(error.to_string().contains("was canceled"), "{error}");
    }

    #[test]
    fn runtime_payload_parses_fenced_json() {
        // 模型常把 JSON 包在代码块里；围栏不能当成内容错误。
        let fenced = "```json\n{\"insights\":[{\"entry_id\":\"a/b\"}],\"summary\":\"ok\"}\n```";
        let parsed = parse_runtime_payload(fenced).expect("fenced JSON must parse");
        assert_eq!(parsed["summary"], json!("ok"));
        assert!(parse_runtime_payload("```\n{\"summary\":\"ok\"}\n```").is_some());
        // 非对象或没有 JSON 时仍然返回 None，不猜。
        assert!(parse_runtime_payload("[1,2,3]").is_none());
        assert!(parse_runtime_payload("抱歉，我无法完成。").is_none());
    }

    #[test]
    fn runtime_artifact_prompt_only_contains_declared_fields() {
        let input = json!({"file":"ok","unexpected":"private","workflow_context":{"parent_steps":"private"},"input_artifacts":{"expected":"known","unexpected":"private"}});
        assert_eq!(
            report_prompt_input(&json!({"file":"input.file"}), &input, &["expected".into()]),
            json!({"file":"ok","input_artifacts":{"expected":"known"}})
        );
    }

    #[test]
    fn steps_with_input_artifacts_drop_upstream_outputs_from_the_prompt() {
        let input = json!({
            "workspace_root": "C:\\work",
            "input_artifacts": {"tech-radar-snapshot": "C:\\data\\snapshots\\2026-09-20.json"},
            "workflow_context": {
                "run": {"run_id": "run-1"},
                "step_id": "TR-INSIGHT",
                "steps": {"TR-COLLECT": {"snapshot": {"entries": [{"entry_id": "a/b"}]}}},
            },
        });
        let reduced = without_step_outputs(&input);
        // 数据走文件引用，提示词不再背着上游 Artifact。
        assert!(reduced.pointer("/workflow_context/steps").is_none());
        assert_eq!(
            reduced
                .pointer("/input_artifacts/tech-radar-snapshot")
                .and_then(Value::as_str),
            Some("C:\\data\\snapshots\\2026-09-20.json")
        );
        assert_eq!(
            reduced
                .pointer("/workflow_context/run/run_id")
                .and_then(Value::as_str),
            Some("run-1")
        );
        let prompt = build_prompt("任务说明", &reduced);
        assert!(prompt.contains("tech-radar-snapshot"));
        assert!(!prompt.contains("entry_id"));
    }

    #[test]
    fn files_only_policy_cannot_escalate_read_or_use_external_providers() {
        use crate::runtime::deepseek_harness::WorkflowAccess;
        assert_eq!(
            workflow_access_for_policy("R2", "files_only"),
            WorkflowAccess::FilesOnly
        );
        assert_eq!(
            workflow_access_for_policy("R1", "files_only"),
            WorkflowAccess::Read
        );
        assert_eq!(
            workflow_access_for_policy("R2", "default"),
            WorkflowAccess::Write
        );
        assert!(!enforce_runtime_tool_policy("himind.builtin", "files_only").unwrap());
        for provider in ["personal.codex", "personal.github-copilot", "acp.claude"] {
            assert!(enforce_runtime_tool_policy(provider, "files_only").is_err());
        }
    }

    #[test]
    fn tool_policy_none_requires_a_provider_that_can_honor_it() {
        assert_eq!(
            enforce_runtime_tool_policy("himind.builtin", "none").unwrap(),
            true
        );
        assert_eq!(
            enforce_runtime_tool_policy("himind.builtin", "default").unwrap(),
            false
        );
        assert_eq!(
            enforce_runtime_tool_policy("himind.builtin", "").unwrap(),
            false
        );
        // 无法保证禁用工具的 Provider 必须 fail closed，而不是静默降级成“尽力而为”。
        assert!(enforce_runtime_tool_policy("personal.codex", "none").is_err());
        assert!(enforce_runtime_tool_policy("himind.builtin", "read-only").is_err());
    }

    #[test]
    fn runtime_context_redacts_secret_like_values() {
        let input = json!({
            "project_root": "C:\\work",
            "private_key_path": "C:\\secret.key",
            "nested": {"access_token": "secret"}
        });
        let redacted = redact_runtime_context(&input);
        assert_eq!(redacted["private_key_path"], "[redacted]");
        assert_eq!(redacted["nested"]["access_token"], "[redacted]");
        assert_eq!(redacted["project_root"], "C:\\work");
    }

    #[test]
    fn resolves_runtime_workspace_from_input_path() {
        let root = std::env::temp_dir();
        let input = json!({"project_root": root});
        let workspace = resolve_workspace("input.project_root", &input).unwrap();
        assert!(!workspace.is_empty());
    }

    #[test]
    fn fixture_runtime_records_workspace_mutation_per_iteration() {
        let root = std::env::temp_dir().join(format!(
            "himind-runtime-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let input = json!({
            "workflow_context": {
                "loops": {
                    "DEV-LOOP": {"iteration": 2}
                }
            }
        });
        let output = fixture_runtime_output("DEV-CODE", root.to_str().unwrap(), &input).unwrap();
        let state: Value = serde_json::from_slice(
            &std::fs::read(root.join(".himind-workflow-fixture/development.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(state["iteration"], 2);
        assert!(output.contains("fixture_iteration"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// 关键回归：auto + tool_policy=none 必须挑到能执行它的 Runtime，
    /// 而不是先挑中 codex 再在运行期报 cannot enforce。
    #[test]
    fn auto_never_resolves_to_a_runtime_that_cannot_enforce_tool_none() {
        // fixture 模式是唯一可确定的环境；它本来就支持 none，理应被选中。
        std::env::set_var("HIMIND_WORKFLOW_RUNTIME_FIXTURE", "1");
        let resolved = resolve_provider("auto", "none").unwrap();
        assert!(
            super::super::runtime_supports_tool_none(&resolved),
            "auto 为 none 步骤挑出的 provider 必须支持 none，实际：{resolved}"
        );
        // 非 none 的步骤不受影响：fixture 优先仍然是既有行为。
        assert_eq!(
            resolve_provider("auto", "default").unwrap(),
            "himind.fixture"
        );
        std::env::remove_var("HIMIND_WORKFLOW_RUNTIME_FIXTURE");
    }

    #[test]
    fn explicit_provider_is_never_rewritten_by_tool_policy() {
        // 显式声明不改写：用户写了 personal.codex，就该报错而不是悄悄换成 builtin。
        assert_eq!(
            resolve_provider("personal.codex", "none").unwrap(),
            "personal.codex"
        );
        for policy in ["default", "none", "files_only"] {
            assert!(resolve_provider("himind.builtin", policy)
                .unwrap_err()
                .to_string()
                .contains("BUILTIN_RUNTIME_RETIRED"));
        }
    }

    #[test]
    fn rejects_network_disabled_policy_for_unisolated_provider() {
        assert!(enforce_runtime_network_policy("personal.codex", Some(false)).is_err());
        assert!(enforce_runtime_network_policy("personal.github-copilot", Some(false)).is_err());
        assert!(enforce_runtime_network_policy("himind.fixture", Some(false)).is_ok());
        assert!(enforce_runtime_network_policy("personal.codex", Some(true)).is_ok());
        // 未声明网络约束时不得把「无法证明隔离」当成拒绝服务的理由。
        assert!(enforce_runtime_network_policy("personal.codex", None).is_ok());
    }

    #[test]
    fn strict_business_report_schema_preserves_host_provenance() {
        let mut package = role_package(&[]);
        let root = std::env::temp_dir().join(format!("andx-report-schema-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("report.json"),
            serde_json::to_vec(&json!({
                "type":"object","additionalProperties":false,"required":["schema_version","ok"],
                "properties":{"schema_version":{"const":"andx-report.v1"},"ok":{"const":true}}
            }))
            .unwrap(),
        )
        .unwrap();
        package.source_root = root.clone();
        let mut output = json!({"schema_version":"workflow_runtime_result.v1","provider":"host",
            "report":{"schema_version":"andx-report.v1","ok":true}});
        assert!(validate_runtime_output(&package, "report.json", &output).is_ok());
        output["report"]["ok"] = json!(false);
        assert!(validate_runtime_output(&package, "report.json", &output).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn role_package(roles: &[(&str, super::super::WorkflowRole)]) -> WorkflowPackage {
        let mut package: WorkflowPackage = serde_json::from_value(serde_json::json!({
            "schema_version": "workflow_package.v1",
            "id": "test.roles",
            "version": "1.0.0",
            "name": "Roles",
            "min_agent_version": "0.3.90",
            "steps": [],
            "artifacts": [],
            "ui": { "mode": "standard" }
        }))
        .unwrap();
        for (id, role) in roles {
            package.roles.insert(id.to_string(), role.clone());
        }
        package
    }

    fn role_step(role_id: &str, provider: &str, tool_policy: &str, prompt: &str) -> WorkflowStep {
        serde_json::from_value(serde_json::json!({
            "id": "STEP",
            "title": "Step",
            "kind": "runtime",
            "execution_mode": "sync",
            "role_id": role_id,
            "runtime": {
                "provider": provider,
                "prompt": prompt,
                "tool_policy": tool_policy
            }
        }))
        .unwrap()
    }

    /// `cli:` 别名要按目标名分发，并只把 model 段原样转给 CLI。
    #[test]
    fn cli_model_alias_is_forwarded_to_the_matching_cli() {
        assert_eq!(
            strip_cli_model_prefix(Some("cli:codex:gpt-5-codex")),
            Some("gpt-5-codex")
        );
        assert_eq!(
            strip_cli_model_prefix(Some("cli:github-copilot:claude-sonnet-4-5")),
            Some("claude-sonnet-4-5")
        );
        // 未声明 / 非 cli 命名空间 -> 不透传。
        assert_eq!(strip_cli_model_prefix(None), None);
        assert_eq!(strip_cli_model_prefix(Some("himind:svc:x")), None);

        // 目标名写错要在启动前拒绝：`cli:codex:` 不能喂给 Copilot。
        let error = enforce_model_namespace("personal.github-copilot", Some("cli:codex:gpt-5"))
            .unwrap_err();
        assert!(error.to_string().contains("cli target must be"), "{error}");
        assert!(enforce_model_namespace(
            "personal.github-copilot",
            Some("cli:github-copilot:gpt-4.1")
        )
        .is_ok());
        assert!(enforce_model_namespace("personal.codex", Some("cli:codex:gpt-5-codex")).is_ok());
        // himind 别名不能发给 CLI。
        assert!(enforce_model_namespace("personal.codex", Some("himind:svc:x")).is_err());
    }

    #[test]
    fn acp_readonly_risk_cannot_inherit_empty_or_full_access_declaration() {
        for risk in ["read_only", "READ_ONLY", "R1"] {
            for declared in ["", "full_access", "workspace_write", "read_only"] {
                assert_eq!(super::acp_permission_mode(risk, declared), "read_only");
            }
        }
        // Ordinary unmarked workflows retain their configured legacy policy.
        assert_eq!(super::acp_permission_mode("R2", ""), "");
        assert_eq!(
            super::acp_permission_mode("R2", "full_access"),
            "full_access"
        );
    }

    #[test]
    fn acp_model_alias_is_split_and_provider_matched() {
        let extracted =
            strip_acp_model_prefix("acp.claude", Some("acp:claude:claude-sonnet-4-5")).unwrap();
        assert_eq!(extracted, Some("claude-sonnet-4-5"));

        // 别名里的 provider 段带不带 `acp.` 都接受。
        assert_eq!(
            strip_acp_model_prefix("acp.claude", Some("acp:acp.claude:claude-opus-4-1")).unwrap(),
            Some("claude-opus-4-1")
        );
        // 未声明 -> 不切换。
        assert_eq!(strip_acp_model_prefix("acp.claude", None).unwrap(), None);

        // provider 段与步骤不一致：包写错了，必须拒绝。
        let mismatch = strip_acp_model_prefix("acp.claude", Some("acp:codex:gpt-5")).unwrap_err();
        assert!(
            mismatch.to_string().contains("does not match"),
            "{mismatch}"
        );
        // 非 acp 命名空间不能进 acp 分支。
        assert!(strip_acp_model_prefix("acp.claude", Some("himind:svc:x")).is_err());
        // 缺 model 段。
        assert!(strip_acp_model_prefix("acp.claude", Some("acp:claude:")).is_err());
    }

    /// 只读步骤必须走 read-only 权限模式：它不创建写授权，也就不要求调用方
    /// 拥有目标目录的 WRITE_DAC / WRITE_OWNER。
    #[test]
    fn only_read_only_risk_steps_request_read_only_access() {
        use crate::runtime::deepseek_harness::WorkflowAccess;
        assert_eq!(workflow_access_for_risk("read_only"), WorkflowAccess::Read);
        assert_eq!(workflow_access_for_risk("READ_ONLY"), WorkflowAccess::Read);
        assert_eq!(workflow_access_for_risk("R1"), WorkflowAccess::Read);
        // 任何可能写盘或执行进程的等级都按可写处理：宁可多要权限，
        // 也不能让需要写盘的步骤静默退化成只读。
        for risk in [
            "local_write",
            "R2",
            "process",
            "network",
            "R3",
            "R4",
            "system",
            "",
            "unknown",
        ] {
            assert_eq!(
                workflow_access_for_risk(risk),
                WorkflowAccess::Write,
                "risk={risk}"
            );
        }
    }

    #[test]
    fn model_namespace_must_match_the_runtime() {
        assert!(enforce_model_namespace("himind.builtin", Some("himind:svc:x")).is_ok());
        assert!(enforce_model_namespace("acp.claude", Some("acp:claude:x")).is_ok());
        assert!(enforce_model_namespace("himind.builtin", None).is_ok());

        let builtin_with_acp =
            enforce_model_namespace("himind.builtin", Some("acp:claude:x")).unwrap_err();
        assert!(
            builtin_with_acp.to_string().contains("acp:"),
            "{builtin_with_acp}"
        );
        let acp_with_himind =
            enforce_model_namespace("acp.claude", Some("himind:svc:x")).unwrap_err();
        assert!(
            acp_with_himind.to_string().contains("himind:"),
            "{acp_with_himind}"
        );
        assert!(enforce_model_namespace("himind.builtin", Some("bare-model")).is_err());
    }

    #[test]
    fn codex_workflow_access_preserves_read_only_verification_and_explicit_full_access() {
        for (risk, mode, expected) in [
            ("local_write", "", "workspace-write"),
            ("local_write", "workspace_write", "workspace-write"),
            ("local_write", "full_access", "danger-full-access"),
            ("read_only", "full_access", "read-only"),
            ("R1", "", "read-only"),
        ] {
            assert_eq!(
                codex_workflow_sandbox(workflow_access_with_permission(risk, "default", mode))
                    .unwrap(),
                expected
            );
        }
        assert!(codex_workflow_sandbox(workflow_access_with_permission(
            "local_write",
            "files_only",
            "full_access"
        ))
        .is_err());
    }

    #[test]
    fn full_access_requires_explicit_mode_and_preserves_read_and_files_only_limits() {
        use crate::runtime::deepseek_harness::WorkflowAccess;
        assert_eq!(
            workflow_access_with_permission("R2", "default", "full_access"),
            WorkflowAccess::Full
        );
        assert_eq!(
            workflow_access_with_permission("R2", "default", ""),
            WorkflowAccess::Write
        );
        assert_eq!(
            workflow_access_with_permission("R1", "default", "full_access"),
            WorkflowAccess::Read
        );
        assert_eq!(
            workflow_access_with_permission("R2", "files_only", "full_access"),
            WorkflowAccess::FilesOnly
        );
        assert!(
            super::super::validate_runtime_permission_mode("personal.codex", "full_access").is_ok()
        );
        assert!(super::super::validate_runtime_permission_mode(
            "personal.github-copilot",
            "full_access"
        )
        .is_err());
        assert!(
            super::super::validate_runtime_permission_mode("acp.claude", "full_access").is_ok()
        );
        assert!(
            super::super::validate_runtime_permission_mode("acp.opencode", "full_access").is_ok()
        );
    }

    #[test]
    fn mission_codex_schema_preserves_verification_bindings_and_negative_verdicts() {
        let mut package = role_package(&[]);
        assert!(mission_codex_report_schema(&package, &json!({})).is_none());
        package.id = "com.himind.mission.schema-test".into();
        let delivery = mission_codex_report_schema(&package, &json!({})).unwrap();
        let check = jsonschema::validator_for(&delivery).unwrap();
        assert!(check.is_valid(&json!({"passed":false,"summary":"not ready","evidence":[]})));
        assert!(!check.is_valid(&json!({"passed":"true","summary":"ready","evidence":[]})));
        let review =
            mission_codex_report_schema(&package, &json!({"candidate_before":{},"host_checks":[]}))
                .unwrap();
        let check = jsonschema::validator_for(&review).unwrap();
        assert!(!check.is_valid(&json!({"passed":true,"summary":"trust me","evidence":[]})));
        assert!(check.is_valid(&json!({"passed":false,"verified_task_ids":["task"],"plan_sha256":"plan",
            "candidate":{"candidate_id":"candidate","commit_sha":"commit","tree_digest":"tree","status_digest":"status"},
            "checks":[{"command":"node --test","exit_code":1,"detail":"host failure"}],"reasons":["failed check"]})));
    }

    #[cfg(windows)]
    #[test]
    fn mission_codex_native_schema_and_standalone_identity_reach_cli() {
        use crate::runtime::process::codex_test_support::Environment;
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let source = env.root.join("schema-cli.rs");
        std::fs::write(&source, r##"
use std::{env,fs,io::{Read,Write}};
fn main(){
 let args:Vec<String>=env::args().collect();
 if args.iter().any(|a|a=="--version"){println!("codex-cli 0.169.0-schema-fixture");return;}
 assert!(env::var_os("CODEX_WINDOWS_REGISTERED_CORE").is_none(),"inherited Desktop Core identity");
 assert!(env::var_os("CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY").is_none(),"inherited Desktop package identity");
 assert!(args.windows(2).any(|a|a[0]=="-s" && a[1]=="read-only"),"native read-only sandbox changed");
 let root=env::current_dir().unwrap();
 let schema=&args.windows(2).find(|a|a[0]=="--output-schema").expect("native schema argument missing")[1];
 fs::copy(schema,root.join("schema-seen.json")).unwrap();
 fs::write(root.join("schema-path.txt"),schema).unwrap();
 let mut input=String::new();std::io::stdin().read_to_string(&mut input).unwrap();
 let text=r#"{"passed":true,"summary":"fixture","evidence":[]}"#;
 let result=&args.windows(2).find(|a|a[0]=="-o").unwrap()[1];
 fs::write(result,text).unwrap();
 println!("{{\"type\":\"thread.started\",\"thread_id\":\"schema-fixture\"}}");
 println!("{{\"type\":\"item.completed\",\"item\":{{\"id\":\"final\",\"type\":\"agent_message\",\"text\":\"{}\"}}}}",text.replace('"',"\\\""));
 println!("{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}");
 std::io::stdout().flush().unwrap();
}
"##).unwrap();
        let exe = env.root.join("schema-cli.exe");
        let built = process::hidden_command("rustc")
            .arg(&source)
            .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        std::env::set_var("HIMIND_CODEX_EXECUTABLE", &exe);
        let mut package = role_package(&[]);
        package.id = "com.himind.mission.schema-test".into();
        let schema = mission_codex_report_schema(&package, &json!({})).unwrap();
        let desktop_identity = [
            "CODEX_WINDOWS_REGISTERED_CORE",
            "CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY",
        ]
        .map(|key| (key, std::env::var_os(key)));
        for (key, _) in &desktop_identity {
            std::env::set_var(key, "desktop-parent-fixture");
        }
        let result = execute_codex_outcome_with_resources(
            env.root.to_str().unwrap(),
            "native schema fixture",
            5,
            None,
            crate::runtime::deepseek_harness::WorkflowAccess::Read,
            &|| Ok(false),
            std::time::Duration::from_secs(1),
            None,
            Some("schema-fixture-attempt"),
            Some(&schema),
            None,
        );
        for (key, value) in desktop_identity {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let result = result.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result.text).unwrap()["passed"],
            true
        );
        assert_eq!(
            serde_json::from_slice::<Value>(
                &std::fs::read(env.root.join("schema-seen.json")).unwrap()
            )
            .unwrap(),
            schema
        );
        let path = std::fs::read_to_string(env.root.join("schema-path.txt")).unwrap();
        assert!(
            !std::path::Path::new(&path).exists(),
            "temporary schema must be removed after execution"
        );
    }

    #[test]
    fn role_overrides_step_runtime_settings() {
        let package = role_package(&[(
            "software.reviewer",
            super::super::WorkflowRole {
                optional: false,
                label: "代码审查".to_string(),
                brief: "只依据 diff 判断".to_string(),
                runtime_provider: "himind.fixture".to_string(),
                prompt: "审查这次改动".to_string(),
                tool_policy: "none".to_string(),
                model: String::new(),
            },
        )]);
        let step = role_step(
            "software.reviewer",
            "personal.codex",
            "default",
            "步骤原始提示",
        );
        let role = resolve_role(&package, &step).expect("declared role must resolve");
        // 角色声明的三项都优先于步骤声明：这是角色隔离的实质。
        assert_eq!(role.runtime_provider, "himind.fixture");
        assert_eq!(role.tool_policy, "none");
        assert_eq!(role.prompt, "审查这次改动");
        // brief 走独立段落，不混进 base prompt。
        assert!(role_prompt_prefix(role).contains("只依据 diff 判断"));
        assert!(role_prompt_prefix(role).starts_with("【你的角色】"));
    }

    #[test]
    fn role_without_config_falls_back_to_step_settings() {
        // 只声明 label 的角色是「标注负责人」，不该改变任何执行行为。
        let package = role_package(&[(
            "software.analyst",
            super::super::WorkflowRole {
                label: "需求分析".to_string(),
                ..Default::default()
            },
        )]);
        let step = role_step("software.analyst", "himind.fixture", "default", "原始提示");
        assert!(resolve_role(&package, &step).is_none());
    }

    #[test]
    fn undeclared_role_id_does_not_break_execution() {
        // 老包可能逐步迁移：步骤写了角色但包还没定义，此时按无角色处理而不是报错。
        let package = role_package(&[]);
        let step = role_step("software.mystery", "himind.fixture", "default", "原始提示");
        assert!(resolve_role(&package, &step).is_none());
        assert_eq!(
            role_prompt_prefix(&super::super::WorkflowRole::default()),
            ""
        );
    }
}
