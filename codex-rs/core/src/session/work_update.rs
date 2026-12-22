use super::session::Session;
use super::turn_context::TurnContext;
use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

const QUIET: Duration = Duration::from_secs(90);
const REMINDER: &str = "Work has continued without a direct update. Is there a decision the user can still influence, a result they can inspect, or a delay that changes expectations? If you own a DM request, use send_to_user for that change, not a progress log. For group or delegated work stick to the original audience. Respect requests for silence. If nothing useful changed, keep working. This is not authorization to message anyone.";

#[derive(Default)]
struct Activity {
    since: Option<Instant>,
    count: usize,
    due: bool,
    reminded: bool,
}

impl Activity {
    fn record(&mut self, name: &str, success: bool, elapsed: Duration, now: Instant) {
        if self.reminded {
            return;
        }
        match name {
            "send_to_user"
            | "send_message_to_user_async"
            | "request_user_input"
            | "request_user_input_async"
                if success =>
            {
                self.since = Some(now);
                self.count = 0;
                self.due = false;
            }
            // Count the actual operations, never the enclosing Code Mode script or polling.
            "exec_command" | "shell_command" | "apply_patch" | "view_image" | "web_search" => {
                let start = *self
                    .since
                    .get_or_insert_with(|| now.checked_sub(elapsed).unwrap_or(now));
                self.count += 1;
                self.due |= now.saturating_duration_since(start) >= QUIET
                    && (self.count >= 3 || elapsed >= QUIET);
            }
            _ => {}
        }
    }

    fn take(&mut self) -> bool {
        if !std::mem::take(&mut self.due) {
            return false;
        }
        self.reminded = true;
        true
    }
}

struct WorkUpdate(Mutex<Activity>);

pub(crate) fn completed(
    turn: &TurnContext,
    name: &str,
    success: bool,
    elapsed: Duration,
    has_dm_tool: impl FnOnce() -> bool,
) {
    let update = match turn.extension_data.get::<WorkUpdate>() {
        Some(state) => state,
        None if has_dm_tool() => turn
            .extension_data
            .get_or_init(|| WorkUpdate(Mutex::default())),
        None => return,
    };
    update
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record(name, success, elapsed, Instant::now());
}

pub(super) async fn before_sampling(sess: &Session, turn: &TurnContext) {
    let Some(update) = turn.extension_data.get::<WorkUpdate>() else {
        return;
    };
    if codex_models_manager::model_info::minimal_astra(turn.model_info())
        && update
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    {
        let item = ContextualUserFragment::into(DeveloperInstructions::new(REMINDER));
        sess.record_conversation_items(turn, turn.model_info(), &[item])
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_dm_in_same_batch_cancels_pending_reminder() {
        let mut state = Activity::default();
        let now = Instant::now();
        state.record("exec_command", true, Duration::ZERO, now);
        state.record("apply_patch", true, Duration::ZERO, now);
        state.record("write_stdin", true, Duration::ZERO, now + QUIET);
        assert!(!state.take());
        state.record("exec_command", false, Duration::ZERO, now + QUIET);
        assert!(state.due);
        state.record("send_to_user", true, Duration::ZERO, now + QUIET);
        assert!(!state.take());
        state.record("exec_command", false, QUIET, now + QUIET * 2);
        state.record("send_to_user", false, Duration::ZERO, now + QUIET * 2);
        assert!(state.take());
        state.record("exec_command", true, QUIET, now + QUIET * 3);
        assert!(!state.take());
    }
}
