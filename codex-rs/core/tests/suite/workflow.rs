use anyhow::Result;
use codex_features::Feature;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use core_test_support::responses;
use core_test_support::responses::ResponsesRequest;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_custom_tool_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::Value;
use std::time::Duration;

async fn build_workflow_test(
    server: &wiremock::MockServer,
    parent_tier: ServiceTier,
) -> Result<TestCodex> {
    let tier = parent_tier.request_value().to_string();
    let mut builder = test_codex()
        .with_model("gpt-5.6-terra")
        .with_config(move |config| {
            config.features.enable(Feature::CodeMode).unwrap();
            config.service_tier = Some(tier);
        });
    builder.build_with_auto_env(server).await
}

fn cell_response(response_id: &str, call_id: &str, code: &str) -> String {
    sse(vec![
        ev_response_created(response_id),
        ev_custom_tool_call(call_id, "exec", code),
        ev_completed(response_id),
    ])
}

fn worker_response(response_id: &str, message: &str, tokens: Option<i64>) -> String {
    let completed = tokens.map_or_else(
        || ev_completed(response_id),
        |tokens| ev_completed_with_tokens(response_id, tokens),
    );
    sse(vec![
        ev_response_created(response_id),
        ev_assistant_message(&format!("{response_id}-message"), message),
        completed,
    ])
}

fn request_contains(request: &ResponsesRequest, text: &str) -> bool {
    request
        .input()
        .iter()
        .any(|item| item.to_string().contains(text))
}

fn workflow_result(request: &ResponsesRequest, call_id: &str) -> Value {
    let output = request.custom_tool_call_output(call_id)["output"]
        .as_array()
        .expect("workflow output should be content items")
        .iter()
        .filter_map(|item| item["text"].as_str())
        .skip(1)
        .collect::<String>();
    serde_json::from_str(&output).expect("workflow result should be JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_fresh_returns_schema_constrained_result() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let code = r#"const r=await tools.workflow__run({prompt:"answer",context:{mode:"fresh"},output_schema:{type:"object",properties:{answer:{type:"integer"}},required:["answer"],additionalProperties:false}});text(JSON.stringify(r));"#;
    let mock = mount_sse_sequence(
        &server,
        vec![
            cell_response("fresh-root", "fresh-cell", code),
            worker_response("fresh-worker", r#"{"answer":42}"#, None),
            worker_response("fresh-follow-up", "done", None),
        ],
    )
    .await;
    let test = build_workflow_test(&server, ServiceTier::Fast).await?;
    test.submit_turn("run workflow").await?;
    let requests = mock.requests();
    assert!(
        requests[0].body_json()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "workflow")
    );
    assert_eq!(
        requests[1].body_json()["text"]["format"]["schema"]["required"],
        serde_json::json!(["answer"])
    );
    let result = workflow_result(&requests[2], "fresh-cell");
    assert_eq!(result["output_claim"], serde_json::json!({ "answer": 42 }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_all_rejects_routing_overrides_before_worker_creation() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let code = r#"const errors=[];for(const override of [{model:"gpt-5.6-sol"},{reasoning_effort:"high"}]){try{await tools.workflow__run({prompt:"worker prompt",context:{mode:"all"},...override});}catch(error){errors.push(String(error));}}text(JSON.stringify(errors));"#;
    let mock = mount_sse_sequence(
        &server,
        vec![
            cell_response("override-root", "override-cell", code),
            worker_response("override-follow-up", "done", None),
        ],
    )
    .await;
    let test = build_workflow_test(&server, ServiceTier::Fast).await?;
    let mut created = test.thread_manager.subscribe_thread_created();

    test.submit_turn("reject full-history overrides").await?;

    let requests = mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "override rejection must not call a worker"
    );
    let output = requests[1].custom_tool_call_output("override-cell")["output"]
        .as_array()
        .expect("code cell output should be content items")
        .iter()
        .filter_map(|item| item["text"].as_str())
        .skip(1)
        .collect::<String>();
    let errors: Vec<String> = serde_json::from_str(&output)?;
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|error| error.contains(
        "Full-history forked agents inherit the parent agent type, model, and reasoning effort"
    )));
    assert!(matches!(
        created.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_workflow_interrupts_and_awaits_worker_cleanup() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let mock = mount_sse_sequence(
        &server,
        vec![
            cell_response(
                "cancel-root",
                "cancel-cell",
                r#"await tools.workflow__run({prompt:"wait",context:{mode:"fresh"}});"#,
            ),
            sse(vec![
                ev_response_created("cancel-worker"),
                responses::ev_function_call(
                    "sleep",
                    "test_sync_tool",
                    r#"{"sleep_before_ms":60000}"#,
                ),
                ev_completed("cancel-worker"),
            ]),
        ],
    )
    .await;
    let test = build_workflow_test(&server, ServiceTier::Fast).await?;
    let mut created = test.thread_manager.subscribe_thread_created();
    let submit = test.submit_turn("run workflow");
    tokio::pin!(submit);
    let worker_id = tokio::select! {
        worker_id = created.recv() => worker_id?,
        result = &mut submit => panic!("workflow completed before cancellation: {result:?}"),
    };
    let worker = test.thread_manager.get_thread(worker_id).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while mock.requests().len() < 2 || worker.agent_status().await != AgentStatus::Running {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(_))
    })
    .await;
    assert_eq!(worker.agent_status().await, AgentStatus::Interrupted);
    Ok(())
}

async fn assert_continuing_history(last_n: bool) -> Result<()> {
    let server = responses::start_mock_server().await;
    let context = if last_n {
        r#"{mode:"last_n",turns:2}"#
    } else {
        r#"{mode:"all"}"#
    };
    let tier = if last_n {
        ""
    } else {
        r#",service_tier:"priority""#
    };
    let code = format!(
        r#"const r=await tools.workflow__run({{prompt:"worker prompt",context:{context}{tier}}});text(JSON.stringify(r));"#
    );
    let mut bodies = vec![worker_response("old", "old response", Some(101))];
    if last_n {
        bodies.push(worker_response("recent", "recent response", Some(103)));
    }
    bodies.extend([
        cell_response("root", "cell", &code),
        worker_response("worker", "worker done", Some(if last_n { 43 } else { 37 })),
        worker_response("follow-up", "done", None),
    ]);
    let mock = mount_sse_sequence(&server, bodies).await;
    let parent_tier = if last_n {
        ServiceTier::Fast
    } else {
        ServiceTier::Flex
    };
    let test = build_workflow_test(&server, parent_tier).await?;
    test.submit_turn("old prompt").await?;
    if last_n {
        test.submit_turn("recent prompt").await?;
    }
    test.submit_turn("current boundary").await?;
    let requests = mock.requests();
    let worker_request = &requests[if last_n { 3 } else { 2 }];
    assert_eq!(worker_request.body_json()["service_tier"], "priority");
    assert_eq!(request_contains(worker_request, "old prompt"), !last_n);
    assert_eq!(request_contains(worker_request, "old response"), !last_n);
    assert!(request_contains(worker_request, "current boundary"));
    assert!(request_contains(worker_request, "worker prompt"));
    if last_n {
        assert!(request_contains(worker_request, "recent prompt"));
    }
    let result = workflow_result(requests.last().unwrap(), "cell");
    assert_eq!(
        result["usage"]["total_tokens"],
        if last_n { 43 } else { 37 }
    );
    assert_eq!(result["effective_settings"]["service_tier"], "priority");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_all_includes_full_history_and_reports_child_usage() -> Result<()> {
    skip_if_no_network!(Ok(()));
    assert_continuing_history(/*last_n*/ false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_last_n_truncates_history_and_inherits_service_tier() -> Result<()> {
    skip_if_no_network!(Ok(()));
    assert_continuing_history(/*last_n*/ true).await
}
