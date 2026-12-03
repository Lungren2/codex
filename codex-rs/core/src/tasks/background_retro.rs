//! Post-completion maintenance. The delegate has its own history and event receiver.
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use anyhow::Result;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_user_input::ResolvedUserInput;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::codex_delegate::run_codex_thread_one_shot;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;

static REPAIR_SLOT: Semaphore = Semaphore::const_new(1);
const CLASSIFIER: &[u8] = include_bytes!("../../assets/slow_turn_timing.py");

pub(super) fn schedule(session: &Arc<Session>, turn: &Arc<TurnContext>, seconds: u64) {
    if turn.config.ephemeral
        || !matches!(
            turn.session_source,
            SessionSource::Cli | SessionSource::VSCode
        )
    {
        return;
    }
    let session = Arc::clone(session);
    let turn = Arc::clone(turn);
    // Erase the future type here: spawning a delegate eventually enters this same
    // completion path, even though its SessionSource rules out another retro.
    let work: futures::future::BoxFuture<'static, ()> = Box::pin(async move {
        if let Err(err) = analyze_and_repair(session, Arc::clone(&turn), seconds).await {
            tracing::warn!(turn_id = %turn.sub_id, error = %err, "background retro failed");
        }
    });
    tokio::spawn(work);
}

async fn timing_evidence(rollout: &Path, turn_id: &str, seconds: u64) -> Result<Option<String>> {
    // Use the system interpreter, never an executable supplied by the checkout.
    #[cfg(windows)]
    let mut command = {
        let windows = std::env::var_os("SystemRoot").context("missing Windows system root")?;
        let mut command =
            codex_utils_process::background_command(Path::new(&windows).join("py.exe"));
        command.arg("-3");
        Command::from(command)
    };
    #[cfg(not(windows))]
    let mut command = Command::new("/usr/bin/python3");
    let mut child = command
        .args(["-I", "-S", "-"])
        .arg(rollout)
        .arg(turn_id)
        .arg(seconds.to_string())
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing classifier stdin")?
        .write_all(CLASSIFIER)
        .await?;
    let output = child.wait_with_output().await?;
    anyhow::ensure!(
        output.status.success(),
        "timing classifier exited with {}",
        output.status
    );
    let evidence = String::from_utf8(output.stdout)?;
    anyhow::ensure!(evidence.len() <= 2048, "oversized timing evidence");
    Ok((!evidence.is_empty()).then_some(evidence))
}

async fn analyze_and_repair(
    session: Arc<Session>,
    turn: Arc<TurnContext>,
    seconds: u64,
) -> Result<()> {
    let Some(rollout) = session.current_rollout_path().await? else {
        return Ok(());
    };
    let Some(evidence) = timeout(
        Duration::from_secs(30),
        timing_evidence(&rollout, &turn.sub_id, seconds),
    )
    .await??
    else {
        return Ok(());
    };
    let _permit = REPAIR_SLOT.acquire().await?;
    let directory = turn
        .config
        .codex_home
        .join("slow-turn-retros")
        .join(session.thread_id.to_string());
    tokio::fs::create_dir_all(&directory).await?;
    // Turn IDs sometimes come from clients. Map arbitrary IDs to a single safe path component.
    let key = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, turn.sub_id.as_bytes());
    let claim = directory.join(format!("{key}.started.json"));
    let mut file = match tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(claim)
        .await
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let started = json!({"turn_id": turn.sub_id, "timing": serde_json::from_str::<serde_json::Value>(&evidence)?});
    file.write_all(&serde_json::to_vec_pretty(&started)?)
        .await?;
    file.flush().await?;
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let result = timeout(Duration::from_secs(300), async {
        let mut config = turn.config.as_ref().clone();
        config.permissions.approval_policy.set(AskForApproval::Never)?;
        config.model = Some(turn.model_info().slug.clone());
        let instruction = format!(
            "{}\nSource turn ID: {}\nLocal rollout: {}\nMeasured timing: {evidence}",
            include_str!("../../assets/background_retro.md"),
            turn.sub_id,
            rollout.display(),
        );
        let (worker, io) = run_codex_thread_one_shot(
            config,
            Arc::clone(&session.services.auth_manager),
            Arc::clone(&session.services.models_manager),
            vec![ResolvedUserInput::text(instruction)],
            session,
            turn,
            cancel,
            SubAgentSource::Other("slow_turn_retro".to_owned()),
            /*final_output_json_schema*/ None,
            /*initial_history*/ None,
        ).await?;
        let mut last_command = None;
        loop {
            match io.rx_event.recv().await?.msg {
                EventMsg::ExecCommandEnd(command) => {
                    last_command = Some(json!({"call_id": command.call_id, "exit_code": command.exit_code}));
                }
                EventMsg::TurnComplete(done) => {
                    anyhow::ensure!(done.error.is_none(), "worker turn failed");
                    let answer = done.last_agent_message.context("missing worker report")?;
                    return Ok::<_, anyhow::Error>(json!({
                        "status": "completed", "worker_thread_id": worker.thread_id.to_string(),
                        "last_command": last_command, "report": answer.chars().take(8192).collect::<String>()
                    }));
                }
                EventMsg::TurnAborted(_) => anyhow::bail!("worker turn aborted"),
                _ => {}
            }
        }
    }).await;
    let report = match result {
        Ok(Ok(report)) => report,
        Ok(Err(error)) => json!({"status": "failed", "error": error.to_string()}),
        Err(_) => json!({"status": "timed_out"}),
    };
    let temp = directory.join(format!("{key}.tmp"));
    tokio::fs::write(&temp, serde_json::to_vec_pretty(&report)?).await?;
    tokio::fs::rename(temp, directory.join(format!("{key}.result.json"))).await?;
    Ok(())
}
