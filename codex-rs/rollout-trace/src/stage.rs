use crate::model::AgentThreadId;
use crate::model::CodexTurnId;
use crate::model::InferenceCallId;
use crate::model::StageCodeCellId;
use crate::model::StageEvidenceRef;
use crate::model::StageId;
use crate::model::StageInvocationId;

/// Prerequisites claimed by a proposed stage reservation; a later producer owns emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReservationRequest {
    pub thread_id: AgentThreadId,
    pub codex_turn_id: CodexTurnId,
    pub inference_call_id: InferenceCallId,
    pub code_cell_id: StageCodeCellId,
    pub source_js: String,
    pub stage_id: StageId,
    pub invocation_id: StageInvocationId,
    pub parent_invocation_id: Option<StageInvocationId>,
    pub evidence_refs: Vec<StageEvidenceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReservationOutcome {
    pub attempt: u32,
}
