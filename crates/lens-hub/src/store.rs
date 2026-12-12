use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lenscore::{
    Annotation, AnnotationStatus, LensError, LensEvent, LensEventEnvelope, PROTOCOL_VERSION,
    Session, SessionStatus, TargetDescriptor, ThreadMessage,
};

use crate::discovery::{ensure_hub_dir, generate_id, open_private_file, set_private_file_permissions};
use crate::error::HubError;
use crate::types::{
    AddThreadMessageRequest, CreateAnnotationRequest, CreateSessionRequest,
    DeleteAnnotationResponse, HealthResponse, PickerResponse, SelectionResponse,
    SessionDetailResponse, UpdateAnnotationRequest, now_ms,
};

struct StoreState {
    sessions: BTreeMap<String, Session>,
    selected_targets: BTreeMap<String, Option<TargetDescriptor>>,
    picker_modes: BTreeMap<String, bool>,
    annotations: BTreeMap<String, Annotation>,
    events: Vec<LensEventEnvelope>,
    next_sequence: u64,
    store_file: File,
    store_path: PathBuf,
}

struct StoreInner {
    state: Mutex<StoreState>,
    condvar: Condvar,
    started_at: Instant,
    started_at_ms: u64,
    shutdown: AtomicBool,
}

/// Thread-safe, append-only JSONL-backed state store for `lens-hub`.
#[derive(Clone)]
pub struct HubStore {
    inner: Arc<StoreInner>,
}

impl HubStore {
    /// Opens or creates `store.jsonl` at `store_path`, setting `0o600` permissions on Unix
    /// and replaying any previously persisted `LensEventEnvelope` lines.
    ///
    /// If the final line of the file is truncated (e.g. from a crash mid-write), it is
    /// tolerated and trimmed cleanly so subsequent appends remain valid JSONL.
    pub fn open(store_path: impl AsRef<Path>) -> Result<Self, HubError> {
        let store_path = store_path.as_ref().to_path_buf();
        if let Some(parent) = store_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_hub_dir(parent)?;
        }

        // Ensure the store file exists with 0o600 permissions before reading.
        {
            let _ = open_private_file(&store_path, true, true)?;
        }

        let mut sessions = BTreeMap::new();
        let mut selected_targets = BTreeMap::new();
        let mut picker_modes = BTreeMap::new();
        let mut annotations = BTreeMap::new();
        let mut events = Vec::new();
        let mut max_seq: u64 = 0;

        // Read and replay existing JSONL lines while tracking valid byte offsets.
        let mut valid_len: u64 = 0;
        let mut truncated_tail = false;
        {
            let file = File::open(&store_path)?;
            let mut reader = BufReader::new(file);
            let mut line = String::new();
            let mut offset: u64 = 0;

            loop {
                line.clear();
                let bytes_read = reader.read_line(&mut line)?;
                if bytes_read == 0 {
                    break;
                }
                let next_offset = offset + bytes_read as u64;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    offset = next_offset;
                    valid_len = next_offset;
                    continue;
                }

                match serde_json::from_str::<LensEventEnvelope>(trimmed) {
                    Ok(env) => {
                        max_seq = max_seq.max(env.sequence);
                        apply_event_to_maps(
                            &mut sessions,
                            &mut selected_targets,
                            &mut picker_modes,
                            &mut annotations,
                            &env,
                        );
                        events.push(env);
                        offset = next_offset;
                        valid_len = next_offset;
                    }
                    Err(err) => {
                        // Tolerate only a trailing truncated line (no non-empty lines after it).
                        let mut rest = String::new();
                        let mut has_more_non_empty = false;
                        while reader.read_line(&mut rest)? > 0 {
                            if !rest.trim().is_empty() {
                                has_more_non_empty = true;
                                break;
                            }
                            rest.clear();
                        }
                        if has_more_non_empty {
                            return Err(HubError::Protocol(format!(
                                "corrupt store.jsonl line at byte offset {offset}: {err}"
                            )));
                        }
                        truncated_tail = true;
                        break;
                    }
                }
            }
        }

        if truncated_tail {
            let truncate_file = OpenOptions::new().write(true).open(&store_path)?;
            truncate_file.set_len(valid_len)?;
            truncate_file.sync_all()?;
            set_private_file_permissions(&store_path)?;
        }

        let store_file = open_private_file(&store_path, true, false)?;

        let started_at_ms = now_ms();
        Ok(Self {
            inner: Arc::new(StoreInner {
                state: Mutex::new(StoreState {
                    sessions,
                    selected_targets,
                    picker_modes,
                    annotations,
                    events,
                    next_sequence: max_seq + 1,
                    store_file,
                    store_path,
                }),
                condvar: Condvar::new(),
                started_at: Instant::now(),
                started_at_ms,
                shutdown: AtomicBool::new(false),
            }),
        })
    }

    /// Returns the UTC start timestamp (ms) of this store instance.
    pub fn started_at_ms(&self) -> u64 {
        self.inner.started_at_ms
    }

    /// Returns the filesystem path of the backing `store.jsonl`.
    pub fn store_path(&self) -> PathBuf {
        self.lock_state().store_path.clone()
    }

    /// Signals shutdown so any threads blocked in [`Self::wait_for_events_since`] wake immediately.
    pub fn signal_shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.inner.condvar.notify_all();
    }

    /// Returns `true` if shutdown has been signaled.
    pub fn is_shutdown(&self) -> bool {
        self.inner.shutdown.load(Ordering::SeqCst)
    }

    /// Returns health and telemetry counters for `GET /health`.
    pub fn health(&self) -> HealthResponse {
        let state = self.lock_state();
        let pending_count = state
            .annotations
            .values()
            .filter(|a| a.status == AnnotationStatus::Pending)
            .count();
        HealthResponse {
            protocol_version: PROTOCOL_VERSION,
            pid: std::process::id(),
            uptime_ms: self
                .inner
                .started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
            session_count: state.sessions.len(),
            pending_count,
            sequence: state.next_sequence.saturating_sub(1),
        }
    }

    /// Returns the highest emitted event sequence number (or `0` if none).
    pub fn last_sequence(&self) -> u64 {
        self.lock_state().next_sequence.saturating_sub(1)
    }

    /// Creates a new session and appends a `SessionCreated` event.
    pub fn create_session(&self, req: CreateSessionRequest) -> Result<Session, HubError> {
        let mut state = self.lock_state();
        let id = match req.id {
            Some(id) if !id.trim().is_empty() => {
                if state.sessions.contains_key(&id) {
                    return Err(HubError::Conflict(format!(
                        "session '{id}' already exists"
                    )));
                }
                id
            }
            _ => generate_id("sess"),
        };

        let now = now_ms();
        let session = Session {
            id: id.clone(),
            title: req.title,
            surface_kind: req.surface_kind,
            host_pid: req.host_pid,
            url_or_window: req.url_or_window,
            status: SessionStatus::Active,
            created_at_ms: now,
            updated_at_ms: now,
        };

        append_and_apply(
            &mut state,
            id,
            now,
            LensEvent::SessionCreated(session.clone()),
        )?;
        self.inner.condvar.notify_all();
        Ok(session)
    }

    /// Lists all sessions sorted by `created_at_ms` ascending, then `id`.
    pub fn list_sessions(&self) -> Vec<Session> {
        let state = self.lock_state();
        let mut sessions: Vec<Session> = state.sessions.values().cloned().collect();
        sessions.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        sessions
    }

    /// Returns full session detail including selected target, picker mode, and annotations.
    pub fn get_session_detail(&self, session_id: &str) -> Result<SessionDetailResponse, HubError> {
        let state = self.lock_state();
        let session = state
            .sessions
            .get(session_id)
            .cloned()
            .ok_or_else(|| HubError::NotFound(format!("session '{session_id}' not found")))?;

        let selected_target = state
            .selected_targets
            .get(session_id)
            .cloned()
            .flatten();
        let picker_enabled = state.picker_modes.get(session_id).copied().unwrap_or(false);

        let mut annotations: Vec<Annotation> = state
            .annotations
            .values()
            .filter(|a| a.session_id == session_id)
            .cloned()
            .collect();
        annotations.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(SessionDetailResponse {
            session,
            selected_target,
            picker_enabled,
            annotations,
        })
    }

    /// Sets or clears the live selected target for a session and emits `TargetSelected`.
    pub fn set_selection(
        &self,
        session_id: &str,
        target: Option<TargetDescriptor>,
    ) -> Result<SelectionResponse, HubError> {
        let mut state = self.lock_state();
        if !state.sessions.contains_key(session_id) {
            return Err(HubError::NotFound(format!(
                "session '{session_id}' not found"
            )));
        }

        let now = now_ms();
        append_and_apply(
            &mut state,
            session_id.to_string(),
            now,
            LensEvent::TargetSelected {
                target: target.clone(),
            },
        )?;
        self.inner.condvar.notify_all();

        Ok(SelectionResponse {
            session_id: session_id.to_string(),
            selected_target: target,
        })
    }

    /// Toggles picker mode for a session and emits `PickerModeChanged`.
    pub fn set_picker(&self, session_id: &str, enabled: bool) -> Result<PickerResponse, HubError> {
        let mut state = self.lock_state();
        if !state.sessions.contains_key(session_id) {
            return Err(HubError::NotFound(format!(
                "session '{session_id}' not found"
            )));
        }

        let now = now_ms();
        append_and_apply(
            &mut state,
            session_id.to_string(),
            now,
            LensEvent::PickerModeChanged { enabled },
        )?;
        self.inner.condvar.notify_all();

        Ok(PickerResponse {
            session_id: session_id.to_string(),
            picker_enabled: enabled,
        })
    }

    /// Creates a new annotation attached to `session_id` and emits `AnnotationCreated`.
    pub fn create_annotation(
        &self,
        session_id: &str,
        req: CreateAnnotationRequest,
    ) -> Result<Annotation, HubError> {
        let mut state = self.lock_state();
        if !state.sessions.contains_key(session_id) {
            return Err(HubError::NotFound(format!(
                "session '{session_id}' not found"
            )));
        }

        let id = match req.id {
            Some(id) if !id.trim().is_empty() => {
                if state.annotations.contains_key(&id) {
                    return Err(HubError::Conflict(format!(
                        "annotation '{id}' already exists"
                    )));
                }
                id
            }
            _ => generate_id("ann"),
        };

        let now = now_ms();
        let annotation = Annotation {
            id,
            session_id: session_id.to_string(),
            target: req.target,
            pin_offset: req.pin_offset,
            comment: req.comment,
            intent: req.intent,
            severity: req.severity,
            status: AnnotationStatus::Pending,
            thread: Vec::new(),
            screenshot_path: req.screenshot_path,
            created_at_ms: now,
            updated_at_ms: now,
            resolved_by: None,
        };

        // Enforces non-empty comment and finite positive target bounds.
        annotation.validate()?;

        append_and_apply(
            &mut state,
            session_id.to_string(),
            now,
            LensEvent::AnnotationCreated(annotation.clone()),
        )?;
        self.inner.condvar.notify_all();
        Ok(annotation)
    }

    /// Lists `Pending` (and optionally `Acknowledged`) annotations, optionally filtered by session.
    pub fn list_pending_annotations(
        &self,
        session_id: Option<&str>,
        include_acknowledged: bool,
    ) -> Vec<Annotation> {
        let state = self.lock_state();
        let mut list: Vec<Annotation> = state
            .annotations
            .values()
            .filter(|a| {
                let session_ok = session_id.is_none_or(|sid| a.session_id == sid);
                let status_ok = a.status == AnnotationStatus::Pending
                    || (include_acknowledged && a.status == AnnotationStatus::Acknowledged);
                session_ok && status_ok
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Updates an annotation, enforcing `lenscore::Annotation::transition_status` invariants.
    pub fn update_annotation(
        &self,
        annotation_id: &str,
        req: UpdateAnnotationRequest,
    ) -> Result<Annotation, HubError> {
        let mut state = self.lock_state();
        let existing = state
            .annotations
            .get(annotation_id)
            .cloned()
            .ok_or_else(|| HubError::NotFound(format!("annotation '{annotation_id}' not found")))?;

        let now = now_ms();
        let mut updated = existing;

        if let Some(comment) = req.comment {
            if comment.trim().is_empty() {
                return Err(HubError::Lens(LensError::EmptyComment));
            }
            updated.comment = comment;
        }
        if let Some(intent) = req.intent {
            updated.intent = intent;
        }
        if let Some(severity) = req.severity {
            updated.severity = severity;
        }
        if let Some(next_status) = req.status {
            updated.transition_status(next_status, now, req.resolved_by)?;
        } else if let Some(role) = req.resolved_by {
            updated.resolved_by = Some(role);
        }
        updated.updated_at_ms = now;

        let session_id = updated.session_id.clone();
        append_and_apply(
            &mut state,
            session_id,
            now,
            LensEvent::AnnotationUpdated(updated.clone()),
        )?;
        self.inner.condvar.notify_all();
        Ok(updated)
    }

    /// Deletes an annotation by ID and emits `AnnotationDeleted`.
    pub fn delete_annotation(
        &self,
        annotation_id: &str,
    ) -> Result<DeleteAnnotationResponse, HubError> {
        let mut state = self.lock_state();
        let session_id = state
            .annotations
            .get(annotation_id)
            .map(|a| a.session_id.clone())
            .ok_or_else(|| HubError::NotFound(format!("annotation '{annotation_id}' not found")))?;

        let now = now_ms();
        append_and_apply(
            &mut state,
            session_id,
            now,
            LensEvent::AnnotationDeleted {
                annotation_id: annotation_id.to_string(),
            },
        )?;
        self.inner.condvar.notify_all();

        Ok(DeleteAnnotationResponse {
            deleted: true,
            annotation_id: annotation_id.to_string(),
        })
    }

    /// Appends a discussion thread message to an annotation and emits `ThreadMessageAdded`.
    pub fn add_thread_message(
        &self,
        annotation_id: &str,
        req: AddThreadMessageRequest,
    ) -> Result<ThreadMessage, HubError> {
        if req.content.trim().is_empty() {
            return Err(HubError::BadRequest(
                "thread message content must not be empty".to_string(),
            ));
        }

        let mut state = self.lock_state();
        let session_id = state
            .annotations
            .get(annotation_id)
            .map(|a| a.session_id.clone())
            .ok_or_else(|| HubError::NotFound(format!("annotation '{annotation_id}' not found")))?;

        let id = match req.id {
            Some(id) if !id.trim().is_empty() => id,
            _ => generate_id("msg"),
        };
        let now = now_ms();
        let message = ThreadMessage {
            id,
            role: req.role,
            content: req.content,
            timestamp_ms: now,
        };

        append_and_apply(
            &mut state,
            session_id,
            now,
            LensEvent::ThreadMessageAdded {
                annotation_id: annotation_id.to_string(),
                message: message.clone(),
            },
        )?;
        self.inner.condvar.notify_all();
        Ok(message)
    }

    /// Returns all persisted events with `sequence > since_seq`, optionally filtered by session.
    pub fn events_since(
        &self,
        since_seq: u64,
        session_filter: Option<&str>,
    ) -> Vec<LensEventEnvelope> {
        let state = self.lock_state();
        collect_events_since(&state.events, since_seq, session_filter)
    }

    /// Blocks on a `Condvar` until at least one matching event with `sequence > since_seq`
    /// arrives, `timeout` elapses, or shutdown is signaled. Never busy-polls.
    pub fn wait_for_events_since(
        &self,
        since_seq: u64,
        session_filter: Option<&str>,
        timeout: Duration,
    ) -> Vec<LensEventEnvelope> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.lock_state();

        loop {
            let matching = collect_events_since(&guard.events, since_seq, session_filter);
            if !matching.is_empty() {
                return matching;
            }
            if self.is_shutdown() {
                return Vec::new();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Vec::new();
            }

            let wait_result = self.inner.condvar.wait_timeout(guard, remaining);
            match wait_result {
                Ok((next_guard, timeout_res)) => {
                    guard = next_guard;
                    if timeout_res.timed_out() {
                        return collect_events_since(&guard.events, since_seq, session_filter);
                    }
                }
                Err(poisoned) => {
                    guard = poisoned.into_inner().0;
                    return collect_events_since(&guard.events, since_seq, session_filter);
                }
            }
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, StoreState> {
        match self.inner.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

fn collect_events_since(
    events: &[LensEventEnvelope],
    since_seq: u64,
    session_filter: Option<&str>,
) -> Vec<LensEventEnvelope> {
    let start_idx = events.partition_point(|e| e.sequence <= since_seq);
    events[start_idx..]
        .iter()
        .filter(|e| session_filter.is_none_or(|sid| e.session_id == sid))
        .cloned()
        .collect()
}

fn append_and_apply(
    state: &mut StoreState,
    session_id: String,
    timestamp_ms: u64,
    event: LensEvent,
) -> Result<LensEventEnvelope, HubError> {
    let sequence = state.next_sequence;
    let envelope = LensEventEnvelope::new(sequence, session_id, timestamp_ms, event);

    let line = serde_json::to_string(&envelope)?;
    state.store_file.write_all(line.as_bytes())?;
    state.store_file.write_all(b"\n")?;
    state.store_file.flush()?;

    state.next_sequence = sequence + 1;
    apply_event_to_maps(
        &mut state.sessions,
        &mut state.selected_targets,
        &mut state.picker_modes,
        &mut state.annotations,
        &envelope,
    );
    state.events.push(envelope.clone());
    Ok(envelope)
}

fn apply_event_to_maps(
    sessions: &mut BTreeMap<String, Session>,
    selected_targets: &mut BTreeMap<String, Option<TargetDescriptor>>,
    picker_modes: &mut BTreeMap<String, bool>,
    annotations: &mut BTreeMap<String, Annotation>,
    envelope: &LensEventEnvelope,
) {
    match &envelope.event {
        LensEvent::SessionCreated(session) => {
            sessions.insert(session.id.clone(), session.clone());
            selected_targets.entry(session.id.clone()).or_insert(None);
            picker_modes.entry(session.id.clone()).or_insert(false);
        }
        LensEvent::SessionUpdated(session) => {
            sessions.insert(session.id.clone(), session.clone());
        }
        LensEvent::PickerModeChanged { enabled } => {
            picker_modes.insert(envelope.session_id.clone(), *enabled);
            if let Some(session) = sessions.get_mut(&envelope.session_id) {
                session.updated_at_ms = envelope.timestamp_ms;
            }
        }
        LensEvent::TargetSelected { target } => {
            selected_targets.insert(envelope.session_id.clone(), target.clone());
            if let Some(session) = sessions.get_mut(&envelope.session_id) {
                session.updated_at_ms = envelope.timestamp_ms;
            }
        }
        LensEvent::AnnotationCreated(annotation) => {
            annotations.insert(annotation.id.clone(), annotation.clone());
            if let Some(session) = sessions.get_mut(&annotation.session_id) {
                session.updated_at_ms = envelope.timestamp_ms;
            }
        }
        LensEvent::AnnotationUpdated(annotation) => {
            annotations.insert(annotation.id.clone(), annotation.clone());
            if let Some(session) = sessions.get_mut(&annotation.session_id) {
                session.updated_at_ms = envelope.timestamp_ms;
            }
        }
        LensEvent::AnnotationDeleted { annotation_id } => {
            if let Some(removed) = annotations.remove(annotation_id)
                && let Some(session) = sessions.get_mut(&removed.session_id)
            {
                session.updated_at_ms = envelope.timestamp_ms;
            }
        }
        LensEvent::ThreadMessageAdded {
            annotation_id,
            message,
        } => {
            if let Some(annotation) = annotations.get_mut(annotation_id) {
                annotation.thread.push(message.clone());
                annotation.updated_at_ms = envelope.timestamp_ms;
                if let Some(session) = sessions.get_mut(&annotation.session_id) {
                    session.updated_at_ms = envelope.timestamp_ms;
                }
            }
        }
    }
}
