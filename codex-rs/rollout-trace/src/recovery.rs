//! Discovery and recovery of an unfinished rollout trace bundle.

use std::fs::File;
use std::path::Path;

use crate::AgentThreadId;
use crate::RawTraceEvent;
use crate::RawTraceEventPayload;
use crate::TraceWriter;
use crate::bundle::MANIFEST_FILE_NAME;
use crate::bundle::RAW_EVENT_LOG_FILE_NAME;
use crate::bundle::TraceBundleManifest;

pub(crate) struct RecoveredTrace {
    pub(crate) writer: TraceWriter,
    pub(crate) root_thread_id: AgentThreadId,
}

pub(crate) fn recover_latest(
    root: &Path,
    thread_id: &str,
) -> anyhow::Result<Option<RecoveredTrace>> {
    std::fs::create_dir_all(root)?;
    let mut candidates: Vec<_> = std::fs::read_dir(root)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter_map(|bundle_dir| {
            let manifest: TraceBundleManifest =
                serde_json::from_reader(File::open(bundle_dir.join(MANIFEST_FILE_NAME)).ok()?)
                    .ok()?;
            bundle_contains_thread(&bundle_dir, &manifest, thread_id).then_some((
                manifest.started_at_unix_ms,
                manifest.root_thread_id,
                bundle_dir,
            ))
        })
        .collect();
    candidates.sort_by_key(|(started_at_unix_ms, _, _)| *started_at_unix_ms);
    while let Some((_, root_thread_id, bundle_dir)) = candidates.pop() {
        let writer = TraceWriter::open(bundle_dir)?;
        if writer.rollout_ended() {
            continue;
        }
        writer.recover_abandoned_stages()?;
        return Ok(Some(RecoveredTrace {
            writer,
            root_thread_id,
        }));
    }
    Ok(None)
}

fn bundle_contains_thread(
    bundle_dir: &Path,
    manifest: &TraceBundleManifest,
    thread_id: &str,
) -> bool {
    if manifest.root_thread_id == thread_id {
        return true;
    }
    let Ok(event_log) = std::fs::read_to_string(bundle_dir.join(RAW_EVENT_LOG_FILE_NAME)) else {
        return false;
    };
    event_log.lines().any(|line| {
        let Ok(event) = serde_json::from_str::<RawTraceEvent>(line) else {
            return false;
        };
        matches!(
            event.payload,
            RawTraceEventPayload::ThreadStarted {
                thread_id: started_thread_id,
                ..
            } if started_thread_id == thread_id
        )
    })
}
