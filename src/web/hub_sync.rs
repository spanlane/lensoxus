use std::collections::VecDeque;

use lenscore::{Annotation, LensEventEnvelope};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use lenscore::{
    AnnotationIntent, AnnotationSeverity, AnnotationStatus, MessageRole, Session, SurfaceKind,
    TargetDescriptor, ThreadMessage,
};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use serde::{Deserialize, Serialize};

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen::closure::Closure;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen::{JsCast, JsValue};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen_futures::{JsFuture, spawn_local};

/// Maximum number of unsent annotations retained in the browser offline FIFO queue.
pub const WEB_MAX_QUEUED_ANNOTATIONS: usize = 256;

/// Initial reconnect backoff delay in milliseconds on connection/SSE error.
pub const WEB_INITIAL_BACKOFF_MS: u32 = 500;

/// Maximum capped reconnect backoff delay in milliseconds.
pub const WEB_MAX_BACKOFF_MS: u32 = 8_000;

/// Raw browser discovery inputs gathered across the 4 configuration tiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HubDiscoveryInputs {
    /// Tier 1: `LensHostConfig.hub_url` / `hub_token`.
    pub config_url: Option<String>,
    pub config_token: Option<String>,
    /// Tier 2: URL query params (`?lens_hub_url`/`?hub_url` and `?lens_hub_token`/`?hub_token`).
    pub query_url: Option<String>,
    pub query_token: Option<String>,
    /// Tier 3: `window.__LENS_HUB__` (`{ url, token }`).
    pub global_url: Option<String>,
    pub global_token: Option<String>,
    /// Tier 4: `localStorage` (`lens.hub_url`, `lens.hub_token`).
    pub storage_url: Option<String>,
    pub storage_token: Option<String>,
}

/// Resolved Hub HTTP+SSE endpoint ready for browser network requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHubEndpoint {
    pub base_url: String,
    pub token: String,
}

#[inline]
fn non_empty_trimmed(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

/// Resolves browser Hub discovery inputs using strict 4-tier precedence:
///
/// 1. `LensHostConfig.hub_url` / `hub_token`
/// 2. URL query params (`?lens_hub_url` / `?hub_url` & `?lens_hub_token` / `?hub_token`)
/// 3. `window.__LENS_HUB__` (`{ url, token }`)
/// 4. `localStorage` (`lens.hub_url`, `lens.hub_token`)
/// 5. `None` (clean offline mode when no tier supplies a non-empty URL)
pub fn resolve_hub_discovery_inputs(inputs: &HubDiscoveryInputs) -> Option<ResolvedHubEndpoint> {
    let raw_url = non_empty_trimmed(inputs.config_url.as_deref())
        .or_else(|| non_empty_trimmed(inputs.query_url.as_deref()))
        .or_else(|| non_empty_trimmed(inputs.global_url.as_deref()))
        .or_else(|| non_empty_trimmed(inputs.storage_url.as_deref()))?;

    let base_url = raw_url.trim_end_matches('/').to_string();
    if base_url.is_empty() {
        return None;
    }

    let token = non_empty_trimmed(inputs.config_token.as_deref())
        .or_else(|| non_empty_trimmed(inputs.query_token.as_deref()))
        .or_else(|| non_empty_trimmed(inputs.global_token.as_deref()))
        .or_else(|| non_empty_trimmed(inputs.storage_token.as_deref()))
        .unwrap_or("")
        .to_string();

    Some(ResolvedHubEndpoint { base_url, token })
}

/// Computes the next capped exponential reconnect backoff delay in milliseconds
/// (`500 -> 1000 -> 2000 -> 4000 -> 8000`).
pub fn next_reconnect_backoff_ms(current_ms: u32) -> u32 {
    if current_ms == 0 {
        WEB_INITIAL_BACKOFF_MS
    } else {
        current_ms.saturating_mul(2).min(WEB_MAX_BACKOFF_MS)
    }
}

/// Percent-encodes a URL path segment or query parameter value (RFC 3986 unreserved set).
pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Builds the authenticated `EventSource` SSE URL:
/// `{base_url}/events?since={last_seen_seq}&sessionId={sid}&token={tok}`.
pub fn build_sse_events_url(
    base_url: &str,
    last_seen_seq: u64,
    session_id: &str,
    token: &str,
) -> String {
    let base = base_url.trim_end_matches('/');
    let mut url = format!(
        "{base}/events?since={last_seen_seq}&sessionId={}",
        percent_encode_component(session_id)
    );
    if !token.is_empty() {
        url.push_str("&token=");
        url.push_str(&percent_encode_component(token));
    }
    url
}

/// Pushes `annotation` into a bounded FIFO offline queue (`cap = WEB_MAX_QUEUED_ANNOTATIONS`),
/// evicting the oldest entry if the queue is full.
pub fn push_bounded_offline_annotation(queue: &mut VecDeque<Annotation>, annotation: Annotation) {
    if queue.len() >= WEB_MAX_QUEUED_ANNOTATIONS {
        queue.pop_front();
    }
    queue.push_back(annotation);
}

/// Inbound notifications delivered from [`WebHubSyncClient`] to `<LensHost>`.
#[derive(Debug, Clone, PartialEq)]
pub enum WebHubInboundEvent {
    ConnectionState {
        online: bool,
        session_id: Option<String>,
        queued_count: usize,
    },
    AnnotationIdRebound {
        local_id: String,
        server_id: String,
    },
    RemoteEvent(Box<LensEventEnvelope>),
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    title: String,
    surface_kind: SurfaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_pid: Option<u32>,
    url_or_window: String,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSelectionPayload {
    #[serde(default)]
    target: Option<TargetDescriptor>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPickerPayload {
    enabled: bool,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAnnotationPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    target: TargetDescriptor,
    #[serde(default)]
    pin_offset: [f32; 2],
    comment: String,
    intent: AnnotationIntent,
    severity: AnnotationSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screenshot_path: Option<String>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAnnotationPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<AnnotationStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intent: Option<AnnotationIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    severity: Option<AnnotationSeverity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resolved_by: Option<MessageRole>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddThreadMessagePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    role: MessageRole,
    content: String,
}

// ============================================================================
// Browser WebHubSyncClient (`wasm32` + `web-dom`)
// ============================================================================

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct ActiveEventSource {
    es: web_sys::EventSource,
    on_lens: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_open: Closure<dyn FnMut(web_sys::Event)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl ActiveEventSource {
    fn close_and_detach(self) {
        let _ = self
            .es
            .remove_event_listener_with_callback("lens", self.on_lens.as_ref().unchecked_ref());
        self.es.set_onmessage(None);
        self.es.set_onopen(None);
        self.es.set_onerror(None);
        self.es.close();
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct PendingTimer {
    handle: i32,
    _closure: Closure<dyn FnMut()>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl PendingTimer {
    fn cancel(self) {
        if let Some(win) = web_sys::window() {
            win.clear_timeout_with_handle(self.handle);
        }
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct WebHubInner {
    endpoint: Option<ResolvedHubEndpoint>,
    surface_id: String,
    disposed: bool,
    online: bool,
    connecting: bool,
    flushing: bool,
    session_id: Option<String>,
    last_seen_seq: u64,
    backoff_ms: u32,
    outbound_annotations: VecDeque<Annotation>,
    pending_selection: Option<Option<TargetDescriptor>>,
    pending_picker: Option<bool>,
    local_to_server_ids: HashMap<String, String>,
    event_source: Option<ActiveEventSource>,
    reconnect_timer: Option<PendingTimer>,
    on_inbound: Rc<dyn Fn(WebHubInboundEvent)>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Debug)]
enum FetchError {
    Status(u16),
    Transport,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn read_browser_discovery_inputs(
    config_url: Option<String>,
    config_token: Option<String>,
) -> HubDiscoveryInputs {
    let mut inputs = HubDiscoveryInputs {
        config_url,
        config_token,
        ..Default::default()
    };

    let Some(win) = web_sys::window() else {
        return inputs;
    };

    // Tier 2: URL query params (`?lens_hub_url`/`?hub_url` & `?lens_hub_token`/`?hub_token`).
    if let Ok(search) = win.location().search()
        && !search.is_empty()
        && let Ok(params) = web_sys::UrlSearchParams::new_with_str(&search)
    {
        inputs.query_url = params
            .get("lens_hub_url")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| params.get("hub_url").filter(|s| !s.trim().is_empty()));
        inputs.query_token = params
            .get("lens_hub_token")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| params.get("hub_token").filter(|s| !s.trim().is_empty()));
    }

    // Tier 3: `window.__LENS_HUB__` (`{ url, token }`).
    if let Ok(global_val) = js_sys::Reflect::get(win.as_ref(), &JsValue::from_str("__LENS_HUB__"))
        && global_val.is_object()
        && !global_val.is_null()
    {
        if let Ok(url_val) = js_sys::Reflect::get(&global_val, &JsValue::from_str("url")) {
            inputs.global_url = url_val.as_string();
        }
        if let Ok(tok_val) = js_sys::Reflect::get(&global_val, &JsValue::from_str("token")) {
            inputs.global_token = tok_val.as_string();
        }
    }

    // Tier 4: `localStorage` (`lens.hub_url`, `lens.hub_token`).
    if let Ok(Some(storage)) = win.local_storage() {
        inputs.storage_url = storage.get_item("lens.hub_url").ok().flatten();
        inputs.storage_token = storage.get_item("lens.hub_token").ok().flatten();
    }

    inputs
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
async fn fetch_json_request<B: Serialize, R: serde::de::DeserializeOwned>(
    endpoint: &ResolvedHubEndpoint,
    method: &str,
    path: &str,
    body: Option<&B>,
) -> Result<R, FetchError> {
    let win = web_sys::window().ok_or(FetchError::Transport)?;
    let headers = web_sys::Headers::new().map_err(|_| FetchError::Transport)?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|_| FetchError::Transport)?;
    if !endpoint.token.is_empty() {
        headers
            .set("X-Lens-Token", &endpoint.token)
            .map_err(|_| FetchError::Transport)?;
    }

    let init = web_sys::RequestInit::new();
    init.set_method(method);
    init.set_headers(headers.as_ref());
    init.set_mode(web_sys::RequestMode::Cors);

    if let Some(payload) = body {
        let json = serde_json::to_string(payload).map_err(|_| FetchError::Transport)?;
        init.set_body(&JsValue::from_str(&json));
    }

    let url = format!("{}{path}", endpoint.base_url);
    let request = web_sys::Request::new_with_str_and_init(&url, &init)
        .map_err(|_| FetchError::Transport)?;
    let resp_val = JsFuture::from(win.fetch_with_request(&request))
        .await
        .map_err(|_| FetchError::Transport)?;
    let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| FetchError::Transport)?;
    if !resp.ok() {
        return Err(FetchError::Status(resp.status()));
    }
    let text_promise = resp.text().map_err(|_| FetchError::Transport)?;
    let text_val = JsFuture::from(text_promise)
        .await
        .map_err(|_| FetchError::Transport)?;
    let text = text_val.as_string().ok_or(FetchError::Transport)?;
    serde_json::from_str::<R>(&text).map_err(|_| FetchError::Transport)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn emit_connection_state(inner: &Rc<RefCell<WebHubInner>>) {
    let (cb, event) = {
        let state = inner.borrow();
        if state.disposed {
            return;
        }
        (
            Rc::clone(&state.on_inbound),
            WebHubInboundEvent::ConnectionState {
                online: state.online,
                session_id: state.session_id.clone(),
                queued_count: state.outbound_annotations.len(),
            },
        )
    };
    cb(event);
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn schedule_reconnect(inner: &Rc<RefCell<WebHubInner>>) {
    let delay_ms = {
        let mut state = inner.borrow_mut();
        if state.disposed || state.endpoint.is_none() || state.reconnect_timer.is_some() {
            return;
        }
        let delay = state.backoff_ms;
        state.backoff_ms = next_reconnect_backoff_ms(delay);
        delay
    };

    let Some(win) = web_sys::window() else {
        return;
    };

    let inner_cb = Rc::clone(inner);
    let closure = Closure::wrap(Box::new(move || {
        {
            let mut state = inner_cb.borrow_mut();
            state.reconnect_timer = None;
            if state.disposed {
                return;
            }
        }
        connect_session_and_sse(&inner_cb);
    }) as Box<dyn FnMut()>);

    if let Ok(handle) = win.set_timeout_with_callback_and_timeout_and_arguments_0(
        closure.as_ref().unchecked_ref(),
        delay_ms as i32,
    ) {
        let mut state = inner.borrow_mut();
        if state.disposed {
            win.clear_timeout_with_handle(handle);
            return;
        }
        state.reconnect_timer = Some(PendingTimer {
            handle,
            _closure: closure,
        });
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn handle_sse_message(inner: &Rc<RefCell<WebHubInner>>, evt: web_sys::MessageEvent) {
    let Some(raw) = evt.data().as_string() else {
        return;
    };
    let Ok(envelope) = serde_json::from_str::<LensEventEnvelope>(&raw) else {
        return;
    };

    let cb = {
        let mut state = inner.borrow_mut();
        if state.disposed {
            return;
        }
        if envelope.sequence <= state.last_seen_seq {
            return;
        }
        state.last_seen_seq = envelope.sequence;
        Rc::clone(&state.on_inbound)
    };
    cb(WebHubInboundEvent::RemoteEvent(Box::new(envelope)));
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn open_event_source(inner: &Rc<RefCell<WebHubInner>>) {
    let (url, old_es) = {
        let mut state = inner.borrow_mut();
        if state.disposed {
            return;
        }
        let Some(ref endpoint) = state.endpoint else {
            return;
        };
        let Some(ref session_id) = state.session_id else {
            return;
        };
        let url = build_sse_events_url(
            &endpoint.base_url,
            state.last_seen_seq,
            session_id,
            &endpoint.token,
        );
        (url, state.event_source.take())
    };

    if let Some(old) = old_es {
        old.close_and_detach();
    }

    let Ok(es) = web_sys::EventSource::new(&url) else {
        schedule_reconnect(inner);
        return;
    };

    let inner_lens = Rc::clone(inner);
    let on_lens = Closure::wrap(Box::new(move |evt: web_sys::MessageEvent| {
        handle_sse_message(&inner_lens, evt);
    }) as Box<dyn FnMut(web_sys::MessageEvent)>);

    let inner_msg = Rc::clone(inner);
    let on_message = Closure::wrap(Box::new(move |evt: web_sys::MessageEvent| {
        handle_sse_message(&inner_msg, evt);
    }) as Box<dyn FnMut(web_sys::MessageEvent)>);

    let inner_open = Rc::clone(inner);
    let on_open = Closure::wrap(Box::new(move |_evt: web_sys::Event| {
        {
            let mut state = inner_open.borrow_mut();
            if state.disposed {
                return;
            }
            state.online = true;
            state.backoff_ms = WEB_INITIAL_BACKOFF_MS;
        }
        emit_connection_state(&inner_open);
        trigger_flush(&inner_open);
    }) as Box<dyn FnMut(web_sys::Event)>);

    let inner_err = Rc::clone(inner);
    let on_error = Closure::wrap(Box::new(move |_evt: web_sys::Event| {
        let old = {
            let mut state = inner_err.borrow_mut();
            if state.disposed {
                return;
            }
            state.online = false;
            state.event_source.take()
        };
        if let Some(active) = old {
            active.close_and_detach();
        }
        emit_connection_state(&inner_err);
        schedule_reconnect(&inner_err);
    }) as Box<dyn FnMut(web_sys::Event)>);

    let _ = es.add_event_listener_with_callback("lens", on_lens.as_ref().unchecked_ref());
    es.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    es.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    es.set_onerror(Some(on_error.as_ref().unchecked_ref()));

    let mut state = inner.borrow_mut();
    if state.disposed {
        drop(state);
        ActiveEventSource {
            es,
            on_lens,
            _on_message: on_message,
            _on_open: on_open,
            _on_error: on_error,
        }
        .close_and_detach();
        return;
    }
    state.event_source = Some(ActiveEventSource {
        es,
        on_lens,
        _on_message: on_message,
        _on_open: on_open,
        _on_error: on_error,
    });
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn connect_session_and_sse(inner: &Rc<RefCell<WebHubInner>>) {
    let (endpoint, existing_sid, surface_id) = {
        let mut state = inner.borrow_mut();
        if state.disposed || state.connecting {
            return;
        }
        let Some(endpoint) = state.endpoint.clone() else {
            return;
        };
        state.connecting = true;
        (endpoint, state.session_id.clone(), state.surface_id.clone())
    };

    let inner_async = Rc::clone(inner);
    spawn_local(async move {
        let page_url = web_sys::window()
            .and_then(|w| w.location().href().ok())
            .unwrap_or_else(|| format!("web://{surface_id}"));

        let session_result: Result<String, FetchError> = if let Some(ref sid) = existing_sid {
            let path = format!("/sessions/{}", percent_encode_component(sid));
            match fetch_json_request::<(), serde_json::Value>(&endpoint, "GET", &path, None).await {
                Ok(_) => Ok(sid.clone()),
                Err(FetchError::Status(404)) => {
                    let payload = CreateSessionPayload {
                        id: None,
                        title: surface_id.clone(),
                        surface_kind: SurfaceKind::WebDom,
                        host_pid: None,
                        url_or_window: page_url.clone(),
                    };
                    fetch_json_request::<_, Session>(&endpoint, "POST", "/sessions", Some(&payload))
                        .await
                        .map(|s| s.id)
                }
                Err(err) => Err(err),
            }
        } else {
            let payload = CreateSessionPayload {
                id: None,
                title: surface_id.clone(),
                surface_kind: SurfaceKind::WebDom,
                host_pid: None,
                url_or_window: page_url,
            };
            fetch_json_request::<_, Session>(&endpoint, "POST", "/sessions", Some(&payload))
                .await
                .map(|s| s.id)
        };

        match session_result {
            Ok(sid) => {
                let mut reset_seq = false;
                {
                    let mut state = inner_async.borrow_mut();
                    state.connecting = false;
                    if state.disposed {
                        return;
                    }
                    if state.session_id.as_deref() != Some(sid.as_str()) {
                        reset_seq = true;
                    }
                    state.session_id = Some(sid);
                    if reset_seq {
                        state.last_seen_seq = 0;
                    }
                    state.online = true;
                    state.backoff_ms = WEB_INITIAL_BACKOFF_MS;
                }
                emit_connection_state(&inner_async);
                open_event_source(&inner_async);
                trigger_flush(&inner_async);
            }
            Err(_) => {
                {
                    let mut state = inner_async.borrow_mut();
                    state.connecting = false;
                    state.online = false;
                    if state.disposed {
                        return;
                    }
                }
                emit_connection_state(&inner_async);
                schedule_reconnect(&inner_async);
            }
        }
    });
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn trigger_flush(inner: &Rc<RefCell<WebHubInner>>) {
    let should_start = {
        let mut state = inner.borrow_mut();
        let has_work = !state.outbound_annotations.is_empty()
            || state.pending_selection.is_some()
            || state.pending_picker.is_some();
        if state.disposed || !state.online || state.flushing || state.session_id.is_none() || !has_work {
            false
        } else {
            state.flushing = true;
            true
        }
    };

    if !should_start {
        return;
    }

    let inner_async = Rc::clone(inner);
    spawn_local(async move {
        loop {
            let (endpoint, session_id) = {
                let state = inner_async.borrow();
                if state.disposed || !state.online {
                    break;
                }
                let (Some(ep), Some(sid)) = (state.endpoint.clone(), state.session_id.clone())
                else {
                    break;
                };
                (ep, sid)
            };

            // 1. Flush queued annotations in strict FIFO order.
            let next_ann = {
                let state = inner_async.borrow();
                state.outbound_annotations.front().cloned()
            };
            if let Some(ann) = next_ann {
                let payload = CreateAnnotationPayload {
                    id: Some(ann.id.clone()),
                    target: ann.target.clone(),
                    pin_offset: ann.pin_offset,
                    comment: ann.comment.clone(),
                    intent: ann.intent,
                    severity: ann.severity,
                    screenshot_path: ann.screenshot_path.clone(),
                };
                let path = format!("/sessions/{}/annotations", percent_encode_component(&session_id));
                match fetch_json_request::<_, Annotation>(&endpoint, "POST", &path, Some(&payload))
                    .await
                {
                    Ok(created) => {
                        let rebound = {
                            let mut state = inner_async.borrow_mut();
                            state.outbound_annotations.pop_front();
                            state
                                .local_to_server_ids
                                .insert(ann.id.clone(), created.id.clone());
                            if ann.id != created.id {
                                Some((
                                    Rc::clone(&state.on_inbound),
                                    ann.id.clone(),
                                    created.id.clone(),
                                ))
                            } else {
                                None
                            }
                        };
                        if let Some((cb, local_id, server_id)) = rebound {
                            cb(WebHubInboundEvent::AnnotationIdRebound {
                                local_id,
                                server_id,
                            });
                        }
                        emit_connection_state(&inner_async);
                        continue;
                    }
                    Err(FetchError::Status(400 | 409)) => {
                        {
                            let mut state = inner_async.borrow_mut();
                            state.outbound_annotations.pop_front();
                        }
                        emit_connection_state(&inner_async);
                        continue;
                    }
                    Err(_) => {
                        let old_es = {
                            let mut state = inner_async.borrow_mut();
                            state.online = false;
                            state.event_source.take()
                        };
                        if let Some(es) = old_es {
                            es.close_and_detach();
                        }
                        emit_connection_state(&inner_async);
                        schedule_reconnect(&inner_async);
                        break;
                    }
                }
            }

            // 2. Flush latest pending selection.
            let next_selection = {
                let mut state = inner_async.borrow_mut();
                state.pending_selection.take()
            };
            if let Some(target) = next_selection {
                let payload = SetSelectionPayload { target };
                let path = format!("/sessions/{}/selection", percent_encode_component(&session_id));
                if fetch_json_request::<_, serde_json::Value>(
                    &endpoint,
                    "POST",
                    &path,
                    Some(&payload),
                )
                .await
                .is_err()
                {
                    let old_es = {
                        let mut state = inner_async.borrow_mut();
                        state.online = false;
                        state.event_source.take()
                    };
                    if let Some(es) = old_es {
                        es.close_and_detach();
                    }
                    emit_connection_state(&inner_async);
                    schedule_reconnect(&inner_async);
                    break;
                }
                continue;
            }

            // 3. Flush latest pending picker toggle.
            let next_picker = {
                let mut state = inner_async.borrow_mut();
                state.pending_picker.take()
            };
            if let Some(enabled) = next_picker {
                let payload = SetPickerPayload { enabled };
                let path = format!("/sessions/{}/picker", percent_encode_component(&session_id));
                if fetch_json_request::<_, serde_json::Value>(
                    &endpoint,
                    "POST",
                    &path,
                    Some(&payload),
                )
                .await
                .is_err()
                {
                    let old_es = {
                        let mut state = inner_async.borrow_mut();
                        state.online = false;
                        state.event_source.take()
                    };
                    if let Some(es) = old_es {
                        es.close_and_detach();
                    }
                    emit_connection_state(&inner_async);
                    schedule_reconnect(&inner_async);
                    break;
                }
                continue;
            }

            break;
        }

        let mut state = inner_async.borrow_mut();
        state.flushing = false;
    });
}

/// Non-blocking browser HTTP + SSE client speaking the `lens-hub` protocol over CORS `fetch`
/// and `EventSource`.
///
/// Automatically resolves discovery via 4-tier precedence (`LensHostConfig` -> URL query ->
/// `window.__LENS_HUB__` -> `localStorage` -> clean offline mode), queues annotations up to
/// [`WEB_MAX_QUEUED_ANNOTATIONS`] while offline, tracks `last_seen_seq`, reconnects with
/// capped exponential backoff, and detaches listeners/timers cleanly on [`Drop`].
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub struct WebHubSyncClient {
    inner: Rc<RefCell<WebHubInner>>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl WebHubSyncClient {
    /// Starts the browser Hub sync client (or stays cleanly offline if no endpoint is discovered).
    pub fn start(
        config_url: Option<String>,
        config_token: Option<String>,
        surface_id: String,
        on_inbound: Rc<dyn Fn(WebHubInboundEvent)>,
    ) -> Self {
        let inputs = read_browser_discovery_inputs(config_url, config_token);
        let endpoint = resolve_hub_discovery_inputs(&inputs);
        let has_endpoint = endpoint.is_some();

        let inner = Rc::new(RefCell::new(WebHubInner {
            endpoint,
            surface_id,
            disposed: false,
            online: false,
            connecting: false,
            flushing: false,
            session_id: None,
            last_seen_seq: 0,
            backoff_ms: WEB_INITIAL_BACKOFF_MS,
            outbound_annotations: VecDeque::new(),
            pending_selection: None,
            pending_picker: None,
            local_to_server_ids: HashMap::new(),
            event_source: None,
            reconnect_timer: None,
            on_inbound,
        }));

        if has_endpoint {
            connect_session_and_sse(&inner);
        }

        Self { inner }
    }

    /// Returns `true` if a Hub endpoint was discovered across any of the 4 tiers.
    pub fn is_configured(&self) -> bool {
        self.inner.borrow().endpoint.is_some()
    }

    /// Publishes the currently selected target (`POST /sessions/{id}/selection`).
    pub fn publish_selection(&self, target: Option<TargetDescriptor>) {
        {
            let mut state = self.inner.borrow_mut();
            if state.disposed || state.endpoint.is_none() {
                return;
            }
            state.pending_selection = Some(target);
        }
        trigger_flush(&self.inner);
    }

    /// Publishes picker mode changes (`POST /sessions/{id}/picker`).
    pub fn set_picker_mode(&self, enabled: bool) {
        {
            let mut state = self.inner.borrow_mut();
            if state.disposed || state.endpoint.is_none() {
                return;
            }
            state.pending_picker = Some(enabled);
        }
        trigger_flush(&self.inner);
    }

    /// Enqueues a newly submitted annotation into the bounded 256-item FIFO queue and flushes
    /// via `POST /sessions/{id}/annotations` once online.
    pub fn enqueue_annotation(&self, annotation: Annotation) {
        {
            let mut state = self.inner.borrow_mut();
            if state.disposed {
                return;
            }
            push_bounded_offline_annotation(&mut state.outbound_annotations, annotation);
        }
        emit_connection_state(&self.inner);
        trigger_flush(&self.inner);
    }

    /// Sends a thread reply for `annotation_id` (`POST /annotations/{id}/thread`).
    pub fn reply_annotation(&self, annotation_id: String, role: MessageRole, content: String) {
        let (endpoint, resolved_id) = {
            let state = self.inner.borrow();
            if state.disposed {
                return;
            }
            let Some(ep) = state.endpoint.clone() else {
                return;
            };
            let id = state
                .local_to_server_ids
                .get(&annotation_id)
                .cloned()
                .unwrap_or(annotation_id);
            (ep, id)
        };

        let payload = AddThreadMessagePayload {
            id: None,
            role,
            content,
        };
        let path = format!("/annotations/{}/thread", percent_encode_component(&resolved_id));
        spawn_local(async move {
            let _ =
                fetch_json_request::<_, ThreadMessage>(&endpoint, "POST", &path, Some(&payload))
                    .await;
        });
    }

    /// Updates an existing annotation (`PATCH /annotations/{id}`).
    pub fn update_annotation(
        &self,
        annotation_id: String,
        status: Option<AnnotationStatus>,
        comment: Option<String>,
        intent: Option<AnnotationIntent>,
        severity: Option<AnnotationSeverity>,
        resolved_by: Option<MessageRole>,
    ) {
        let (endpoint, resolved_id) = {
            let state = self.inner.borrow();
            if state.disposed {
                return;
            }
            let Some(ep) = state.endpoint.clone() else {
                return;
            };
            let id = state
                .local_to_server_ids
                .get(&annotation_id)
                .cloned()
                .unwrap_or(annotation_id);
            (ep, id)
        };

        let payload = UpdateAnnotationPayload {
            status,
            comment,
            intent,
            severity,
            resolved_by,
        };
        let path = format!("/annotations/{}", percent_encode_component(&resolved_id));
        spawn_local(async move {
            let _ =
                fetch_json_request::<_, Annotation>(&endpoint, "PATCH", &path, Some(&payload))
                    .await;
        });
    }

    /// Detaches `EventSource` listeners, closes the SSE stream, and cancels any reconnect timer.
    pub fn shutdown(&self) {
        let (old_es, old_timer) = {
            let mut state = self.inner.borrow_mut();
            state.disposed = true;
            state.online = false;
            (state.event_source.take(), state.reconnect_timer.take())
        };
        if let Some(es) = old_es {
            es.close_and_detach();
        }
        if let Some(timer) = old_timer {
            timer.cancel();
        }
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl Drop for WebHubSyncClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lenscore::{
        AnnotationIntent, AnnotationSeverity, AnnotationStatus, BorderRadii, Rect, SurfaceKind,
        TargetDescriptor,
    };

    use super::*;

    fn sample_annotation(id: &str) -> Annotation {
        Annotation {
            id: id.to_string(),
            session_id: "sess-1".to_string(),
            target: TargetDescriptor {
                surface_id: "web-main".to_string(),
                surface_kind: SurfaceKind::WebDom,
                node_id: 1,
                dom_id: Some("btn".to_string()),
                tag: "button".to_string(),
                role: None,
                classes: Vec::new(),
                text_preview: None,
                selector: Some("#btn".to_string()),
                ancestor_path: Vec::new(),
                bounds: Rect::new(0.0, 0.0, 80.0, 30.0),
                border_radii: BorderRadii::ZERO,
                inlay_slot_id: None,
                source_location: None,
                metadata: BTreeMap::new(),
            },
            pin_offset: [0.5, 0.5],
            comment: "note".to_string(),
            intent: AnnotationIntent::Fix,
            severity: AnnotationSeverity::Important,
            status: AnnotationStatus::Pending,
            thread: Vec::new(),
            screenshot_path: None,
            created_at_ms: 1,
            updated_at_ms: 1,
            resolved_by: None,
        }
    }

    #[test]
    fn discovery_follows_strict_4_tier_precedence_and_offline_fallback() {
        // Tier 5: empty -> clean offline mode (None)
        assert_eq!(
            resolve_hub_discovery_inputs(&HubDiscoveryInputs::default()),
            None
        );

        // Tier 4: localStorage only
        let mut inputs = HubDiscoveryInputs {
            storage_url: Some("http://127.0.0.1:4004/".to_string()),
            storage_token: Some("tok-storage".to_string()),
            ..Default::default()
        };
        assert_eq!(
            resolve_hub_discovery_inputs(&inputs),
            Some(ResolvedHubEndpoint {
                base_url: "http://127.0.0.1:4004".to_string(),
                token: "tok-storage".to_string(),
            })
        );

        // Tier 3 overrides Tier 4
        inputs.global_url = Some("http://127.0.0.1:4003".to_string());
        inputs.global_token = Some("tok-global".to_string());
        assert_eq!(
            resolve_hub_discovery_inputs(&inputs),
            Some(ResolvedHubEndpoint {
                base_url: "http://127.0.0.1:4003".to_string(),
                token: "tok-global".to_string(),
            })
        );

        // Tier 2 overrides Tier 3 & 4
        inputs.query_url = Some("http://127.0.0.1:4002/".to_string());
        inputs.query_token = Some("tok-query".to_string());
        assert_eq!(
            resolve_hub_discovery_inputs(&inputs),
            Some(ResolvedHubEndpoint {
                base_url: "http://127.0.0.1:4002".to_string(),
                token: "tok-query".to_string(),
            })
        );

        // Tier 1 overrides Tiers 2, 3, 4
        inputs.config_url = Some(" http://127.0.0.1:4001/ ".to_string());
        inputs.config_token = Some(" tok-config ".to_string());
        assert_eq!(
            resolve_hub_discovery_inputs(&inputs),
            Some(ResolvedHubEndpoint {
                base_url: "http://127.0.0.1:4001".to_string(),
                token: "tok-config".to_string(),
            })
        );

        // Blank whitespace strings in higher tiers fall through cleanly
        inputs.config_url = Some("   ".to_string());
        inputs.config_token = Some("   ".to_string());
        assert_eq!(
            resolve_hub_discovery_inputs(&inputs),
            Some(ResolvedHubEndpoint {
                base_url: "http://127.0.0.1:4002".to_string(),
                token: "tok-query".to_string(),
            })
        );
    }

    #[test]
    fn sse_url_backoff_and_bounded_fifo_queue_behave_deterministically() {
        assert_eq!(
            build_sse_events_url("http://127.0.0.1:4748/", 42, "sess a/b", "tok+1"),
            "http://127.0.0.1:4748/events?since=42&sessionId=sess%20a%2Fb&token=tok%2B1"
        );
        assert_eq!(
            build_sse_events_url("http://127.0.0.1:4748", 0, "s1", ""),
            "http://127.0.0.1:4748/events?since=0&sessionId=s1"
        );

        assert_eq!(next_reconnect_backoff_ms(0), 500);
        assert_eq!(next_reconnect_backoff_ms(500), 1_000);
        assert_eq!(next_reconnect_backoff_ms(1_000), 2_000);
        assert_eq!(next_reconnect_backoff_ms(2_000), 4_000);
        assert_eq!(next_reconnect_backoff_ms(4_000), 8_000);
        assert_eq!(next_reconnect_backoff_ms(8_000), 8_000);

        let mut queue = VecDeque::new();
        for i in 0..(WEB_MAX_QUEUED_ANNOTATIONS + 5) {
            push_bounded_offline_annotation(&mut queue, sample_annotation(&format!("ann-{i}")));
        }
        assert_eq!(queue.len(), WEB_MAX_QUEUED_ANNOTATIONS);
        assert_eq!(queue.front().unwrap().id, "ann-5");
        assert_eq!(
            queue.back().unwrap().id,
            format!("ann-{}", WEB_MAX_QUEUED_ANNOTATIONS + 4)
        );
    }
}
