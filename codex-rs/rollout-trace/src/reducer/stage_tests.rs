use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

use crate::model::StageResult;
use crate::model::StageStatus;
use crate::raw_event::RawTraceEventPayload;
use crate::reducer::test_support::create_started_writer;
use crate::reducer::test_support::start_turn;
use crate::reducer::test_support::trace_context;
use crate::replay_bundle;

fn stage_result(invocation_id: &str, status: StageStatus) -> StageResult {
    StageResult {
        run_id: "run-1".to_string(),
        stage_id: "implement".to_string(),
        invocation_id: invocation_id.to_string(),
        parent_invocation_id: None,
        attempt: 3,
        reserved_at_unix_ms: 100,
        started_at_unix_ms: None,
        finished_at_unix_ms: None,
        deadline_at_unix_ms: 9_999,
        status,
        output_claim: None,
        effective_settings: json!({"model": "gpt-test"}),
        context_manifest: json!({"mode": "fresh"}),
        usage: json!({}),
        tool_evidence: Vec::new(),
        policy_violations: Vec::new(),
        error: None,
    }
}

#[test]
fn replay_closes_abandoned_reservation_without_resetting_attempt_or_deadline() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let writer = create_started_writer(&temp)?;
    start_turn(&writer, "turn-1")?;
    writer.append_with_context(
        trace_context("turn-1"),
        RawTraceEventPayload::StageReserved {
            result: stage_result("invocation-1", StageStatus::Reserved),
            parent_runtime_cell_id: None,
        },
    )?;

    let replayed = replay_bundle(temp.path())?;
    let result = &replayed.stage_results["invocation-1"];
    assert_eq!(result.status, StageStatus::Interrupted);
    assert_eq!(result.attempt, 3);
    assert_eq!(result.deadline_at_unix_ms, 9_999);
    assert!(result.finished_at_unix_ms.is_some());
    Ok(())
}

#[test]
fn replay_keeps_one_terminal_result_and_parentage() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let writer = create_started_writer(&temp)?;
    start_turn(&writer, "turn-1")?;
    let mut child = stage_result("child", StageStatus::Reserved);
    child.parent_invocation_id = Some("parent".to_string());
    writer.append_with_context(
        trace_context("turn-1"),
        RawTraceEventPayload::StageReserved {
            result: child.clone(),
            parent_runtime_cell_id: None,
        },
    )?;
    child.status = StageStatus::Completed;
    child.started_at_unix_ms = Some(110);
    child.finished_at_unix_ms = Some(120);
    child.output_claim = Some(json!({"ok": true}));
    writer.append_with_context(
        trace_context("turn-1"),
        RawTraceEventPayload::StageCompleted {
            result: child.clone(),
        },
    )?;

    let replayed = replay_bundle(temp.path())?;
    assert_eq!(replayed.stage_results["child"], child);
    Ok(())
}
