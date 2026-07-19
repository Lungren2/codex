use std::collections::BTreeMap;
use std::collections::BTreeSet;

use anyhow::Result;
use anyhow::bail;
use serde_json::Value;

use crate::model::StageStatus;
use crate::raw_event::RawTraceEvent;
use crate::raw_event::RawTraceEventPayload;
use crate::reducer::validated_inference_response_items;
use crate::stage::StageReservationOutcome;
use crate::stage::StageReservationRequest;

#[derive(Debug)]
pub(super) struct SyncedTraceState {
    rollout_id: String,
    threads: BTreeSet<String>,
    turns: BTreeMap<String, String>,
    inferences: BTreeMap<String, (String, String)>,
    pending_code_cells: BTreeMap<String, PendingCodeCell>,
    terminal_code_cells: BTreeMap<String, Vec<MaterializedCodeCell>>,
    code_cells: BTreeMap<String, MaterializedCodeCell>,
    evidence: BTreeSet<String>,
    stages: BTreeMap<String, (String, u32)>,
}

#[derive(Debug)]
struct PendingCodeCell {
    thread_id: String,
    codex_turn_id: String,
    source_js: String,
}

#[derive(Debug, Clone)]
struct MaterializedCodeCell {
    thread_id: String,
    codex_turn_id: String,
    inference_call_id: String,
    source_js: String,
}

impl SyncedTraceState {
    pub(super) fn new(rollout_id: String) -> Self {
        Self {
            rollout_id,
            threads: BTreeSet::new(),
            turns: BTreeMap::new(),
            inferences: BTreeMap::new(),
            pending_code_cells: BTreeMap::new(),
            terminal_code_cells: BTreeMap::new(),
            code_cells: BTreeMap::new(),
            evidence: BTreeSet::new(),
            stages: BTreeMap::new(),
        }
    }

    pub(super) fn observe_synced(
        &mut self,
        event: &RawTraceEvent,
        verified_evidence: &[String],
        response_payload: Option<&Value>,
    ) {
        self.evidence.extend(verified_evidence.iter().cloned());

        match &event.payload {
            RawTraceEventPayload::ThreadStarted { thread_id, .. } => {
                self.threads.insert(thread_id.clone());
            }
            RawTraceEventPayload::CodexTurnStarted {
                codex_turn_id,
                thread_id,
            } if self.threads.contains(thread_id) => {
                self.turns
                    .entry(codex_turn_id.clone())
                    .or_insert_with(|| thread_id.clone());
            }
            RawTraceEventPayload::InferenceStarted {
                inference_call_id,
                thread_id,
                codex_turn_id,
                ..
            } if self.turns.get(codex_turn_id) == Some(thread_id) => {
                self.inferences
                    .entry(inference_call_id.clone())
                    .or_insert_with(|| (thread_id.clone(), codex_turn_id.clone()));
            }
            RawTraceEventPayload::CodeCellStarted {
                model_visible_call_id,
                source_js,
                ..
            } => self.observe_code_cell_start(event, model_visible_call_id, source_js),
            RawTraceEventPayload::InferenceCompleted {
                inference_call_id,
                response_payload: payload_ref,
                ..
            } => {
                if let Some(response_payload) = response_payload {
                    self.materialize_code_cells(inference_call_id, payload_ref, response_payload);
                }
            }
            RawTraceEventPayload::InferenceFailed {
                inference_call_id,
                partial_response_payload,
                ..
            }
            | RawTraceEventPayload::InferenceCancelled {
                inference_call_id,
                partial_response_payload,
                ..
            } => {
                if let (Some(payload_ref), Some(response_payload)) =
                    (partial_response_payload, response_payload)
                {
                    self.materialize_code_cells(inference_call_id, payload_ref, response_payload);
                }
            }
            RawTraceEventPayload::StageReserved { stage }
                if stage.run_id.as_str() == self.rollout_id.as_str()
                    && stage.status == StageStatus::Reserved
                    && stage.attempt > 0
                    && self.code_cells.contains_key(stage.code_cell_id.as_str())
                    && stage
                        .parent_invocation_id
                        .as_ref()
                        .is_none_or(|parent| self.stages.contains_key(parent.as_str()))
                    && stage
                        .evidence_refs
                        .iter()
                        .all(|evidence| self.evidence.contains(evidence.as_str()))
                    && self
                        .next_attempt(stage.stage_id.as_str())
                        .is_ok_and(|attempt| attempt == stage.attempt) =>
            {
                self.stages
                    .entry(stage.invocation_id.as_str().to_string())
                    .or_insert_with(|| (stage.stage_id.as_str().to_string(), stage.attempt));
            }
            _ => {}
        }
    }

    pub(super) fn preflight(
        &self,
        request: &StageReservationRequest,
    ) -> Result<StageReservationOutcome> {
        if !self.threads.contains(&request.thread_id) {
            bail!("unknown stage thread: {}", request.thread_id);
        }
        let Some(turn_thread_id) = self.turns.get(&request.codex_turn_id) else {
            bail!("unknown stage Codex turn: {}", request.codex_turn_id);
        };
        if turn_thread_id != &request.thread_id {
            bail!(
                "stage Codex turn has foreign thread: {}",
                request.codex_turn_id
            );
        }
        let Some(inference) = self.inferences.get(&request.inference_call_id) else {
            bail!("unknown stage inference: {}", request.inference_call_id);
        };
        if inference.0 != request.thread_id || inference.1 != request.codex_turn_id {
            bail!(
                "stage inference has foreign ownership: {}",
                request.inference_call_id
            );
        }
        let Some(code_cell) = self.code_cells.get(request.code_cell_id.as_str()) else {
            bail!("unknown code cell for stage: {}", request.code_cell_id);
        };
        if code_cell.thread_id != request.thread_id
            || code_cell.codex_turn_id != request.codex_turn_id
            || code_cell.inference_call_id != request.inference_call_id
        {
            bail!(
                "stage code cell has foreign ownership: {}",
                request.code_cell_id
            );
        }
        if code_cell.source_js != request.source_js {
            bail!(
                "stage source does not match code cell: {}",
                request.code_cell_id
            );
        }
        if self.stages.contains_key(request.invocation_id.as_str()) {
            bail!("stage invocation is unavailable: {}", request.invocation_id);
        }
        if let Some(parent) = &request.parent_invocation_id
            && !self.stages.contains_key(parent.as_str())
        {
            bail!("stage reservation referenced unknown parent {parent}");
        }
        for evidence in &request.evidence_refs {
            if !self.evidence.contains(evidence.as_str()) {
                bail!("stage reservation referenced unknown evidence {evidence}");
            }
        }

        Ok(StageReservationOutcome {
            attempt: self.next_attempt(request.stage_id.as_str())?,
        })
    }

    fn observe_code_cell_start(
        &mut self,
        event: &RawTraceEvent,
        model_visible_call_id: &str,
        source_js: &str,
    ) {
        let Some(codex_turn_id) = &event.codex_turn_id else {
            return;
        };
        let Some(turn_thread_id) = self.turns.get(codex_turn_id) else {
            return;
        };
        if event
            .thread_id
            .as_ref()
            .is_some_and(|thread_id| thread_id != turn_thread_id)
        {
            return;
        }
        let thread_id = event.thread_id.as_ref().unwrap_or(turn_thread_id);
        let code_cell_id = format!("code_cell:{model_visible_call_id}");
        if self.code_cells.contains_key(&code_cell_id) {
            return;
        }
        self.pending_code_cells
            .entry(code_cell_id.clone())
            .or_insert_with(|| PendingCodeCell {
                thread_id: thread_id.clone(),
                codex_turn_id: codex_turn_id.clone(),
                source_js: source_js.to_string(),
            });
        self.try_materialize_code_cell(&code_cell_id);
    }

    fn materialize_code_cells(
        &mut self,
        inference_call_id: &str,
        payload_ref: &crate::payload::RawPayloadRef,
        response_payload: &Value,
    ) {
        let Some(inference) = self.inferences.get(inference_call_id).cloned() else {
            return;
        };
        let Ok(output_items) = validated_inference_response_items(response_payload, payload_ref)
        else {
            return;
        };

        for item in output_items {
            if item.get("type").and_then(Value::as_str) != Some("custom_tool_call")
                || item.get("name").and_then(Value::as_str) != Some("exec")
            {
                continue;
            }
            let (Some(call_id), Some(source_js)) = (
                item.get("call_id").and_then(Value::as_str),
                item.get("input").and_then(Value::as_str),
            ) else {
                continue;
            };
            let code_cell_id = format!("code_cell:{call_id}");
            self.terminal_code_cells
                .entry(code_cell_id.clone())
                .or_default()
                .push(MaterializedCodeCell {
                    thread_id: inference.0.clone(),
                    codex_turn_id: inference.1.clone(),
                    inference_call_id: inference_call_id.to_string(),
                    source_js: source_js.to_string(),
                });
            self.try_materialize_code_cell(&code_cell_id);
        }
    }

    fn try_materialize_code_cell(&mut self, code_cell_id: &str) {
        let Some(pending) = self.pending_code_cells.get(code_cell_id) else {
            return;
        };
        let Some(materialized) = self
            .terminal_code_cells
            .get(code_cell_id)
            .and_then(|cells| {
                cells.iter().find(|cell| {
                    cell.thread_id == pending.thread_id
                        && cell.codex_turn_id == pending.codex_turn_id
                        && cell.source_js == pending.source_js
                })
            })
        else {
            return;
        };
        let materialized = materialized.clone();
        self.pending_code_cells.remove(code_cell_id);
        self.code_cells
            .insert(code_cell_id.to_string(), materialized);
    }

    fn next_attempt(&self, stage_id: &str) -> Result<u32> {
        self.stages
            .values()
            .filter(|stage| stage.0 == stage_id)
            .map(|stage| stage.1)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("stage {stage_id} has no available attempt"))
    }
}
