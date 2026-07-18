use codex_protocol::ToolName;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::CellId;
use crate::CodeModeToolKind;
use crate::FunctionCallOutputContentItem;
use crate::ToolDefinition;

pub const DEFAULT_EXEC_YIELD_TIME_MS: u64 = 10_000;
pub const DEFAULT_WAIT_YIELD_TIME_MS: u64 = 10_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS_PER_EXEC_CALL: usize = 10_000;
pub const DEFAULT_MAX_SOURCE_BYTES_PER_SESSION: usize = 256 * 1024;
pub const DEFAULT_MAX_CELLS_PER_SESSION: u64 = 64;
pub const DEFAULT_MAX_CONCURRENT_CELLS_PER_SESSION: usize = 8;
pub const DEFAULT_MAX_NESTED_TOOL_CALLS_PER_SESSION: u64 = 128;
pub const DEFAULT_MAX_CONCURRENT_NESTED_TOOL_CALLS_PER_SESSION: usize = 8;
pub const DEFAULT_MAX_STORED_BYTES_PER_SESSION: usize = 1024 * 1024;
pub const DEFAULT_MAX_RETURNED_BYTES_PER_CELL: usize = 1024 * 1024;
pub const DEFAULT_MAX_SESSION_RUNTIME_MS: u64 = 45 * 60 * 1000;

/// Host-owned hard bounds for one code-mode session.
///
/// These limits are intentionally not part of [`ExecuteRequest`]: isolate code
/// cannot widen its own authority by changing an invocation payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeBounds {
    pub max_source_bytes: usize,
    pub max_cells: u64,
    pub max_concurrent_cells: usize,
    pub max_nested_tool_calls: u64,
    pub max_concurrent_nested_tool_calls: usize,
    pub max_stored_bytes: usize,
    pub max_returned_bytes: usize,
    pub max_runtime_ms: u64,
}

impl Default for RuntimeBounds {
    fn default() -> Self {
        Self {
            max_source_bytes: DEFAULT_MAX_SOURCE_BYTES_PER_SESSION,
            max_cells: DEFAULT_MAX_CELLS_PER_SESSION,
            max_concurrent_cells: DEFAULT_MAX_CONCURRENT_CELLS_PER_SESSION,
            max_nested_tool_calls: DEFAULT_MAX_NESTED_TOOL_CALLS_PER_SESSION,
            max_concurrent_nested_tool_calls: DEFAULT_MAX_CONCURRENT_NESTED_TOOL_CALLS_PER_SESSION,
            max_stored_bytes: DEFAULT_MAX_STORED_BYTES_PER_SESSION,
            max_returned_bytes: DEFAULT_MAX_RETURNED_BYTES_PER_CELL,
            max_runtime_ms: DEFAULT_MAX_SESSION_RUNTIME_MS,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExecuteRequest {
    pub tool_call_id: String,
    pub enabled_tools: Vec<ToolDefinition>,
    pub source: String,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WaitRequest {
    pub cell_id: CellId,
    pub yield_time_ms: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WaitToPendingRequest {
    pub cell_id: CellId,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum WaitOutcome {
    LiveCell(RuntimeResponse),
    MissingCell(RuntimeResponse),
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum ExecuteToPendingOutcome {
    Pending {
        cell_id: CellId,
        content_items: Vec<FunctionCallOutputContentItem>,
        pending_tool_call_ids: Vec<String>,
    },
    Completed(RuntimeResponse),
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum WaitToPendingOutcome {
    LiveCell(ExecuteToPendingOutcome),
    MissingCell(RuntimeResponse),
}

impl From<WaitOutcome> for RuntimeResponse {
    fn from(outcome: WaitOutcome) -> Self {
        match outcome {
            WaitOutcome::LiveCell(response) | WaitOutcome::MissingCell(response) => response,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum RuntimeResponse {
    Yielded {
        cell_id: CellId,
        content_items: Vec<FunctionCallOutputContentItem>,
    },
    Terminated {
        cell_id: CellId,
        content_items: Vec<FunctionCallOutputContentItem>,
    },
    Result {
        cell_id: CellId,
        content_items: Vec<FunctionCallOutputContentItem>,
        error_text: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CodeModeNestedToolCall {
    pub cell_id: CellId,
    pub runtime_tool_call_id: String,
    pub tool_name: ToolName,
    pub tool_kind: CodeModeToolKind,
    pub input: Option<JsonValue>,
}
