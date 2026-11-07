//! Keep elapsed code-cell yields inside the harness instead of sampling a poll.

use codex_code_mode::RuntimeResponse;
use codex_code_mode::WaitRequest;
use codex_protocol::models::FunctionCallOutputContentItem;

use super::ExecContext;
use super::into_function_call_output_content_items;
use super::truncate_code_mode_result;

pub(super) async fn wait_for_completion(
    exec: &ExecContext,
    mut response: RuntimeResponse,
    max_output_tokens: Option<usize>,
) -> Result<(RuntimeResponse, Vec<FunctionCallOutputContentItem>), String> {
    let mut collected = Vec::new();
    while let RuntimeResponse::Yielded {
        cell_id,
        content_items,
    } = response
    {
        collected.extend(into_function_call_output_content_items(content_items));
        // Apply the existing output policy at every boundary, so waiting for a
        // noisy long-running cell cannot create unbounded model context.
        collected = truncate_code_mode_result(collected, max_output_tokens);
        response = exec
            .session
            .services
            .code_mode_service
            .wait(WaitRequest {
                cell_id,
                yield_time_ms: 60_000,
            })
            .await?
            .into();
    }
    Ok((response, collected))
}
