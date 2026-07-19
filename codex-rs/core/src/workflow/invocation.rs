use crate::agent::AgentStatus;
use crate::agent::control::SpawnAgentForkMode;
use crate::agent::control::SpawnAgentOptions;
use crate::agent::exceeds_thread_spawn_depth_limit;
use crate::agent::next_thread_spawn_depth;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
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
use codex_protocol::ThreadId;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::user_input::UserInput;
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

const NAMESPACE: &str = "workflow";
const TOOL_NAME: &str = "run";
const WORKFLOW_VALUE_MAX_TOKENS: usize = 8_000;

#[derive(Debug, Deserialize)]
struct WorkflowRunArgs {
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

#[derive(Debug, Serialize)]
struct WorkflowRunResult {
    worker_id: String,
    thread_id: ThreadId,
    status: WorkflowRunStatus,
    output: Value,
    usage: TokenUsage,
    effective_settings: WorkflowEffectiveSettings,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum WorkflowRunStatus {
    Completed,
    Interrupted,
    Errored,
    Shutdown,
    NotFound,
    OutputTooLarge,
}

#[derive(Debug, Serialize)]
struct WorkflowEffectiveSettings {
    model: String,
    reasoning_effort: Option<ReasoningEffort>,
    service_tier: Option<String>,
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
        format!("workflow worker {} finished", self.worker_id)
    }

    fn success_for_logging(&self) -> bool {
        matches!(self.status, WorkflowRunStatus::Completed)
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
    let input = vec![UserInput::Text {
        text: args.prompt,
        text_elements: Vec::new(),
    }];
    let source = thread_spawn_source(
        session.thread_id,
        &turn.session_source,
        child_depth,
        /*agent_role*/ None,
        /*task_name*/ None,
    )?;
    let spawned = session
        .services
        .agent_control
        .spawn_workflow_worker(
            config,
            input,
            args.output_schema.clone(),
            source,
            SpawnAgentOptions {
                fork_parent_spawn_call_id: fork_mode.as_ref().map(|_| call_id),
                fork_mode,
                parent_thread_id: Some(session.thread_id),
                environments: Some(turn.environments.to_selections()),
            },
        )
        .await
        .map_err(collab_spawn_error)?;
    let thread_id = spawned.thread_id;
    let mut status_rx = session
        .services
        .agent_control
        .subscribe_status(thread_id)
        .await
        .map_err(collab_spawn_error)?;
    let terminal_status = loop {
        let status = status_rx.borrow().clone();
        if !matches!(status, AgentStatus::PendingInit | AgentStatus::Running) {
            break status;
        }
        tokio::select! {
            changed = status_rx.changed() => {
                if changed.is_err() {
                    break AgentStatus::NotFound;
                }
            }
            _ = cancellation_token.cancelled() => {
                let _ = session.services.agent_control.interrupt_agent(thread_id).await;
                break wait_for_worker_cleanup(&mut status_rx).await;
            }
        }
    };
    if cancellation_token.is_cancelled() {
        return Err(FunctionCallError::RespondToModel(
            "workflow.run was cancelled".to_string(),
        ));
    }
    let config = session
        .services
        .agent_control
        .get_agent_config_snapshot(thread_id)
        .await
        .ok_or_else(|| {
            FunctionCallError::RespondToModel(format!(
                "workflow worker {thread_id} disappeared before its result was collected"
            ))
        })?;
    let usage = session
        .services
        .agent_control
        .get_agent_last_token_usage(thread_id)
        .await
        .unwrap_or_default();
    let (status, output) = terminal_output(terminal_status, args.output_schema.is_some())?;
    Ok(WorkflowRunResult {
        worker_id: thread_id.to_string(),
        thread_id,
        status,
        output,
        usage,
        effective_settings: WorkflowEffectiveSettings {
            model: config.model,
            reasoning_effort: config.reasoning_effort,
            service_tier: config.service_tier,
        },
    })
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

fn terminal_output(
    status: AgentStatus,
    schema_constrained: bool,
) -> Result<(WorkflowRunStatus, Value), FunctionCallError> {
    match status {
        AgentStatus::Completed(message) => {
            let message = message.unwrap_or_default();
            bounded_terminal_value(message, schema_constrained)?.map_or_else(
                || Ok((WorkflowRunStatus::OutputTooLarge, Value::Null)),
                |output| Ok((WorkflowRunStatus::Completed, output)),
            )
        }
        AgentStatus::Interrupted => Ok((WorkflowRunStatus::Interrupted, Value::Null)),
        AgentStatus::Errored(message) => {
            bounded_terminal_value(message, /*parse_json*/ false)?.map_or_else(
                || Ok((WorkflowRunStatus::OutputTooLarge, Value::Null)),
                |output| Ok((WorkflowRunStatus::Errored, output)),
            )
        }
        AgentStatus::Shutdown => Ok((WorkflowRunStatus::Shutdown, Value::Null)),
        AgentStatus::NotFound => Ok((WorkflowRunStatus::NotFound, Value::Null)),
        AgentStatus::PendingInit | AgentStatus::Running => Err(FunctionCallError::Fatal(
            "workflow.run attempted to collect a non-terminal worker".to_string(),
        )),
    }
}

fn bounded_terminal_value(
    message: String,
    parse_json: bool,
) -> Result<Option<Value>, FunctionCallError> {
    if approx_token_count(&message) > WORKFLOW_VALUE_MAX_TOKENS {
        return Ok(None);
    }
    let value = if parse_json {
        serde_json::from_str(&message).map_err(|err| {
            FunctionCallError::RespondToModel(format!(
                "workflow worker returned invalid schema-constrained JSON: {err}"
            ))
        })?
    } else {
        Value::String(message)
    };
    let serialized = serde_json::to_string(&value).map_err(|err| {
        FunctionCallError::Fatal(format!("failed to serialize workflow worker output: {err}"))
    })?;
    Ok((approx_token_count(&serialized) <= WORKFLOW_VALUE_MAX_TOKENS).then_some(value))
}

fn workflow_run_spec() -> ToolSpec {
    let parameters: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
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
                    "worker_id": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "status": { "type": "string", "enum": ["completed", "interrupted", "errored", "shutdown", "not_found", "output_too_large"] },
                    "output": {},
                    "usage": { "type": "object" },
                    "effective_settings": { "type": "object" }
                },
                "required": ["worker_id", "thread_id", "status", "output", "usage", "effective_settings"],
                "additionalProperties": false
            })),
        })],
    })
}

#[cfg(test)]
#[path = "invocation_tests.rs"]
mod tests;
