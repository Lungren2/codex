use anyhow::Result;
use codex_core::StartThreadOptions;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::ToolMode;
use codex_protocol::protocol::SessionSource;
use core_test_support::TestTargetOs;
use core_test_support::responses;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::sse;
use core_test_support::test_codex::test_codex;
use core_test_support::test_target_os;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;

#[ctor::ctor]
static TEST_BINARY_DISPATCH: Option<codex_test_binary_support::TestBinaryDispatchGuard> = {
    codex_test_binary_support::configure_test_binary_dispatch(
        "codex-background-retro",
        |exe, arg| {
            use codex_test_binary_support::TestBinaryDispatchMode;
            if arg == Some(codex_exec_server::CODEX_FS_HELPER_ARG1)
                || arg == Some(codex_apply_patch::CODEX_CORE_APPLY_PATCH_ARG1)
                || exe == codex_sandboxing::linux::CODEX_LINUX_SANDBOX_ARG0
            {
                return TestBinaryDispatchMode::DispatchArg0Only;
            }
            #[cfg(unix)]
            if arg == Some(codex_exec_server::CODEX_ARG0_EXEC_HELPER_ARG1) {
                return TestBinaryDispatchMode::DispatchArg0Only;
            }
            TestBinaryDispatchMode::InstallAliases
        },
    )
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_answer_survives_a_private_repair_and_verification() -> Result<()> {
    let server = responses::start_mock_server().await;
    let mut builder = test_codex()
        .with_model_info_override("gpt-5.5", |model| model.tool_mode = Some(ToolMode::Direct))
        .with_config(|config| {
            config.model = Some("gpt-5.5".into());
            config.background_retro_min_active_seconds = Some(1);
        });
    let mut test = builder.build_with_auto_env(&server).await?;
    let thread = test
        .thread_manager
        .start_thread(StartThreadOptions {
            session_source: Some(SessionSource::Cli),
            ..test.start_thread_options().await
        })
        .await?;
    test.codex = thread.thread;
    test.session_configured = thread.session_configured;

    let (probe, edit, verify) = if test_target_os() == TestTargetOs::Windows {
        (
            "Start-Sleep -Milliseconds 1300; Write-Output ready",
            "Set-Content -LiteralPath retro-fixture -Value fast",
            "if ((Get-Content -Raw retro-fixture).Trim() -ne 'fast') {exit 3}; Write-Output CHECK_PASSED",
        )
    } else {
        (
            "sleep 1.3; echo ready",
            "echo fast > retro-fixture",
            "test \"$(cat retro-fixture)\" = fast && echo CHECK_PASSED",
        )
    };
    let command = |id: &str, cmd: &str| {
        sse(vec![
            ev_function_call(
                id,
                "exec_command",
                &json!({"cmd": cmd, "login": false, "yield_time_ms": 10000}).to_string(),
            ),
            ev_completed(id),
        ])
    };
    let answer = |id: &str, text: &str| sse(vec![ev_assistant_message(id, text), ev_completed(id)]);
    let mock = responses::mount_sse_sequence(
        &server,
        vec![
            command("foreground-probe", probe),
            answer(
                "original",
                "The original answer with its link and limitation.",
            ),
            command("private-edit", edit),
            command("private-verify", verify),
            answer("private-report", "Verified the fixture change."),
            answer("follow-up", "Next answer."),
        ],
    )
    .await;
    test.submit_turn_with_permission_profile("Run the fixture.", PermissionProfile::Disabled)
        .await?;
    let directory = test
        .codex_home_path()
        .join("slow-turn-retros")
        .join(thread.thread_id.to_string());
    let report = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            if let Ok(entries) = std::fs::read_dir(&directory) {
                for entry in entries.flatten() {
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".result.json")
                    {
                        return std::fs::read(entry.path());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    let report: Value = serde_json::from_slice(&report)?;
    assert_eq!(report["status"], "completed", "{report}");
    assert_eq!(report["report"], "Verified the fixture change.");
    test.submit_text_turn("Continue the original chat.").await?;
    let requests = mock.requests();
    assert_eq!(requests.len(), 6);
    assert!(
        requests[4]
            .function_call_output("private-verify")
            .to_string()
            .contains("CHECK_PASSED")
    );
    let continuation = requests[5].body_json().to_string();
    assert!(continuation.contains("The original answer with its link and limitation."));
    assert!(!continuation.contains("private-verify"));
    assert!(!continuation.contains("Verified the fixture change."));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
