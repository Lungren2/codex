use super::*;

fn reserved_stage() -> StageResult {
    StageResult {
        run_id: "run".to_string(),
        stage_id: "stage".to_string(),
        invocation_id: "invocation".to_string(),
        parent_invocation_id: None,
        attempt: 1,
        reserved_at_unix_ms: 100,
        started_at_unix_ms: Some(101),
        finished_at_unix_ms: None,
        deadline_at_unix_ms: 200,
        status: StageStatus::Reserved,
        output_claim: None,
        effective_settings: json!({}),
        context_manifest: json!({}),
        usage: json!({}),
        tool_evidence: Vec::new(),
        policy_violations: Vec::new(),
        error: None,
    }
}

#[test]
fn prompt_size_boundary_is_enforced() {
    assert!(validate_prompt(&"a".repeat(WORKFLOW_VALUE_MAX_TOKENS * 4)).is_ok());
    assert!(matches!(
        validate_prompt(&"a".repeat(WORKFLOW_VALUE_MAX_TOKENS * 4 + 1)),
        Err(FunctionCallError::RespondToModel(_))
    ));
}

#[test]
fn oversized_completed_and_errored_output_return_typed_overflow() {
    let output = "a".repeat(WORKFLOW_VALUE_MAX_TOKENS * 4 + 1);
    assert!(matches!(
        bounded_terminal_value(output, /*parse_json*/ false),
        TerminalValue::TooLarge
    ));
}

#[test]
fn invalid_schema_constrained_output_is_terminal_data() {
    assert!(matches!(
        bounded_terminal_value("not json".to_string(), /*parse_json*/ true),
        TerminalValue::Invalid(error) if error.contains("invalid schema-constrained JSON")
    ));
}

#[test]
fn every_worker_terminal_state_maps_to_stage_data() {
    let cases = [
        (
            AgentStatus::Completed(Some("done".to_string())),
            StageStatus::Completed,
        ),
        (AgentStatus::Interrupted, StageStatus::WorkerFailed),
        (
            AgentStatus::Errored("failed".to_string()),
            StageStatus::WorkerFailed,
        ),
        (AgentStatus::Shutdown, StageStatus::WorkerFailed),
        (AgentStatus::NotFound, StageStatus::Crashed),
        (AgentStatus::PendingInit, StageStatus::Crashed),
        (AgentStatus::Running, StageStatus::Crashed),
    ];

    for (worker_status, expected_status) in cases {
        let mut result = reserved_stage();
        apply_worker_terminal_status(
            &mut result,
            worker_status,
            /*schema_constrained*/ false,
        );
        assert_eq!(result.status, expected_status);
    }

    let mut invalid = reserved_stage();
    apply_worker_terminal_status(
        &mut invalid,
        AgentStatus::Completed(Some("not json".to_string())),
        /*schema_constrained*/ true,
    );
    assert_eq!(invalid.status, StageStatus::InvalidOutput);
}

#[test]
fn cancellation_and_timeout_map_to_terminal_stage_data() {
    for (completion, expected_status) in [
        (StageCompletion::Cancelled, StageStatus::Cancelled),
        (StageCompletion::TimedOut, StageStatus::TimedOut),
    ] {
        let mut result = WorkflowRunResult {
            stage: reserved_stage(),
        };
        apply_terminal_completion(&mut result, completion, /*schema_constrained*/ false);
        assert_eq!(result.stage.status, expected_status);
        assert!(result.stage.error.is_some());
    }
}
