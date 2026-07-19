use std::fs::OpenOptions;
use std::io::Write;

use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

use crate::model::StageCodeCellId;
use crate::model::StageEffectiveSettings;
use crate::model::StageError;
use crate::model::StageId;
use crate::model::StageInvocationId;
use crate::model::StageResult;
use crate::model::StageRunId;
use crate::model::StageStatus;
use crate::payload::RawPayloadKind;
use crate::raw_event::RAW_TRACE_EVENT_SCHEMA_VERSION;
use crate::raw_event::RawTraceEvent;
use crate::raw_event::RawTraceEventPayload;
use crate::reducer::test_support::append_inference_start;
use crate::reducer::test_support::create_started_writer;
use crate::reducer::test_support::message;
use crate::reducer::test_support::start_turn;
use crate::reducer::test_support::trace_context;
use crate::replay_bundle;

fn stage_result(invocation_id: &str, attempt: u32, status: StageStatus) -> StageResult {
    let terminal = status != StageStatus::Reserved;
    StageResult {
        run_id: StageRunId::new("rollout-1").unwrap(),
        stage_id: StageId::new("execute").unwrap(),
        invocation_id: StageInvocationId::new(invocation_id).unwrap(),
        parent_invocation_id: None,
        code_cell_id: StageCodeCellId::new("code_cell:call-code").unwrap(),
        attempt,
        reserved_at: 100,
        started_at: terminal.then_some(110),
        finished_at: terminal.then_some(120),
        deadline_at: 200,
        status,
        effective_settings: StageEffectiveSettings::new(json!({"timeoutMs": 100})).unwrap(),
        evidence_refs: Vec::new(),
        error: None,
    }
}

fn stage_bundle() -> anyhow::Result<(TempDir, u64)> {
    let temp = TempDir::new()?;
    let writer = create_started_writer(&temp)?;
    start_turn(&writer, "turn-1")?;
    let request = writer.write_json_payload(
        RawPayloadKind::InferenceRequest,
        &json!({"input": [message("user", "run code")]}),
    )?;
    append_inference_start(&writer, "inference-1", "turn-1", request)?;
    writer.append_with_context(
        trace_context("turn-1"),
        RawTraceEventPayload::CodeCellStarted {
            runtime_cell_id: "cell-1".to_string(),
            model_visible_call_id: "call-code".to_string(),
            source_js: "text('ok')".to_string(),
        },
    )?;
    let response = writer.write_json_payload(
        RawPayloadKind::InferenceResponse,
        &json!({
            "response_id": "response-1",
            "output_items": [{
                "type": "custom_tool_call",
                "name": "exec",
                "call_id": "call-code",
                "input": "text('ok')"
            }]
        }),
    )?;
    let last = writer.append(RawTraceEventPayload::InferenceCompleted {
        inference_call_id: "inference-1".to_string(),
        response_id: Some("response-1".to_string()),
        upstream_request_id: None,
        response_payload: response,
    })?;
    drop(writer);
    Ok((temp, last.seq))
}

fn append_stage_event(
    temp: &TempDir,
    seq: u64,
    payload: RawTraceEventPayload,
) -> anyhow::Result<()> {
    let event = RawTraceEvent {
        schema_version: RAW_TRACE_EVENT_SCHEMA_VERSION,
        seq,
        wall_time_unix_ms: i64::try_from(seq)?,
        rollout_id: "rollout-1".to_string(),
        thread_id: Some("thread-root".to_string()),
        codex_turn_id: Some("turn-1".to_string()),
        payload,
    };
    let path = temp.path().join(crate::bundle::RAW_EVENT_LOG_FILE_NAME);
    let mut log = OpenOptions::new().append(true).open(path)?;
    serde_json::to_writer(&mut log, &event)?;
    log.write_all(b"\n")?;
    Ok(())
}

#[test]
fn replays_complete_stage_reservation_and_terminal_result() -> anyhow::Result<()> {
    let (temp, seq) = stage_bundle()?;
    let reservation = stage_result("invocation-1", 1, StageStatus::Reserved);
    let terminal = stage_result("invocation-1", 1, StageStatus::Completed);
    append_stage_event(
        &temp,
        seq + 1,
        RawTraceEventPayload::StageReserved { stage: reservation },
    )?;
    append_stage_event(
        &temp,
        seq + 2,
        RawTraceEventPayload::StageFinished {
            stage: terminal.clone(),
        },
    )?;

    let rollout = replay_bundle(temp.path())?;

    assert_eq!(
        rollout.stages,
        [(terminal.invocation_id.clone(), terminal)].into()
    );
    assert_eq!(
        rollout.code_cells["code_cell:call-code"].stage_invocation_ids,
        vec![StageInvocationId::new("invocation-1")?]
    );
    Ok(())
}

#[test]
fn rejects_duplicate_reservation_and_second_terminal_result() -> anyhow::Result<()> {
    let (temp, seq) = stage_bundle()?;
    let reservation = stage_result("invocation-1", 1, StageStatus::Reserved);
    append_stage_event(
        &temp,
        seq + 1,
        RawTraceEventPayload::StageReserved {
            stage: reservation.clone(),
        },
    )?;
    append_stage_event(
        &temp,
        seq + 2,
        RawTraceEventPayload::StageReserved { stage: reservation },
    )?;
    let error = replay_bundle(temp.path()).unwrap_err().to_string();
    assert!(error.contains("duplicate stage invocation"), "{error}");

    let (temp, seq) = stage_bundle()?;
    append_stage_event(
        &temp,
        seq + 1,
        RawTraceEventPayload::StageReserved {
            stage: stage_result("invocation-1", 1, StageStatus::Reserved),
        },
    )?;
    let terminal = stage_result("invocation-1", 1, StageStatus::Completed);
    append_stage_event(
        &temp,
        seq + 2,
        RawTraceEventPayload::StageFinished {
            stage: terminal.clone(),
        },
    )?;
    append_stage_event(
        &temp,
        seq + 3,
        RawTraceEventPayload::StageFinished { stage: terminal },
    )?;
    let error = replay_bundle(temp.path()).unwrap_err().to_string();
    assert!(error.contains("already has a terminal result"), "{error}");
    Ok(())
}

#[test]
fn rejects_missing_prerequisites_and_non_monotonic_attempts() -> anyhow::Result<()> {
    let (temp, seq) = stage_bundle()?;
    let mut missing_parent = stage_result("invocation-2", 2, StageStatus::Reserved);
    missing_parent.parent_invocation_id = Some(StageInvocationId::new("missing")?);
    append_stage_event(
        &temp,
        seq + 1,
        RawTraceEventPayload::StageReserved {
            stage: missing_parent,
        },
    )?;
    let error = replay_bundle(temp.path()).unwrap_err().to_string();
    assert!(error.contains("unknown parent"), "{error}");

    let (temp, seq) = stage_bundle()?;
    append_stage_event(
        &temp,
        seq + 1,
        RawTraceEventPayload::StageReserved {
            stage: stage_result("invocation-1", 2, StageStatus::Reserved),
        },
    )?;
    append_stage_event(
        &temp,
        seq + 2,
        RawTraceEventPayload::StageReserved {
            stage: stage_result("invocation-2", 1, StageStatus::Reserved),
        },
    )?;
    let error = replay_bundle(temp.path()).unwrap_err().to_string();
    assert!(error.contains("non-monotonic attempt"), "{error}");
    Ok(())
}

#[test]
fn rejects_terminal_changes_to_immutable_reservation_fields() -> anyhow::Result<()> {
    for mutate in ["deadline", "parent", "settings", "evidence"] {
        let (temp, seq) = stage_bundle()?;
        append_stage_event(
            &temp,
            seq + 1,
            RawTraceEventPayload::StageReserved {
                stage: stage_result("invocation-1", 1, StageStatus::Reserved),
            },
        )?;
        let mut terminal = stage_result("invocation-1", 1, StageStatus::Completed);
        match mutate {
            "deadline" => terminal.deadline_at += 1,
            "parent" => terminal.parent_invocation_id = Some(StageInvocationId::new("changed")?),
            "settings" => {
                terminal.effective_settings = StageEffectiveSettings::new(json!({"other": true}))?
            }
            "evidence" => terminal
                .evidence_refs
                .push(crate::model::StageEvidenceRef::new("raw_payload:1")?),
            _ => unreachable!(),
        }
        append_stage_event(
            &temp,
            seq + 2,
            RawTraceEventPayload::StageFinished { stage: terminal },
        )?;
        let error = replay_bundle(temp.path()).unwrap_err().to_string();
        assert!(
            error.contains("changed reservation fields"),
            "{mutate}: {error}"
        );
    }
    Ok(())
}

#[test]
fn bounded_fields_reject_identifiers_and_truncate_errors() -> anyhow::Result<()> {
    assert!(StageInvocationId::new("x".repeat(257)).is_err());
    assert!(StageEffectiveSettings::new(json!({"x": "x".repeat(17 * 1024)})).is_err());

    let error = StageError::new(format!("{}é", "x".repeat(4095)));
    assert!(error.as_str().len() <= 4096);
    let decoded: StageError = serde_json::from_value(json!("x".repeat(5000)))?;
    assert_eq!(decoded.as_str().len(), 4096);
    Ok(())
}

#[test]
fn old_bundle_replays_with_empty_stage_state() -> anyhow::Result<()> {
    let (temp, _) = stage_bundle()?;
    assert_eq!(replay_bundle(temp.path())?.stages, Default::default());
    Ok(())
}
