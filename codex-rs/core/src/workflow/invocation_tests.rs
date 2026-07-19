use super::*;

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
    for status in [
        AgentStatus::Completed(Some(output.clone())),
        AgentStatus::Errored(output),
    ] {
        assert!(matches!(
            terminal_output(status, /*schema_constrained*/ false),
            Ok((WorkflowRunStatus::OutputTooLarge, Value::Null))
        ));
    }
}
