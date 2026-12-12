use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lenscore::PROTOCOL_VERSION;
use serde::Serialize;

use crate::discovery::{
    DEFAULT_HUB_PORT, HubDescriptor, STORE_FILE, ensure_hub_dir, generate_token,
    remove_descriptor_if_matching, resolve_hub_dir, write_descriptor,
};
use crate::error::HubError;
use crate::store::HubStore;
use crate::types::{
    AddThreadMessageRequest, CreateAnnotationRequest, CreateSessionRequest, ErrorResponse,
    SetPickerRequest, SetSelectionRequest, UpdateAnnotationRequest, WatchResponse,
};

const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_WATCH_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_WATCH_TIMEOUT_MS: u64 = 30_000;

/// Runtime configuration for [`HubServer`].
#[derive(Debug, Clone)]
pub struct HubConfig {
    /// Loopback bind address (must be `127.0.0.1`).
    pub host: String,
    /// TCP port to bind (`0` requests an ephemeral OS-assigned port).
    pub port: u16,
    /// Optional Hub state directory override (defaults to `LENS_HUB_DIR` or `<temp>/lens-hub`).
    pub dir: Option<PathBuf>,
    /// Optional fixed bearer token (randomly generated if `None`).
    pub token: Option<String>,
    /// SSE `: keepalive` comment interval when idle.
    pub keepalive_interval: Duration,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: DEFAULT_HUB_PORT,
            dir: None,
            token: None,
            keepalive_interval: Duration::from_secs(15),
        }
    }
}

impl HubConfig {
    /// Convenience constructor for an isolated ephemeral test Hub on `127.0.0.1:0`.
    pub fn ephemeral(dir: PathBuf) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 0,
            dir: Some(dir),
            token: None,
            keepalive_interval: Duration::from_secs(5),
        }
    }
}

struct ServerShared {
    store: HubStore,
    token: String,
    keepalive_interval: Duration,
    shutdown: AtomicBool,
}

/// Running loopback HTTP/1.1 + SSE `lens-hub` server handle.
///
/// Automatically performs a clean non-blocking shutdown on [`Drop`].
pub struct HubServer {
    addr: SocketAddr,
    hub_dir: PathBuf,
    descriptor: HubDescriptor,
    shared: Arc<ServerShared>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

impl HubServer {
    /// Starts the loopback HTTP/1.1 + SSE server, opens `store.jsonl`, and writes `hub.json`.
    pub fn start(config: HubConfig) -> io::Result<Self> {
        if config.host != "127.0.0.1" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "lens-hub strictly binds loopback 127.0.0.1, refusing host '{}'",
                    config.host
                ),
            ));
        }

        let hub_dir = resolve_hub_dir(config.dir.as_deref());
        ensure_hub_dir(&hub_dir)?;

        let store_path = hub_dir.join(STORE_FILE);
        let store = HubStore::open(&store_path).map_err(io::Error::from)?;

        let listener = TcpListener::bind(("127.0.0.1", config.port))?;
        let addr = listener.local_addr()?;

        let token = match config.token {
            Some(tok) if !tok.is_empty() => tok,
            _ => generate_token(),
        };

        let descriptor = HubDescriptor {
            protocol_version: PROTOCOL_VERSION,
            pid: std::process::id(),
            host: "127.0.0.1".to_string(),
            port: addr.port(),
            token: token.clone(),
            store_path: store_path.to_string_lossy().into_owned(),
            started_at_ms: store.started_at_ms(),
        };

        write_descriptor(&hub_dir, &descriptor).map_err(io::Error::from)?;

        let shared = Arc::new(ServerShared {
            store,
            token,
            keepalive_interval: config.keepalive_interval,
            shutdown: AtomicBool::new(false),
        });

        let accept_shared = Arc::clone(&shared);
        let accept_thread = thread::Builder::new()
            .name(format!("lens-hub-accept-{}", addr.port()))
            .spawn(move || accept_loop(listener, accept_shared))?;

        Ok(Self {
            addr,
            hub_dir,
            descriptor,
            shared,
            accept_thread: Mutex::new(Some(accept_thread)),
        })
    }

    /// Returns the bound loopback socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the active [`HubDescriptor`] written to `hub.json`.
    pub fn descriptor(&self) -> &HubDescriptor {
        &self.descriptor
    }

    /// Returns a handle to the underlying [`HubStore`].
    pub fn store(&self) -> &HubStore {
        &self.shared.store
    }

    /// Cleanly stops the accept loop and wakes all blocked SSE / `/watch` threads.
    ///
    /// Safe to call multiple times; also invoked automatically on [`Drop`].
    pub fn shutdown(&self) {
        let was_running = !self.shared.shutdown.swap(true, Ordering::SeqCst);
        self.shared.store.signal_shutdown();

        if was_running {
            // Wake the blocking `TcpListener::accept` immediately with a loopback poke.
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(150));
            remove_descriptor_if_matching(&self.hub_dir, &self.descriptor.token);
        }

        let handle = match self.accept_thread.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for HubServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<ServerShared>) {
    for incoming in listener.incoming() {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        match incoming {
            Ok(stream) => {
                if shared.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let conn_shared = Arc::clone(&shared);
                let _ = thread::Builder::new()
                    .name("lens-hub-conn".to_string())
                    .spawn(move || handle_connection(stream, conn_shared));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if shared.shutdown.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn handle_connection(mut stream: TcpStream, shared: Arc<ServerShared>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let req = match read_http_request(&stream) {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(err) => {
            let _ = write_error_response(&mut stream, None, &err);
            return;
        }
    };

    let allowed_origin = req
        .headers
        .get("origin")
        .filter(|origin| is_allowed_cors_origin(origin))
        .map(String::as_str);

    // CORS preflight does not require auth.
    if req.method == "OPTIONS" {
        let _ = write_empty_response(&mut stream, 204, "No Content", allowed_origin);
        return;
    }

    let segments: Vec<String> = req
        .path
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let seg_refs: Vec<&str> = segments.iter().map(String::as_str).collect();

    // Unauthenticated health probe.
    if req.method == "GET" && seg_refs.as_slice() == ["health"] {
        let health = shared.store.health();
        let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &health);
        return;
    }

    // All other routes require a valid bearer token via `X-Lens-Token` header or `?token=` query param.
    let provided_token = req
        .headers
        .get("x-lens-token")
        .or_else(|| req.query.get("token"))
        .map(String::as_str);

    let authorized = provided_token
        .map(|tok| constant_time_eq(tok.as_bytes(), shared.token.as_bytes()))
        .unwrap_or(false);

    if !authorized {
        let err = HubError::Unauthorized("missing or invalid X-Lens-Token".to_string());
        let _ = write_error_response(&mut stream, allowed_origin, &err);
        return;
    }

    match (req.method.as_str(), seg_refs.as_slice()) {
        ("POST", ["sessions"]) => match parse_json_body::<CreateSessionRequest>(&req.body) {
            Ok(body) => match shared.store.create_session(body) {
                Ok(session) => {
                    let _ =
                        write_json_response(&mut stream, 201, "Created", allowed_origin, &session);
                }
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            },
            Err(err) => {
                let _ = write_error_response(&mut stream, allowed_origin, &err);
            }
        },
        ("GET", ["sessions"]) => {
            let sessions = shared.store.list_sessions();
            let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &sessions);
        }
        ("GET", ["sessions", id]) => match shared.store.get_session_detail(id) {
            Ok(detail) => {
                let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &detail);
            }
            Err(err) => {
                let _ = write_error_response(&mut stream, allowed_origin, &err);
            }
        },
        ("POST", ["sessions", id, "selection"]) => {
            match parse_json_body::<SetSelectionRequest>(&req.body) {
                Ok(body) => match shared.store.set_selection(id, body.target) {
                    Ok(resp) => {
                        let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &resp);
                    }
                    Err(err) => {
                        let _ = write_error_response(&mut stream, allowed_origin, &err);
                    }
                },
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            }
        }
        ("POST", ["sessions", id, "picker"]) => {
            match parse_json_body::<SetPickerRequest>(&req.body) {
                Ok(body) => match shared.store.set_picker(id, body.enabled) {
                    Ok(resp) => {
                        let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &resp);
                    }
                    Err(err) => {
                        let _ = write_error_response(&mut stream, allowed_origin, &err);
                    }
                },
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            }
        }
        ("POST", ["sessions", id, "annotations"]) => {
            match parse_json_body::<CreateAnnotationRequest>(&req.body) {
                Ok(body) => match shared.store.create_annotation(id, body) {
                    Ok(annotation) => {
                        let _ = write_json_response(
                            &mut stream,
                            201,
                            "Created",
                            allowed_origin,
                            &annotation,
                        );
                    }
                    Err(err) => {
                        let _ = write_error_response(&mut stream, allowed_origin, &err);
                    }
                },
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            }
        }
        ("GET", ["annotations", "pending"]) => {
            let session_id = req.query.get("sessionId").map(String::as_str);
            let include_acknowledged = req
                .query
                .get("includeAcknowledged")
                .is_some_and(|v| v == "true" || v == "1");
            let pending = shared
                .store
                .list_pending_annotations(session_id, include_acknowledged);
            let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &pending);
        }
        ("PATCH", ["annotations", id]) => {
            match parse_json_body::<UpdateAnnotationRequest>(&req.body) {
                Ok(body) => match shared.store.update_annotation(id, body) {
                    Ok(annotation) => {
                        let _ = write_json_response(
                            &mut stream,
                            200,
                            "OK",
                            allowed_origin,
                            &annotation,
                        );
                    }
                    Err(err) => {
                        let _ = write_error_response(&mut stream, allowed_origin, &err);
                    }
                },
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            }
        }
        ("DELETE", ["annotations", id]) => match shared.store.delete_annotation(id) {
            Ok(resp) => {
                let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &resp);
            }
            Err(err) => {
                let _ = write_error_response(&mut stream, allowed_origin, &err);
            }
        },
        ("POST", ["annotations", id, "thread"]) => {
            match parse_json_body::<AddThreadMessageRequest>(&req.body) {
                Ok(body) => match shared.store.add_thread_message(id, body) {
                    Ok(msg) => {
                        let _ =
                            write_json_response(&mut stream, 201, "Created", allowed_origin, &msg);
                    }
                    Err(err) => {
                        let _ = write_error_response(&mut stream, allowed_origin, &err);
                    }
                },
                Err(err) => {
                    let _ = write_error_response(&mut stream, allowed_origin, &err);
                }
            }
        }
        ("GET", ["watch"]) => {
            let since = parse_u64_query(&req.query, "since", 0);
            let session_id = req.query.get("sessionId").map(String::as_str);
            let timeout_ms = parse_u64_query(&req.query, "timeoutMs", DEFAULT_WATCH_TIMEOUT_MS)
                .min(MAX_WATCH_TIMEOUT_MS);

            let events = shared.store.wait_for_events_since(
                since,
                session_id,
                Duration::from_millis(timeout_ms),
            );
            let timed_out = events.is_empty();
            let last_sequence = events
                .last()
                .map(|e| e.sequence)
                .unwrap_or_else(|| shared.store.last_sequence().max(since));
            let resp = WatchResponse {
                events,
                last_sequence,
                timed_out,
            };
            let _ = write_json_response(&mut stream, 200, "OK", allowed_origin, &resp);
        }
        ("GET", ["events"]) => {
            let since = req
                .query
                .get("since")
                .or_else(|| req.headers.get("last-event-id"))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let session_id = req.query.get("sessionId").cloned();
            stream_sse(
                &mut stream,
                &shared,
                since,
                session_id.as_deref(),
                allowed_origin,
            );
        }
        _ => {
            let err = HubError::NotFound(format!("no route for {} {}", req.method, req.path));
            let _ = write_error_response(&mut stream, allowed_origin, &err);
        }
    }
}

fn stream_sse(
    stream: &mut TcpStream,
    shared: &ServerShared,
    since_seq: u64,
    session_filter: Option<&str>,
    allowed_origin: Option<&str>,
) {
    let mut header = String::from(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream\r\n\
         Cache-Control: no-cache\r\n\
         X-Accel-Buffering: no\r\n\
         Connection: close\r\n",
    );
    append_cors_headers(&mut header, allowed_origin);
    header.push_str("\r\n");

    if stream.write_all(header.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let mut cursor = since_seq;

    // Immediately flush any already-persisted events strictly newer than `since_seq`.
    let backlog = shared.store.events_since(cursor, session_filter);
    for event in backlog {
        if write_sse_event(stream, &event).is_err() {
            return;
        }
        cursor = event.sequence;
    }
    if stream.flush().is_err() {
        return;
    }

    // Stream live events until client disconnect or server shutdown.
    while !shared.shutdown.load(Ordering::SeqCst) && !shared.store.is_shutdown() {
        let next_events =
            shared
                .store
                .wait_for_events_since(cursor, session_filter, shared.keepalive_interval);

        if shared.shutdown.load(Ordering::SeqCst) || shared.store.is_shutdown() {
            break;
        }

        if next_events.is_empty() {
            if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                break;
            }
            continue;
        }

        for event in next_events {
            if write_sse_event(stream, &event).is_err() {
                return;
            }
            cursor = event.sequence;
        }
        if stream.flush().is_err() {
            break;
        }
    }
}

fn write_sse_event(
    stream: &mut TcpStream,
    event: &lenscore::LensEventEnvelope,
) -> io::Result<()> {
    let json = serde_json::to_string(event)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write!(stream, "id: {}\nevent: lens\ndata: {}\n\n", event.sequence, json)
}

fn read_http_request(stream: &TcpStream) -> Result<Option<HttpRequest>, HubError> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line)?;
    if n == 0 {
        return Ok(None);
    }

    let trimmed = request_line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut parts = trimmed.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| HubError::BadRequest("missing HTTP method".to_string()))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| HubError::BadRequest("missing request target".to_string()))?;

    let (raw_path, query) = split_target(target);
    let mut headers = BTreeMap::new();
    let mut line = String::new();

    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let header_line = line.trim_end_matches(['\r', '\n']);
        if header_line.is_empty() {
            break;
        }
        if let Some((name, value)) = header_line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len_str) = headers.get("content-length") {
        let len = len_str
            .parse::<usize>()
            .map_err(|_| HubError::BadRequest("invalid Content-Length header".to_string()))?;
        if len > MAX_REQUEST_BODY_BYTES {
            return Err(HubError::BadRequest("request body exceeds limit".to_string()));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(HttpRequest {
        method,
        path: raw_path.to_string(),
        query,
        headers,
        body,
    }))
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, HubError> {
    let mut out = Vec::new();
    let mut size_line = String::new();
    loop {
        size_line.clear();
        if reader.read_line(&mut size_line)? == 0 {
            break;
        }
        let hex_part = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| HubError::BadRequest("invalid chunked transfer encoding".to_string()))?;
        if chunk_len == 0 {
            // Drain trailing CRLF/trailers.
            let mut trailer = String::new();
            while reader.read_line(&mut trailer)? > 0 {
                if trailer.trim().is_empty() {
                    break;
                }
                trailer.clear();
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQUEST_BODY_BYTES {
            return Err(HubError::BadRequest("chunked body exceeds limit".to_string()));
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader.read_exact(&mut out[start..])?;
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn parse_json_body<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, HubError> {
    serde_json::from_slice(body).map_err(|err| HubError::BadRequest(format!("invalid JSON body: {err}")))
}

fn parse_u64_query(query: &BTreeMap<String, String>, key: &str, default: u64) -> u64 {
    query
        .get(key)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

fn split_target(target: &str) -> (&str, BTreeMap<String, String>) {
    match target.split_once('?') {
        Some((path, qs)) => {
            let mut map = BTreeMap::new();
            for pair in qs.split('&') {
                if pair.is_empty() {
                    continue;
                }
                match pair.split_once('=') {
                    Some((k, v)) => {
                        map.insert(percent_decode_query(k), percent_decode_query(v));
                    }
                    None => {
                        map.insert(percent_decode_query(pair), String::new());
                    }
                }
            }
            (path, map)
        }
        None => (target, BTreeMap::new()),
    }
}

fn percent_decode(input: &str) -> String {
    percent_decode_impl(input, false)
}

fn percent_decode_query(input: &str) -> String {
    percent_decode_impl(input, true)
}

fn percent_decode_impl(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Returns `true` strictly for `http(s)://localhost[:port]` or `http(s)://127.0.0.1[:port]`.
pub(crate) fn is_allowed_cors_origin(origin: &str) -> bool {
    let rest = if let Some(r) = origin.strip_prefix("http://") {
        r
    } else if let Some(r) = origin.strip_prefix("https://") {
        r
    } else {
        return false;
    };

    let after_host = if let Some(r) = rest.strip_prefix("localhost") {
        r
    } else if let Some(r) = rest.strip_prefix("127.0.0.1") {
        r
    } else {
        return false;
    };

    if after_host.is_empty() {
        return true;
    }
    if let Some(port_str) = after_host.strip_prefix(':') {
        return !port_str.is_empty()
            && port_str.len() <= 5
            && port_str.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn append_cors_headers(buf: &mut String, allowed_origin: Option<&str>) {
    if let Some(origin) = allowed_origin {
        buf.push_str("Access-Control-Allow-Origin: ");
        buf.push_str(origin);
        buf.push_str("\r\nVary: Origin\r\n");
        buf.push_str("Access-Control-Allow-Headers: Content-Type, X-Lens-Token, Last-Event-ID\r\n");
        buf.push_str("Access-Control-Allow-Methods: GET, POST, PATCH, DELETE, OPTIONS\r\n");
    }
}

fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    allowed_origin: Option<&str>,
    body: &T,
) -> io::Result<()> {
    let payload = serde_json::to_vec(body)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n",
        payload.len()
    );
    append_cors_headers(&mut header, allowed_origin);
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()
}

fn write_empty_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    allowed_origin: Option<&str>,
) -> io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n"
    );
    append_cors_headers(&mut header, allowed_origin);
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.flush()
}

fn write_error_response(
    stream: &mut TcpStream,
    allowed_origin: Option<&str>,
    err: &HubError,
) -> io::Result<()> {
    let status = err.status_code();
    let reason = status_reason(status);
    let body = ErrorResponse {
        status,
        code: err.error_code().to_string(),
        error: err.to_string(),
    };
    write_json_response(stream, status, reason, allowed_origin, &body)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Internal Server Error",
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
