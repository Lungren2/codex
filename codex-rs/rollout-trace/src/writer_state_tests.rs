use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;

use crate::model::StageCodeCellId;
use crate::model::StageEvidenceRef;
use crate::model::StageId;
use crate::model::StageInvocationId;
use crate::model::StageResult;
use crate::model::StageRunId;
use crate::model::StageStatus;
use crate::payload::RawPayloadKind;
use crate::payload::RawPayloadRef;
use crate::raw_event::RAW_TRACE_EVENT_SCHEMA_VERSION;
use crate::raw_event::RawTraceEvent;
use crate::raw_event::RawTraceEventPayload;
use crate::stage::StageReservationRequest;
use crate::writer::state::SyncedTraceState;

fn event(
    seq: u64,
    thread_id: Option<&str>,
    codex_turn_id: Option<&str>,
    payload: RawTraceEventPayload,
) -> RawTraceEvent {
    RawTraceEvent {
        schema_version: RAW_TRACE_EVENT_SCHEMA_VERSION,
        seq,
        wall_time_unix_ms: i64::try_from(seq).unwrap(),
        rollout_id: "rollout-1".to_string(),
        thread_id: thread_id.map(str::to_string),
        codex_turn_id: codex_turn_id.map(str::to_string),
        payload,
    }
}
fn payload(raw_payload_id: &str, kind: RawPayloadKind) -> RawPayloadRef {
    RawPayloadRef {
        raw_payload_id: raw_payload_id.to_string(),
        kind,
        path: format!("payloads/{raw_payload_id}.json"),
    }
}
pub(super) fn request() -> StageReservationRequest {
    StageReservationRequest {
        thread_id: "thread-1".to_string(),
        codex_turn_id: "turn-1".to_string(),
        inference_call_id: "inference-1".to_string(),
        code_cell_id: StageCodeCellId::new("code_cell:call-1").unwrap(),
        source_js: "text('ok')".to_string(),
        stage_id: StageId::new("execute").unwrap(),
        invocation_id: StageInvocationId::new("invocation-1").unwrap(),
        parent_invocation_id: None,
        evidence_refs: vec![StageEvidenceRef::new("raw_payload:response-1").unwrap()],
    }
}
fn observe(
    state: &mut SyncedTraceState,
    seq: u64,
    thread_id: Option<&str>,
    turn_id: Option<&str>,
    payload: RawTraceEventPayload,
) {
    let event = event(seq, thread_id, turn_id, payload);
    let evidence = event
        .payload
        .raw_payload_refs()
        .into_iter()
        .map(|payload| payload.raw_payload_id.clone())
        .collect::<Vec<_>>();
    state.observe_synced(&event, &evidence, None);
}
fn observe_code_cell(
    state: &mut SyncedTraceState,
    seq: u64,
    thread_id: Option<&str>,
    turn_id: &str,
    call_id: &str,
    source_js: &str,
) {
    observe(
        state,
        seq,
        thread_id,
        Some(turn_id),
        RawTraceEventPayload::CodeCellStarted {
            runtime_cell_id: format!("runtime:{call_id}"),
            model_visible_call_id: call_id.to_string(),
            source_js: source_js.to_string(),
        },
    );
}

fn inference_started(inference_id: &str, thread_id: &str, turn_id: &str) -> RawTraceEventPayload {
    RawTraceEventPayload::InferenceStarted {
        inference_call_id: inference_id.to_string(),
        thread_id: thread_id.to_string(),
        codex_turn_id: turn_id.to_string(),
        model: "gpt-test".to_string(),
        provider_name: "test".to_string(),
        prompt_assembly_payload: None,
        wire_request_payload: None,
        request_payload: payload(
            &format!("raw_payload:request-{inference_id}"),
            RawPayloadKind::InferenceRequest,
        ),
    }
}

fn materialize(state: &mut SyncedTraceState, seq: u64, inference_id: &str, calls: &[(&str, &str)]) {
    let output_items = calls
        .iter()
        .map(|(call_id, source_js)| {
            json!({"type": "custom_tool_call", "name": "exec", "call_id": call_id, "input": source_js})
        })
        .collect::<Vec<_>>();
    let response = json!({"output_items": output_items});
    materialize_response(state, seq, inference_id, &response);
}

fn materialize_response(
    state: &mut SyncedTraceState,
    seq: u64,
    inference_id: &str,
    response: &Value,
) {
    let event = event(
        seq,
        None,
        None,
        RawTraceEventPayload::InferenceCompleted {
            inference_call_id: inference_id.to_string(),
            response_id: None,
            upstream_request_id: None,
            response_payload: payload("raw_payload:response-1", RawPayloadKind::InferenceResponse),
        },
    );
    let evidence = vec!["raw_payload:response-1".to_string()];
    state.observe_synced(&event, &evidence, Some(response));
}

fn observe_scaffolding(
    state: &mut SyncedTraceState,
    thread_id: &str,
    turn_id: &str,
    inference_id: &str,
) {
    observe(
        state,
        1,
        None,
        None,
        RawTraceEventPayload::ThreadStarted {
            thread_id: thread_id.to_string(),
            agent_path: "/root".to_string(),
            metadata_payload: None,
        },
    );
    observe(
        state,
        2,
        None,
        None,
        RawTraceEventPayload::CodexTurnStarted {
            codex_turn_id: turn_id.to_string(),
            thread_id: thread_id.to_string(),
        },
    );
    observe(
        state,
        3,
        None,
        None,
        inference_started(inference_id, thread_id, turn_id),
    );
}

fn observed_state() -> SyncedTraceState {
    let mut state = SyncedTraceState::new("rollout-1".to_string());
    observe_scaffolding(&mut state, "thread-1", "turn-1", "inference-1");
    observe_code_cell(&mut state, 4, None, "turn-1", "call-1", "text('ok')");
    materialize(&mut state, 5, "inference-1", &[("call-1", "text('ok')")]);
    state
}

#[test]
fn pending_source_does_not_consume_attempt_before_materialization() {
    let mut state = SyncedTraceState::new("rollout-1".to_string());
    observe_scaffolding(&mut state, "thread-1", "turn-1", "inference-1");
    observe_code_cell(&mut state, 4, None, "turn-1", "call-1", "text('ok')");
    observe_code_cell(
        &mut state,
        5,
        Some("foreign-thread"),
        "turn-1",
        "call-foreign",
        "text('foreign')",
    );
    assert!(state.preflight(&request()).is_err());
    materialize(
        &mut state,
        6,
        "inference-1",
        &[
            ("call-1", "text('ok')"),
            ("call-foreign", "text('foreign')"),
        ],
    );
    assert_eq!(state.preflight(&request()).unwrap().attempt, 1);
    let mut foreign = request();
    foreign.code_cell_id = StageCodeCellId::new("code_cell:call-foreign").unwrap();
    foreign.source_js = "text('foreign')".to_string();
    assert!(
        state
            .preflight(&foreign)
            .unwrap_err()
            .to_string()
            .contains("unknown code cell")
    );
}
#[test]
fn terminal_inference_before_code_cell_materializes_on_start() {
    let mut state = SyncedTraceState::new("rollout-1".to_string());
    observe_scaffolding(&mut state, "thread-1", "turn-1", "inference-1");
    materialize(&mut state, 4, "inference-1", &[("call-1", "text('ok')")]);
    assert!(state.preflight(&request()).is_err());
    observe_code_cell(&mut state, 5, None, "turn-1", "call-1", "text('ok')");
    assert_eq!(state.preflight(&request()).unwrap().attempt, 1);
}
#[test]
fn invalid_terminal_sibling_rejects_all_code_cell_facts() {
    let mut state = SyncedTraceState::new("rollout-1".to_string());
    observe_scaffolding(&mut state, "thread-1", "turn-1", "inference-1");
    observe_code_cell(&mut state, 4, None, "turn-1", "call-1", "text('ok')");
    for invalid_item in [
        json!({"type": "unsupported_item"}),
        json!({"type": "message", "content": []}),
    ] {
        let response = json!({"output_items": [
            {"type": "custom_tool_call", "name": "exec", "call_id": "call-1", "input": "text('ok')"},
            invalid_item
        ]});
        materialize_response(&mut state, 5, "inference-1", &response);
        assert!(state.preflight(&request()).is_err());
    }
}
fn assert_rejected(
    state: &SyncedTraceState,
    expected: &str,
    mutate: impl FnOnce(&mut StageReservationRequest),
) {
    let mut proposed = request();
    mutate(&mut proposed);
    let error = state.preflight(&proposed).unwrap_err().to_string();
    assert!(error.contains(expected), "unexpected error: {error}");
    assert_eq!(state.preflight(&request()).unwrap().attempt, 1);
}

#[test]
fn preflight_rejects_unknown_and_foreign_prerequisites_without_mutation() {
    let mut state = observed_state();
    observe_scaffolding(&mut state, "thread-2", "turn-2", "inference-2");
    assert_rejected(&state, "thread", |request| {
        request.thread_id = "missing".to_string()
    });
    assert_rejected(&state, "turn", |request| {
        request.codex_turn_id = "missing".to_string()
    });
    assert_rejected(&state, "turn", |request| {
        request.codex_turn_id = "turn-2".to_string()
    });
    assert_rejected(&state, "inference", |request| {
        request.inference_call_id = "missing".to_string();
    });
    assert_rejected(&state, "inference", |request| {
        request.inference_call_id = "inference-2".to_string();
    });
    assert_rejected(&state, "code cell", |request| {
        request.code_cell_id = StageCodeCellId::new("code_cell:missing").unwrap();
    });
    assert_rejected(&state, "source", |request| {
        request.source_js = "different".to_string()
    });
    assert_rejected(&state, "parent", |request| {
        request.parent_invocation_id = Some(StageInvocationId::new("missing-parent").unwrap());
    });
    assert_rejected(&state, "evidence", |request| {
        request.evidence_refs = vec![StageEvidenceRef::new("raw_payload:missing").unwrap()];
    });
}

#[test]
fn malformed_inference_ownership_never_unlocks_source() {
    let mut state = SyncedTraceState::new("rollout-1".to_string());
    observe_scaffolding(&mut state, "thread-1", "turn-1", "inference-good");
    observe(
        &mut state,
        4,
        None,
        None,
        inference_started("inference-1", "foreign-thread", "turn-1"),
    );
    observe_code_cell(
        &mut state,
        5,
        Some("thread-1"),
        "turn-1",
        "call-1",
        "text('ok')",
    );
    materialize(&mut state, 6, "inference-1", &[("call-1", "text('ok')")]);
    assert!(state.preflight(&request()).is_err());
}

#[test]
fn observed_reservation_advances_attempt_and_enables_parent() {
    let mut state = observed_state();
    let stage = StageResult {
        run_id: StageRunId::new("rollout-1").unwrap(),
        stage_id: StageId::new("execute").unwrap(),
        invocation_id: StageInvocationId::new("parent").unwrap(),
        parent_invocation_id: None,
        code_cell_id: StageCodeCellId::new("code_cell:call-1").unwrap(),
        attempt: 1,
        reserved_at: 10,
        started_at: None,
        finished_at: None,
        deadline_at: 20,
        status: StageStatus::Reserved,
        effective_settings: crate::model::StageEffectiveSettings::new(Value::Null).unwrap(),
        evidence_refs: vec![StageEvidenceRef::new("raw_payload:response-1").unwrap()],
        error: None,
    };
    observe(
        &mut state,
        6,
        Some("thread-1"),
        Some("turn-1"),
        RawTraceEventPayload::StageReserved { stage },
    );
    let mut child = request();
    child.parent_invocation_id = Some(StageInvocationId::new("parent").unwrap());
    assert_eq!(state.preflight(&child).unwrap().attempt, 2);
}
