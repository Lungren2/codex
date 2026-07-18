use crate::agent::AgentStatus;
use crate::agent::control::SpawnAgentForkMode;
use crate::agent::control::SpawnAgentOptions;
use crate::agent::exceeds_thread_spawn_depth_limit;
use crate::agent::next_thread_spawn_depth;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::multi_agents_common::apply_requested_spawn_agent_model_overrides;
use crate::tools::handlers::multi_agents_common::apply_spawn_agent_service_tier;
use crate::tools::handlers::multi_agents_common::build_agent_spawn_config;
use crate::tools::handlers::multi_agents_common::collab_spawn_error;
use crate::tools::handlers::multi_agents_common::reject_full_fork_spawn_overrides;
use crate::tools::handlers::multi_agents_common::thread_spawn_source;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::user_input::UserInput;
use codex_rollout_trace::StageResult;
use codex_rollout_trace::StageStatus;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_output_truncation::approx_token_count;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

const NAMESPACE: &str = "workflow";
const TOOL_NAME: &str = "run";
const WORKFLOW_VALUE_MAX_TOKENS: usize = 8_000;
const WORKFLOW_STAGE_MAX_DURATION: Duration = Duration::from_secs(45 * 60);
const WORKFLOW_WORKER_CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct WorkflowRunArgs {
    stage_id: Option<String>,
    prompt: String,
    context: WorkflowContext,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    service_tier: Option<String>,
    output_schema: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct WorkflowContext {
    mode: WorkflowContextMode,
    turns: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorkflowContextMode {
    Fresh,
    All,
    LastN,
}

#[derive(Clone, Debug, Serialize)]
struct WorkflowRunResult {
    #[serde(flatten)]
    stage: StageResult,
}

pub(crate) struct WorkflowRunHandler;

impl ToolExecutor<ToolInvocation> for WorkflowRunHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced(NAMESPACE, TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        workflow_run_spec()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async move { run(invocation).await.map(boxed_tool_output) })
    }
}

impl CoreToolRuntime for WorkflowRunHandler {
    fn waits_for_runtime_cancellation(&self) -> bool {
        true
    }
}

impl ToolOutput for WorkflowRunResult {
    fn log_preview(&self) -> String {
        format!("workflow stage {} finished", self.stage.invocation_id)
    }

    fn success_for_logging(&self) -> bool {
        matches!(self.stage.status, StageStatus::Completed)
    }

    fn to_response_item(
        &self,
        call_id: &str,
        payload: &ToolPayload,
    ) -> codex_protocol::models::ResponseInputItem {
        FunctionToolOutput::from_text(
            serde_json::to_string(self).unwrap_or_default(),
            Some(self.success_for_logging()),
        )
        .to_response_item(call_id, payload)
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

async fn run(invocation: ToolInvocation) -> Result<WorkflowRunResult, FunctionCallError> {
    let ToolInvocation {
        session,
        turn,
        cancellation_token,
        call_id,
        source: call_source,
        payload,
        ..
    } = invocation;
    let ToolPayload::Function { arguments } = payload else {
        return Err(FunctionCallError::RespondToModel(
            "workflow.run received unsupported payload".to_string(),
        ));
    };
    let args: WorkflowRunArgs = serde_json::from_str(&arguments).map_err(|err| {
        FunctionCallError::RespondToModel(format!("failed to parse workflow.run arguments: {err}"))
    })?;
    validate_prompt(&args.prompt)?;
    let fork_mode = context_fork_mode(&args.context)?;
    if matches!(fork_mode.as_ref(), Some(SpawnAgentForkMode::FullHistory)) {
        reject_full_fork_spawn_overrides(
            /*agent_type*/ None,
            args.model.as_deref(),
            args.reasoning_effort.clone(),
        )?;
    }
    let child_depth = next_thread_spawn_depth(&turn.session_source);
    if exceeds_thread_spawn_depth_limit(child_depth, turn.config.agent_max_depth) {
        return Err(FunctionCallError::RespondToModel(
            "Workflow worker depth limit reached.".to_string(),
        ));
    }
    let mut config =
        build_agent_spawn_config(&session.get_base_instructions().await, turn.as_ref())?;
    if let Some(service_tier) = args.service_tier.as_ref() {
        config.service_tier = Some(service_tier.clone());
    }
    apply_requested_spawn_agent_model_overrides(
        session.as_ref(),
        turn.as_ref(),
        &mut config,
        args.model.as_deref(),
        args.reasoning_effort,
    )
    .await?;
    apply_spawn_agent_service_tier(
        session.as_ref(),
        &mut config,
        turn.config.service_tier.as_deref(),
        args.service_tier.as_deref(),
    )
    .await?;
    let context_manifest = json!({
        "mode": workflow_context_mode_name(args.context.mode),
        "turns": args.context.turns,
        "prompt_bytes": args.prompt.len(),
        "environment_ids": turn.environments.to_selections().into_iter().map(|selection| selection.environment_id).collect::<Vec<_>>(),
        "cwd": config.cwd.as_path().display().to_string(),
        "approval_policy": format!("{:?}", turn.approval_policy),
        "sandbox_policy": format!("{:?}", turn.sandbox_policy()),
    });
    let effective_settings = json!({
        "model": config.model,
        "reasoning_effort": config.model_reasoning_effort,
        "service_tier": config.service_tier,
    });
    let parent_runtime_cell_id = match call_source {
        ToolCallSource::CodeMode { cell_id, .. } => cell_id,
        ToolCallSource::Direct => {
            return Err(FunctionCallError::Fatal(
                "workflow.run bypassed the code-mode stage kernel".to_string(),
            ));
        }
    };
    let source = thread_spawn_source(
        session.thread_id,
        &turn.session_source,
        child_depth,
        /*agent_role*/ None,
        /*task_name*/ None,
    )?;
    let reserved_at_unix_ms = unix_time_ms();
    let deadline = tokio::time::Instant::now() + WORKFLOW_STAGE_MAX_DURATION;
    let deadline_at_unix_ms = reserved_at_unix_ms
        .saturating_add(i64::try_from(WORKFLOW_STAGE_MAX_DURATION.as_millis()).unwrap_or(i64::MAX));
    let mut result = WorkflowRunResult {
        stage: StageResult {
            run_id: session.thread_id.to_string(),
            stage_id: args.stage_id.clone().unwrap_or_else(|| call_id.clone()),
            invocation_id: call_id.clone(),
            parent_invocation_id: None,
            attempt: 0,
            reserved_at_unix_ms,
            started_at_unix_ms: Some(reserved_at_unix_ms),
            finished_at_unix_ms: None,
            deadline_at_unix_ms,
            status: StageStatus::Reserved,
            output_claim: None,
            effective_settings,
            context_manifest,
            usage: serde_json::to_value(TokenUsage::default()).unwrap_or_default(),
            tool_evidence: Vec::new(),
            policy_violations: Vec::new(),
            error: None,
        },
    };
    let (stage_trace, reserved_stage) = session
        .services
        .rollout_thread_trace
        .code_cell_trace_context(turn.sub_id.clone(), parent_runtime_cell_id)
        .reserve_stage(result.stage.clone())
        .map_err(|err| {
            FunctionCallError::Fatal(format!(
                "workflow stage reservation persistence failed: {err:#}"
            ))
        })?;
    result.stage = reserved_stage;

    let input = vec![UserInput::Text {
        text: args.prompt,
        text_elements: Vec::new(),
    }];
    let spawn_result = tokio::select! {
        biased;
        _ = cancellation_token.cancelled() => {
            terminalize_signal(
                &stage_trace,
                &mut result,
                StageCompletion::Cancelled,
                args.output_schema.is_some(),
            )?;
            return Ok(result);
        }
        () = tokio::time::sleep_until(deadline) => {
            terminalize_signal(
                &stage_trace,
                &mut result,
                StageCompletion::TimedOut,
                args.output_schema.is_some(),
            )?;
            return Ok(result);
        }
        spawned = session.services.agent_control.spawn_workflow_worker(
            config,
            input,
            args.output_schema.clone(),
            source,
            SpawnAgentOptions {
                fork_parent_spawn_call_id: fork_mode.as_ref().map(|_| call_id.clone()),
                fork_mode,
                parent_thread_id: Some(session.thread_id),
                environments: Some(turn.environments.to_selections()),
            },
        ) => spawned,
    };
    let spawned = match spawn_result {
        Ok(spawned) => spawned,
        Err(error) => {
            result.stage.status = StageStatus::WorkerFailed;
            result.stage.finished_at_unix_ms = Some(unix_time_ms());
            result.stage.error = Some(collab_spawn_error(error).to_string());
            persist_terminal(&stage_trace, &result.stage)?;
            return Ok(result);
        }
    };
    let thread_id = spawned.thread_id;
    result
        .stage
        .tool_evidence
        .push(format!("worker:{thread_id}"));
    let status_result = tokio::select! {
        biased;
        _ = cancellation_token.cancelled() => {
            terminalize_signal(
                &stage_trace,
                &mut result,
                StageCompletion::Cancelled,
                args.output_schema.is_some(),
            )?;
            let _ = tokio::time::timeout(
                WORKFLOW_WORKER_CLEANUP_TIMEOUT,
                session.services.agent_control.interrupt_agent(thread_id),
            )
            .await;
            return Ok(result);
        }
        () = tokio::time::sleep_until(deadline) => {
            terminalize_signal(
                &stage_trace,
                &mut result,
                StageCompletion::TimedOut,
                args.output_schema.is_some(),
            )?;
            let _ = tokio::time::timeout(
                WORKFLOW_WORKER_CLEANUP_TIMEOUT,
                session.services.agent_control.interrupt_agent(thread_id),
            )
            .await;
            return Ok(result);
        }
        status = session.services.agent_control.subscribe_status(thread_id) => status,
    };
    let mut status_rx = match status_result {
        Ok(status_rx) => status_rx,
        Err(error) => {
            result.stage.status = StageStatus::Crashed;
            result.stage.finished_at_unix_ms = Some(unix_time_ms());
            result.stage.error = Some(collab_spawn_error(error).to_string());
            persist_terminal(&stage_trace, &result.stage)?;
            return Ok(result);
        }
    };
    let completion = loop {
        let status = status_rx.borrow().clone();
        if !matches!(status, AgentStatus::PendingInit | AgentStatus::Running) {
            break StageCompletion::Worker(status);
        }
        tokio::select! {
            changed = status_rx.changed() => {
                if changed.is_err() {
                    break StageCompletion::Worker(AgentStatus::NotFound);
                }
            }
            _ = cancellation_token.cancelled() => {
                break StageCompletion::Cancelled;
            }
            () = tokio::time::sleep_until(deadline) => {
                break StageCompletion::TimedOut;
            }
        }
    };
    if matches!(
        &completion,
        StageCompletion::Cancelled | StageCompletion::TimedOut
    ) {
        terminalize_signal(
            &stage_trace,
            &mut result,
            completion,
            args.output_schema.is_some(),
        )?;
        let _ = tokio::time::timeout(WORKFLOW_WORKER_CLEANUP_TIMEOUT, async {
            let _ = session
                .services
                .agent_control
                .interrupt_agent(thread_id)
                .await;
            wait_for_worker_cleanup(&mut status_rx).await
        })
        .await;
        return Ok(result);
    }
    result.stage.usage = serde_json::to_value(
        session
            .services
            .agent_control
            .get_agent_last_token_usage(thread_id)
            .await
            .unwrap_or_default(),
    )
    .unwrap_or_default();
    apply_terminal_completion(&mut result, completion, args.output_schema.is_some());
    result.stage.finished_at_unix_ms = Some(unix_time_ms());
    persist_terminal(&stage_trace, &result.stage)?;
    Ok(result)
}

fn persist_terminal(
    stage_trace: &codex_rollout_trace::StageTraceContext,
    result: &StageResult,
) -> Result<(), FunctionCallError> {
    stage_trace.record_terminal(result.clone()).map_err(|err| {
        FunctionCallError::Fatal(format!(
            "workflow stage terminal persistence failed: {err:#}"
        ))
    })
}

fn terminalize_signal(
    stage_trace: &codex_rollout_trace::StageTraceContext,
    result: &mut WorkflowRunResult,
    completion: StageCompletion,
    schema_constrained: bool,
) -> Result<(), FunctionCallError> {
    apply_terminal_completion(result, completion, schema_constrained);
    result.stage.finished_at_unix_ms = Some(unix_time_ms());
    persist_terminal(stage_trace, &result.stage)
}

fn validate_prompt(prompt: &str) -> Result<(), FunctionCallError> {
    if prompt.trim().is_empty() {
        return Err(FunctionCallError::RespondToModel(
            "workflow.run prompt must not be empty".to_string(),
        ));
    }
    let prompt_tokens = approx_token_count(prompt);
    if prompt_tokens > WORKFLOW_VALUE_MAX_TOKENS {
        return Err(FunctionCallError::RespondToModel(format!(
            "workflow.run prompt is approximately {prompt_tokens} tokens; maximum is {WORKFLOW_VALUE_MAX_TOKENS} tokens"
        )));
    }
    Ok(())
}

fn context_fork_mode(
    context: &WorkflowContext,
) -> Result<Option<SpawnAgentForkMode>, FunctionCallError> {
    match (context.mode, context.turns) {
        (WorkflowContextMode::Fresh, None) => Ok(None),
        (WorkflowContextMode::All, None) => Ok(Some(SpawnAgentForkMode::FullHistory)),
        (WorkflowContextMode::LastN, Some(turns)) if turns > 0 => {
            Ok(Some(SpawnAgentForkMode::LastNTurns(turns)))
        }
        (WorkflowContextMode::LastN, _) => Err(FunctionCallError::RespondToModel(
            "workflow.run context.turns must be a positive integer for last_n mode".to_string(),
        )),
        (WorkflowContextMode::Fresh | WorkflowContextMode::All, Some(_)) => {
            Err(FunctionCallError::RespondToModel(
                "workflow.run context.turns is only valid for last_n mode".to_string(),
            ))
        }
    }
}

async fn wait_for_worker_cleanup(
    status_rx: &mut tokio::sync::watch::Receiver<AgentStatus>,
) -> AgentStatus {
    loop {
        let status = status_rx.borrow().clone();
        if !matches!(status, AgentStatus::PendingInit | AgentStatus::Running) {
            return status;
        }
        if status_rx.changed().await.is_err() {
            return AgentStatus::NotFound;
        }
    }
}

enum StageCompletion {
    Worker(AgentStatus),
    Cancelled,
    TimedOut,
}

enum TerminalValue {
    Value(Value),
    Invalid(String),
    TooLarge,
}

fn apply_terminal_completion(
    result: &mut WorkflowRunResult,
    completion: StageCompletion,
    schema_constrained: bool,
) {
    let result = &mut result.stage;
    match completion {
        StageCompletion::Cancelled => {
            result.status = StageStatus::Cancelled;
            result.error = Some("workflow stage was cancelled".to_string());
        }
        StageCompletion::TimedOut => {
            result.status = StageStatus::TimedOut;
            result.error = Some(format!(
                "workflow stage exceeded its deadline {}",
                result.deadline_at_unix_ms
            ));
        }
        StageCompletion::Worker(status) => {
            apply_worker_terminal_status(result, status, schema_constrained)
        }
    }
}

fn apply_worker_terminal_status(
    result: &mut StageResult,
    status: AgentStatus,
    schema_constrained: bool,
) {
    match status {
        AgentStatus::Completed(message) => {
            let message = message.unwrap_or_default();
            match bounded_terminal_value(message, schema_constrained) {
                TerminalValue::Value(output) => {
                    result.status = StageStatus::Completed;
                    result.output_claim = Some(output);
                }
                TerminalValue::Invalid(error) => {
                    result.status = StageStatus::InvalidOutput;
                    result.error = Some(error);
                }
                TerminalValue::TooLarge => record_output_bound_violation(result),
            }
        }
        AgentStatus::Interrupted => {
            result.status = StageStatus::WorkerFailed;
            result.error = Some("workflow worker was interrupted".to_string());
        }
        AgentStatus::Errored(message) => {
            match bounded_terminal_value(message.clone(), /*parse_json*/ false) {
                TerminalValue::Value(output) => result.output_claim = Some(output),
                TerminalValue::TooLarge => record_output_bound_violation(result),
                TerminalValue::Invalid(_) => {}
            }
            if !matches!(result.status, StageStatus::BoundExceeded) {
                result.status = StageStatus::WorkerFailed;
                result.error = Some(message);
            }
        }
        AgentStatus::Shutdown => {
            result.status = StageStatus::WorkerFailed;
            result.error = Some("workflow worker shut down before completion".to_string());
        }
        AgentStatus::NotFound => {
            result.status = StageStatus::Crashed;
            result.error = Some("workflow worker disappeared before completion".to_string());
        }
        AgentStatus::PendingInit | AgentStatus::Running => {
            result.status = StageStatus::Crashed;
            result.error = Some("workflow stage collected a non-terminal worker".to_string());
        }
    }
}

fn bounded_terminal_value(message: String, parse_json: bool) -> TerminalValue {
    if approx_token_count(&message) > WORKFLOW_VALUE_MAX_TOKENS {
        return TerminalValue::TooLarge;
    }
    let value = if parse_json {
        match serde_json::from_str(&message) {
            Ok(value) => value,
            Err(err) => {
                return TerminalValue::Invalid(format!(
                    "workflow worker returned invalid schema-constrained JSON: {err}"
                ));
            }
        }
    } else {
        Value::String(message)
    };
    if approx_token_count(&value.to_string()) > WORKFLOW_VALUE_MAX_TOKENS {
        TerminalValue::TooLarge
    } else {
        TerminalValue::Value(value)
    }
}

fn record_output_bound_violation(result: &mut StageResult) {
    result.status = StageStatus::BoundExceeded;
    result.policy_violations.push("returned_bytes".to_string());
    result.error = Some(format!(
        "workflow worker output exceeded the {WORKFLOW_VALUE_MAX_TOKENS} token bound"
    ));
}

fn workflow_context_mode_name(mode: WorkflowContextMode) -> &'static str {
    match mode {
        WorkflowContextMode::Fresh => "fresh",
        WorkflowContextMode::All => "all",
        WorkflowContextMode::LastN => "last_n",
    }
}

fn unix_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

fn workflow_run_spec() -> ToolSpec {
    let parameters: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "stage_id": { "type": "string" },
            "prompt": { "type": "string" },
            "context": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["fresh", "all", "last_n"] },
                    "turns": { "type": "integer" }
                },
                "required": ["mode"],
                "additionalProperties": false
            },
            "model": { "type": "string" },
            "reasoning_effort": { "type": "string" },
            "service_tier": { "type": "string" },
            "output_schema": { "type": "object" }
        },
        "required": ["prompt", "context"],
        "additionalProperties": false
    }))
    .unwrap_or_default();
    ToolSpec::Namespace(ResponsesApiNamespace {
        name: NAMESPACE.to_string(),
        description: "Run terminal workflow workers from JavaScript code cells.".to_string(),
        tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
            name: TOOL_NAME.to_string(),
            description: "Run one child turn and return its terminal result.".to_string(),
            strict: false,
            defer_loading: None,
            parameters,
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "stage_id": { "type": "string" },
                    "invocation_id": { "type": "string" },
                    "parent_invocation_id": { "type": ["string", "null"] },
                    "attempt": { "type": "integer" },
                    "reserved_at_unix_ms": { "type": "integer" },
                    "started_at_unix_ms": { "type": ["integer", "null"] },
                    "finished_at_unix_ms": { "type": ["integer", "null"] },
                    "deadline_at_unix_ms": { "type": "integer" },
                    "status": { "type": "string", "enum": ["completed", "invalid_output", "timed_out", "cancelled", "crashed", "worker_failed", "bound_exceeded", "interrupted"] },
                    "output_claim": {},
                    "usage": { "type": "object" },
                    "effective_settings": { "type": "object" },
                    "context_manifest": { "type": "object" },
                    "tool_evidence": { "type": "array", "items": { "type": "string" } },
                    "policy_violations": { "type": "array", "items": { "type": "string" } },
                    "error": { "type": ["string", "null"] }
                },
                "required": ["run_id", "stage_id", "invocation_id", "parent_invocation_id", "attempt", "reserved_at_unix_ms", "started_at_unix_ms", "finished_at_unix_ms", "deadline_at_unix_ms", "status", "output_claim", "usage", "effective_settings", "context_manifest", "tool_evidence", "policy_violations", "error"],
                "additionalProperties": false
            })),
        })],
    })
}

#[cfg(test)]
#[path = "invocation_tests.rs"]
mod tests;
