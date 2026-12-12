use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lens_hub::{CreateAnnotationRequest, CreateSessionRequest, HubClient, HubError};
use lenscore::{Annotation, LensEventEnvelope, SurfaceKind, TargetDescriptor};

const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_QUEUED_ANNOTATIONS: usize = 256;

/// Configuration for [`HubSyncWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubSyncConfig {
    pub base_url: Option<String>,
    pub token: Option<String>,
    pub hub_dir: Option<PathBuf>,
    pub session_title: String,
    pub surface_kind: SurfaceKind,
    pub url_or_window: String,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for HubSyncConfig {
    fn default() -> Self {
        Self {
            base_url: None,
            token: None,
            hub_dir: None,
            session_title: "Dioxus Native App".to_string(),
            surface_kind: SurfaceKind::BlitzDom,
            url_or_window: "native://main".to_string(),
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
        }
    }
}

/// Outbound commands sent from the UI thread to [`HubSyncWorker`].
#[derive(Debug, Clone, PartialEq)]
pub enum HubCommand {
    PublishSelection(Option<TargetDescriptor>),
    CreateAnnotation(Annotation),
    SetPickerMode(bool),
    Shutdown,
}

/// Inbound events drained by the UI thread from [`HubSyncWorker`].
#[derive(Debug, Clone, PartialEq)]
pub enum HubInboundEvent {
    ConnectionState {
        online: bool,
        session_id: Option<String>,
        queued_count: usize,
    },
    RemoteEvent(Box<LensEventEnvelope>),
}

struct WorkerState {
    online: bool,
    session_id: Option<String>,
    outbound_annotations: VecDeque<Annotation>,
    pending_selection: Option<Option<TargetDescriptor>>,
    pending_picker: Option<bool>,
    local_to_server_ids: HashMap<String, String>,
    active_sse_cancel: Option<Arc<AtomicBool>>,
}

struct WorkerShared {
    shutdown: AtomicBool,
    last_seen_seq: AtomicU64,
    state: Mutex<WorkerState>,
    condvar: Condvar,
    inbound: Mutex<VecDeque<HubInboundEvent>>,
    waker: Arc<dyn Fn() + Send + Sync>,
}

impl WorkerShared {
    fn push_inbound(&self, event: HubInboundEvent) {
        {
            let mut inbound = self.inbound.lock().unwrap_or_else(|e| e.into_inner());
            inbound.push_back(event);
        }
        (self.waker)();
    }

    fn emit_connection_state(&self, online: bool, session_id: Option<String>, queued_count: usize) {
        self.push_inbound(HubInboundEvent::ConnectionState {
            online,
            session_id,
            queued_count,
        });
    }
}

/// Non-blocking background Hub sync worker with bounded offline queueing,
/// exponential reconnect backoff, FIFO queue flushing, and live SSE streaming.
///
/// Automatically signals shutdown and joins its background threads on [`Drop`].
pub struct HubSyncWorker {
    shared: Arc<WorkerShared>,
    worker_thread: Option<JoinHandle<()>>,
}

impl HubSyncWorker {
    /// Spawns the background Hub sync worker thread.
    ///
    /// `waker` is invoked whenever an inbound event or connection state change
    /// is queued so the native UI event loop wakes immediately.
    pub fn start(config: HubSyncConfig, waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(WorkerShared {
            shutdown: AtomicBool::new(false),
            last_seen_seq: AtomicU64::new(0),
            state: Mutex::new(WorkerState {
                online: false,
                session_id: None,
                outbound_annotations: VecDeque::new(),
                pending_selection: None,
                pending_picker: None,
                local_to_server_ids: HashMap::new(),
                active_sse_cancel: None,
            }),
            condvar: Condvar::new(),
            inbound: Mutex::new(VecDeque::new()),
            waker,
        });

        let thread_shared = Arc::clone(&shared);
        let worker_thread = thread::Builder::new()
            .name("lensoxus-hub-sync".to_string())
            .spawn(move || run_worker_loop(config, thread_shared))
            .expect("failed to spawn lensoxus-hub-sync thread");

        Self {
            shared,
            worker_thread: Some(worker_thread),
        }
    }

    /// Enqueues an outbound [`HubCommand`] without ever blocking on network I/O.
    pub fn send(&self, cmd: HubCommand) {
        match cmd {
            HubCommand::Shutdown => {
                self.request_shutdown();
            }
            HubCommand::CreateAnnotation(annotation) => {
                let offline_snapshot = {
                    let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.outbound_annotations.len() >= MAX_QUEUED_ANNOTATIONS {
                        state.outbound_annotations.pop_front();
                    }
                    state.outbound_annotations.push_back(annotation);
                    let queued_count = state.outbound_annotations.len();
                    if !state.online {
                        Some((state.session_id.clone(), queued_count))
                    } else {
                        None
                    }
                };
                if let Some((session_id, queued_count)) = offline_snapshot {
                    self.shared
                        .emit_connection_state(false, session_id, queued_count);
                }
                self.shared.condvar.notify_one();
            }
            HubCommand::PublishSelection(target) => {
                {
                    let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.pending_selection = Some(target);
                }
                self.shared.condvar.notify_one();
            }
            HubCommand::SetPickerMode(enabled) => {
                {
                    let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.pending_picker = Some(enabled);
                }
                self.shared.condvar.notify_one();
            }
        }
    }

    /// Drains all queued inbound events without blocking.
    pub fn try_drain_events(&self) -> Vec<HubInboundEvent> {
        let mut inbound = self.shared.inbound.lock().unwrap_or_else(|e| e.into_inner());
        inbound.drain(..).collect()
    }

    /// Signals background threads to stop cleanly without waiting for join.
    pub fn request_shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        {
            let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cancel) = state.active_sse_cancel.as_ref() {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        self.shared.condvar.notify_all();
    }

    /// Returns the server-assigned annotation ID recorded for `local_id`, if synced.
    pub fn mapped_server_id(&self, local_id: &str) -> Option<String> {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.local_to_server_ids.get(local_id).cloned()
    }
}

impl Drop for HubSyncWorker {
    fn drop(&mut self) {
        self.request_shutdown();
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}

fn build_client(config: &HubSyncConfig) -> Result<HubClient, HubError> {
    let client = if let Some(ref base_url) = config.base_url {
        HubClient::new(base_url.clone(), config.token.clone().unwrap_or_default())
    } else {
        HubClient::discover(config.hub_dir.as_deref())?
    };
    Ok(client.with_timeouts(CONNECT_TIMEOUT, REQUEST_READ_TIMEOUT))
}

fn run_worker_loop(config: HubSyncConfig, shared: Arc<WorkerShared>) {
    let initial_backoff = config.initial_backoff.max(Duration::from_millis(10));
    let max_backoff = config.max_backoff.max(initial_backoff);
    let mut backoff = initial_backoff;

    while !shared.shutdown.load(Ordering::SeqCst) {
        // Attempt discovery + health check + session registration.
        let connect_result = build_client(&config).and_then(|client| {
            client.health()?;
            let existing_sid = {
                let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.session_id.clone()
            };
            let session_id = match existing_sid {
                Some(ref sid) if client.get_session(sid).is_ok() => sid.clone(),
                _ => {
                    let created = client.create_session(&CreateSessionRequest {
                        id: None,
                        title: config.session_title.clone(),
                        surface_kind: config.surface_kind,
                        host_pid: Some(std::process::id()),
                        url_or_window: config.url_or_window.clone(),
                    })?;
                    shared.last_seen_seq.store(0, Ordering::Release);
                    created.id
                }
            };
            Ok((client, session_id))
        });

        let (client, session_id) = match connect_result {
            Ok(pair) => {
                backoff = initial_backoff;
                pair
            }
            Err(_) => {
                // Report offline state on initial failure if needed, then sleep with bounded backoff.
                wait_backoff(&shared, backoff);
                backoff = backoff.saturating_mul(2).min(max_backoff);
                continue;
            }
        };

        // Transition to online and start SSE reader thread.
        let sse_cancel = Arc::new(AtomicBool::new(false));
        let sse_disconnected = Arc::new(AtomicBool::new(false));
        let queued_count = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.online = true;
            state.session_id = Some(session_id.clone());
            state.active_sse_cancel = Some(Arc::clone(&sse_cancel));
            state.outbound_annotations.len()
        };
        shared.emit_connection_state(true, Some(session_id.clone()), queued_count);

        let sse_handle = spawn_sse_reader(
            client.clone(),
            session_id.clone(),
            Arc::clone(&shared),
            Arc::clone(&sse_cancel),
            Arc::clone(&sse_disconnected),
        );

        // Connected command & flush loop.
        let mut disconnect_needed = false;
        while !shared.shutdown.load(Ordering::SeqCst) && !sse_disconnected.load(Ordering::Acquire) {
            // 1. Flush queued annotations in strict FIFO order.
            let next_annotation = {
                let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.outbound_annotations.front().cloned()
            };
            if let Some(ann) = next_annotation {
                let req = CreateAnnotationRequest {
                    id: Some(ann.id.clone()),
                    target: ann.target.clone(),
                    pin_offset: ann.pin_offset,
                    comment: ann.comment.clone(),
                    intent: ann.intent,
                    severity: ann.severity,
                    screenshot_path: ann.screenshot_path.clone(),
                };
                match client.create_annotation(&session_id, &req) {
                    Ok(created) => {
                        let remaining = {
                            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.outbound_annotations.pop_front();
                            state
                                .local_to_server_ids
                                .insert(ann.id.clone(), created.id.clone());
                            state.outbound_annotations.len()
                        };
                        shared.emit_connection_state(true, Some(session_id.clone()), remaining);
                        continue;
                    }
                    Err(HubError::Conflict(_)) | Err(HubError::BadRequest(_)) => {
                        let remaining = {
                            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.outbound_annotations.pop_front();
                            state.outbound_annotations.len()
                        };
                        shared.emit_connection_state(true, Some(session_id.clone()), remaining);
                        continue;
                    }
                    Err(_) => {
                        disconnect_needed = true;
                        break;
                    }
                }
            }

            // 2. Flush latest pending selection if any.
            let next_selection = {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.pending_selection.take()
            };
            if let Some(target) = next_selection {
                if client.set_selection(&session_id, target).is_err() {
                    disconnect_needed = true;
                    break;
                }
                continue;
            }

            // 3. Flush latest pending picker toggle if any.
            let next_picker = {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.pending_picker.take()
            };
            if let Some(enabled) = next_picker {
                if client.set_picker(&session_id, enabled).is_err() {
                    disconnect_needed = true;
                    break;
                }
                continue;
            }

            // 4. Wait until new outbound work arrives, SSE disconnects, or shutdown is signaled.
            let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if !shared.shutdown.load(Ordering::SeqCst)
                && !sse_disconnected.load(Ordering::Acquire)
                && state.outbound_annotations.is_empty()
                && state.pending_selection.is_none()
                && state.pending_picker.is_none()
            {
                let _ = shared
                    .condvar
                    .wait_timeout(state, Duration::from_millis(200));
            }
        }

        // Clean up SSE reader before transitioning offline or exiting.
        sse_cancel.store(true, Ordering::SeqCst);
        let _ = sse_handle.join();

        let (queued_count, sid_snapshot) = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.online = false;
            state.active_sse_cancel = None;
            (state.outbound_annotations.len(), state.session_id.clone())
        };

        if !shared.shutdown.load(Ordering::SeqCst) {
            shared.emit_connection_state(false, sid_snapshot, queued_count);
            if disconnect_needed || sse_disconnected.load(Ordering::Acquire) {
                wait_backoff(&shared, backoff);
                backoff = backoff.saturating_mul(2).min(max_backoff);
            }
        }
    }
}

fn spawn_sse_reader(
    client: HubClient,
    session_id: String,
    shared: Arc<WorkerShared>,
    cancel: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("lensoxus-hub-sse".to_string())
        .spawn(move || {
            let since = shared.last_seen_seq.load(Ordering::Acquire);
            let cancel_for_sub = Arc::clone(&cancel);
            let _ = client.subscribe_events(since, Some(&session_id), cancel_for_sub, |env| {
                if shared.shutdown.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                    return false;
                }
                shared.last_seen_seq.fetch_max(env.sequence, Ordering::AcqRel);
                shared.push_inbound(HubInboundEvent::RemoteEvent(Box::new(env)));
                true
            });
            disconnected.store(true, Ordering::Release);
            shared.condvar.notify_all();
        })
        .expect("failed to spawn lensoxus-hub-sse thread")
}

fn wait_backoff(shared: &WorkerShared, duration: Duration) {
    let deadline = Instant::now() + duration;
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    while !shared.shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (guard, timeout_res) = shared
            .condvar
            .wait_timeout(state, remaining)
            .unwrap_or_else(|e| e.into_inner());
        state = guard;
        if timeout_res.timed_out() {
            break;
        }
    }
}
