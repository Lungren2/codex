mod types;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use codex_code_mode_protocol::RuntimeBounds;
use serde_json::Value as JsonValue;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub(crate) use self::types::CellEvent;
pub(crate) use self::types::CellId;
pub(crate) use self::types::CreateCellRequest;
pub(crate) use self::types::Error;
pub(crate) use self::types::ImageDetail;
pub(crate) use self::types::NestedToolCall;
pub(crate) use self::types::ObserveMode;
pub(crate) use self::types::OutputItem;
pub(crate) use self::types::SessionRuntimeDelegate;
pub(crate) use self::types::ToolDefinition;
pub(crate) use self::types::ToolKind;
pub(crate) use self::types::ToolName;
use crate::TaskFailureHandler;
use crate::cell_actor::CellActor;
use crate::cell_actor::CellError;
use crate::cell_actor::CellEventFuture;
use crate::cell_actor::CellHandle;
use crate::cell_actor::CellHost;
use crate::cell_actor::CellState;
use crate::cell_actor::CellToolCall;
use crate::cell_actor::CompletionCommit;

type RuntimeEventFuture = Pin<Box<dyn Future<Output = Result<CellEvent, Error>> + Send + 'static>>;

/// Owns all cells and shared state for one transport-neutral code-mode session.
pub(crate) struct SessionRuntime<D: SessionRuntimeDelegate> {
    inner: Arc<Inner<D>>,
}

struct Inner<D: SessionRuntimeDelegate> {
    stored_values: Mutex<HashMap<String, JsonValue>>,
    cells: Mutex<HashMap<CellId, CellHandle>>,
    cell_tasks: TaskTracker,
    shutdown_token: CancellationToken,
    delegate: Arc<D>,
    task_failure_handler: Option<TaskFailureHandler>,
    next_cell_id: AtomicU64,
    admitted_cells: AtomicU64,
    admitted_source_bytes: AtomicUsize,
    nested_tool_calls: AtomicU64,
    nested_tool_slots: Arc<Semaphore>,
    bounds: RuntimeBounds,
    deadline: tokio::time::Instant,
}

impl<D: SessionRuntimeDelegate> SessionRuntime<D> {
    pub(crate) fn new(delegate: Arc<D>) -> Self {
        Self::new_with_bounds_and_task_failure_handler(
            delegate,
            RuntimeBounds::default(),
            /*task_failure_handler*/ None,
        )
    }

    pub(crate) fn new_with_task_failure_handler(
        delegate: Arc<D>,
        task_failure_handler: Option<TaskFailureHandler>,
    ) -> Self {
        Self::new_with_bounds_and_task_failure_handler(
            delegate,
            RuntimeBounds::default(),
            task_failure_handler,
        )
    }

    fn new_with_bounds_and_task_failure_handler(
        delegate: Arc<D>,
        bounds: RuntimeBounds,
        task_failure_handler: Option<TaskFailureHandler>,
    ) -> Self {
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(bounds.max_runtime_ms);
        Self {
            inner: Arc::new(Inner {
                stored_values: Mutex::new(HashMap::new()),
                cells: Mutex::new(HashMap::new()),
                cell_tasks: TaskTracker::new(),
                shutdown_token: CancellationToken::new(),
                delegate,
                task_failure_handler,
                next_cell_id: AtomicU64::new(1),
                admitted_cells: AtomicU64::new(0),
                admitted_source_bytes: AtomicUsize::new(0),
                nested_tool_calls: AtomicU64::new(0),
                nested_tool_slots: Arc::new(Semaphore::new(
                    bounds.max_concurrent_nested_tool_calls,
                )),
                bounds,
                deadline,
            }),
        }
    }

    pub(crate) async fn execute(
        &self,
        request: CreateCellRequest,
        initial_observe_mode: ObserveMode,
    ) -> Result<StartedCell, Error> {
        if self.inner.shutdown_token.is_cancelled() {
            return Err(Error::ShuttingDown);
        }
        if tokio::time::Instant::now() >= self.inner.deadline {
            return Err(Error::BoundExceeded(
                "code-mode session exceeded its immutable deadline".to_string(),
            ));
        }
        self.inner
            .admitted_cells
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < self.inner.bounds.max_cells).then_some(count + 1)
            })
            .map_err(|_| {
                Error::BoundExceeded(format!(
                    "code-mode session exceeded its {} cell limit",
                    self.inner.bounds.max_cells
                ))
            })?;
        self.inner
            .admitted_source_bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(request.source.len())
                    .filter(|total| *total <= self.inner.bounds.max_source_bytes)
            })
            .map_err(|used| {
                Error::BoundExceeded(format!(
                    "code-mode session admitted {used} source bytes before this {} byte cell; maximum is {} bytes",
                    request.source.len(),
                    self.inner.bounds.max_source_bytes
                ))
            })?;
        let cell_id = self.allocate_cell_id()?;
        let initial_event = self
            .start_cell(cell_id.clone(), request, initial_observe_mode)
            .await?;
        Ok(StartedCell {
            cell_id,
            initial_event,
        })
    }

    pub(crate) async fn observe(
        &self,
        cell_id: &CellId,
        mode: ObserveMode,
    ) -> Result<CellEvent, Error> {
        self.begin_observe(cell_id, mode).await?.event().await
    }

    pub(crate) async fn begin_observe(
        &self,
        cell_id: &CellId,
        mode: ObserveMode,
    ) -> Result<PendingEvent, Error> {
        let handle = self
            .inner
            .cells
            .lock()
            .await
            .get(cell_id)
            .cloned()
            .ok_or_else(|| Error::MissingCell(cell_id.clone()))?;
        Ok(PendingEvent {
            event: map_actor_event(cell_id.clone(), handle.observe(mode)),
        })
    }

    pub(crate) async fn terminate(&self, cell_id: &CellId) -> Result<CellEvent, Error> {
        let handle = self
            .inner
            .cells
            .lock()
            .await
            .get(cell_id)
            .cloned()
            .ok_or_else(|| Error::MissingCell(cell_id.clone()))?;
        handle
            .terminate()
            .await
            .map_err(|error| actor_error(cell_id, error))
    }

    pub(crate) async fn shutdown(&self) -> Result<(), Error> {
        self.begin_shutdown();
        // Taking the registry lock ensures every cell that passed the shutdown
        // check has registered its actor with the tracker before we wait.
        let cells = self.inner.cells.lock().await;
        self.inner.cell_tasks.close();
        drop(cells);
        self.inner.cell_tasks.wait().await;
        Ok(())
    }

    fn allocate_cell_id(&self) -> Result<CellId, Error> {
        self.inner
            .next_cell_id
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next_cell_id| {
                next_cell_id.checked_add(1)
            })
            .map(|cell_id| CellId::new(cell_id.to_string()))
            .map_err(|_| Error::CellIdSpaceExhausted)
    }

    async fn start_cell(
        &self,
        cell_id: CellId,
        request: CreateCellRequest,
        initial_observe_mode: ObserveMode,
    ) -> Result<RuntimeEventFuture, Error> {
        let stored_values = self.inner.stored_values.lock().await.clone();
        let host = Arc::new(RuntimeCellHost {
            cell_id: cell_id.clone(),
            inner: Arc::clone(&self.inner),
        });
        let mut cells = self.inner.cells.lock().await;
        if self.inner.shutdown_token.is_cancelled() {
            return Err(Error::ShuttingDown);
        }
        if cells.contains_key(&cell_id) {
            return Err(Error::DuplicateCell(cell_id));
        }
        if cells.len() >= self.inner.bounds.max_concurrent_cells {
            return Err(Error::BoundExceeded(format!(
                "code-mode session exceeded its {} concurrent cell limit",
                self.inner.bounds.max_concurrent_cells
            )));
        }
        let cell_state = Arc::new(CellState::new(self.inner.shutdown_token.child_token()));
        let deadline_token = cell_state.cancellation_token();
        let deadline = self.inner.deadline;
        let (handle, initial_event, task) = CellActor::prepare(
            request,
            stored_values,
            host,
            initial_observe_mode,
            cell_state,
            self.inner.task_failure_handler.clone(),
        )
        .map_err(Error::Runtime)?;
        cells.insert(cell_id.clone(), handle);
        self.inner.cell_tasks.spawn(async move {
            tokio::select! {
                _ = deadline_token.cancelled() => {}
                () = tokio::time::sleep_until(deadline) => deadline_token.cancel(),
            }
        });
        let task = self.inner.cell_tasks.spawn(task);
        if let Some(task_failure_handler) = self.inner.task_failure_handler.clone() {
            let failed_cell_id = cell_id.clone();
            let _failure_watcher = self.inner.cell_tasks.spawn(async move {
                if let Err(err) = task.await {
                    task_failure_handler(format!(
                        "code-mode cell {failed_cell_id} task failed: {err}"
                    ));
                }
            });
        }
        drop(cells);
        Ok(map_actor_event(cell_id, initial_event))
    }

    fn begin_shutdown(&self) {
        self.inner.shutdown_token.cancel();
        self.inner.cell_tasks.close();
    }
}

impl<D: SessionRuntimeDelegate> Drop for SessionRuntime<D> {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

/// A cell admitted by [`SessionRuntime::execute`].
pub(crate) struct StartedCell {
    pub(crate) cell_id: CellId,
    initial_event: RuntimeEventFuture,
}

impl StartedCell {
    pub(crate) async fn initial_event(self) -> Result<CellEvent, Error> {
        self.initial_event.await
    }
}

/// An admitted observation that has not reached its requested frontier yet.
pub(crate) struct PendingEvent {
    event: RuntimeEventFuture,
}

impl PendingEvent {
    pub(crate) async fn event(self) -> Result<CellEvent, Error> {
        self.event.await
    }
}

struct RuntimeCellHost<D: SessionRuntimeDelegate> {
    cell_id: CellId,
    inner: Arc<Inner<D>>,
}

impl<D: SessionRuntimeDelegate> CellHost for RuntimeCellHost<D> {
    async fn invoke_tool(
        &self,
        invocation: CellToolCall,
        cancellation_token: CancellationToken,
    ) -> Result<JsonValue, String> {
        self.inner
            .nested_tool_calls
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < self.inner.bounds.max_nested_tool_calls).then_some(count + 1)
            })
            .map_err(|_| {
                format!(
                    "code-mode session exceeded its {} nested tool call limit",
                    self.inner.bounds.max_nested_tool_calls
                )
            })?;
        let _nested_tool_slot = Arc::clone(&self.inner.nested_tool_slots)
            .try_acquire_owned()
            .map_err(|_| {
                format!(
                    "code-mode session exceeded its {} concurrent nested tool call limit",
                    self.inner.bounds.max_concurrent_nested_tool_calls
                )
            })?;
        let invocation = NestedToolCall {
            cell_id: self.cell_id.clone(),
            runtime_tool_call_id: invocation.id,
            tool_name: invocation.name,
            tool_kind: invocation.kind,
            input: invocation.input,
        };
        tokio::select! {
            result = self.inner.delegate.invoke_tool(
                NestedToolCall {
                    cell_id: invocation.cell_id,
                    runtime_tool_call_id: invocation.runtime_tool_call_id,
                    tool_name: invocation.tool_name,
                    tool_kind: invocation.tool_kind,
                    input: invocation.input,
                },
                cancellation_token.clone(),
            ) => result,
            () = tokio::time::sleep_until(self.inner.deadline) => {
                cancellation_token.cancel();
                Err("code-mode session exceeded its immutable deadline".to_string())
            }
        }
    }

    async fn notify(
        &self,
        call_id: String,
        text: String,
        cancellation_token: CancellationToken,
    ) -> Result<(), String> {
        self.inner
            .delegate
            .notify(call_id, self.cell_id.clone(), text, cancellation_token)
            .await
    }

    async fn commit_completion(
        &self,
        stored_value_writes: HashMap<String, JsonValue>,
        event: CellEvent,
        pending_initial_yield_items: Option<Vec<OutputItem>>,
        cell_state: Arc<CellState>,
    ) -> CompletionCommit {
        let cancellation_token = cell_state.cancellation_token();
        let event = bounded_completion_event(
            event,
            pending_initial_yield_items.as_deref(),
            self.inner.bounds.max_returned_bytes,
        );
        let mut stored_values = tokio::select! {
            biased;
            _ = cancellation_token.cancelled() => {
                return CompletionCommit::Rejected(event);
            }
            stored_values = self.inner.stored_values.lock() => stored_values,
        };
        let mut projected_values = stored_values.clone();
        projected_values.extend(stored_value_writes.clone());
        if serialized_stored_bytes(&projected_values) > self.inner.bounds.max_stored_bytes {
            return cell_state.commit_completion(
                CellEvent::Completed {
                    content_items: Vec::new(),
                    error_text: Some(format!(
                        "code-mode session exceeded its {} stored byte limit",
                        self.inner.bounds.max_stored_bytes
                    )),
                },
                pending_initial_yield_items,
                || {},
            );
        }
        cell_state.commit_completion(event, pending_initial_yield_items, || {
            stored_values.extend(stored_value_writes);
        })
    }

    async fn closed(&self) {
        self.inner.cells.lock().await.remove(&self.cell_id);
        self.inner.delegate.cell_closed(&self.cell_id);
    }
}

fn map_actor_event(cell_id: CellId, event: CellEventFuture) -> RuntimeEventFuture {
    Box::pin(async move { event.await.map_err(|error| actor_error(&cell_id, error)) })
}

fn actor_error(cell_id: &CellId, error: CellError) -> Error {
    match error {
        CellError::Busy => Error::BusyObserver(cell_id.clone()),
        CellError::AlreadyTerminating => Error::AlreadyTerminating(cell_id.clone()),
        CellError::Closed => Error::ClosedCell(cell_id.clone()),
    }
}

fn bounded_completion_event(
    event: CellEvent,
    pending_initial_yield_items: Option<&[OutputItem]>,
    max_returned_bytes: usize,
) -> CellEvent {
    let returned_bytes = pending_initial_yield_items.map_or(0, output_items_bytes)
        + match &event {
            CellEvent::Yielded { content_items }
            | CellEvent::Completed { content_items, .. }
            | CellEvent::Terminated { content_items }
            | CellEvent::Pending { content_items, .. } => output_items_bytes(content_items),
        };
    if returned_bytes <= max_returned_bytes {
        return event;
    }
    CellEvent::Completed {
        content_items: Vec::new(),
        error_text: Some(format!(
            "code-mode cell returned {returned_bytes} bytes; maximum is {max_returned_bytes} bytes"
        )),
    }
}

fn output_items_bytes(items: &[OutputItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            OutputItem::Text { text } => text.len(),
            OutputItem::Image { image_url, .. } => image_url.len(),
        })
        .sum()
}

fn serialized_stored_bytes(values: &HashMap<String, JsonValue>) -> usize {
    serde_json::to_vec(values).map_or(usize::MAX, |serialized| serialized.len())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
