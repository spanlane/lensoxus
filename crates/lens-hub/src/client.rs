use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lenscore::{
    Annotation, AnnotationStatus, LensEventEnvelope, MessageRole, Session, TargetDescriptor,
    ThreadMessage,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::discovery::{HubDescriptor, discover_hub};
use crate::error::HubError;
use crate::types::{
    AddThreadMessageRequest, CreateAnnotationRequest, CreateSessionRequest,
    DeleteAnnotationResponse, ErrorResponse, HealthResponse, PickerResponse, SelectionResponse,
    SessionDetailResponse, SetPickerRequest, SetSelectionRequest, UpdateAnnotationRequest,
    WatchResponse,
};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SSE_POLL_TIMEOUT: Duration = Duration::from_millis(100);

/// Synchronous pure-`std` HTTP/1.1 + SSE client for `lens-hub`.
#[derive(Debug, Clone)]
pub struct HubClient {
    base_url: String,
    token: String,
    connect_timeout: Duration,
    read_timeout: Duration,
}

impl HubClient {
    /// Creates a new client targeting `base_url` (e.g. `"http://127.0.0.1:4748"`) with `token`.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        Self {
            base_url,
            token: token.into(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
        }
    }

    /// Creates a client directly from a [`HubDescriptor`].
    pub fn from_descriptor(descriptor: &HubDescriptor) -> Self {
        Self::new(descriptor.base_url(), descriptor.token.clone())
    }

    /// Discovers a running local Hub via `hub.json` (honoring `dir_override` or `LENS_HUB_DIR`).
    pub fn discover(dir_override: Option<&Path>) -> Result<Self, HubError> {
        let descriptor = discover_hub(dir_override)?;
        Ok(Self::from_descriptor(&descriptor))
    }

    /// Configures custom TCP connect and read timeouts.
    pub fn with_timeouts(mut self, connect_timeout: Duration, read_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout;
        self.read_timeout = read_timeout;
        self
    }

    /// Returns the configured base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns the configured bearer token.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// `GET /health`
    pub fn health(&self) -> Result<HealthResponse, HubError> {
        self.request_json("GET", "/health", Option::<&()>::None, self.read_timeout)
    }

    /// `POST /sessions`
    pub fn create_session(&self, req: &CreateSessionRequest) -> Result<Session, HubError> {
        self.request_json("POST", "/sessions", Some(req), self.read_timeout)
    }

    /// `GET /sessions`
    pub fn list_sessions(&self) -> Result<Vec<Session>, HubError> {
        self.request_json("GET", "/sessions", Option::<&()>::None, self.read_timeout)
    }

    /// `GET /sessions/:id`
    pub fn get_session(&self, session_id: &str) -> Result<SessionDetailResponse, HubError> {
        let path = format!("/sessions/{}", percent_encode(session_id));
        self.request_json("GET", &path, Option::<&()>::None, self.read_timeout)
    }

    /// `POST /sessions/:id/selection`
    pub fn set_selection(
        &self,
        session_id: &str,
        target: Option<TargetDescriptor>,
    ) -> Result<SelectionResponse, HubError> {
        let path = format!("/sessions/{}/selection", percent_encode(session_id));
        let body = SetSelectionRequest { target };
        self.request_json("POST", &path, Some(&body), self.read_timeout)
    }

    /// `POST /sessions/:id/picker`
    pub fn set_picker(&self, session_id: &str, enabled: bool) -> Result<PickerResponse, HubError> {
        let path = format!("/sessions/{}/picker", percent_encode(session_id));
        let body = SetPickerRequest { enabled };
        self.request_json("POST", &path, Some(&body), self.read_timeout)
    }

    /// `POST /sessions/:id/annotations`
    pub fn create_annotation(
        &self,
        session_id: &str,
        req: &CreateAnnotationRequest,
    ) -> Result<Annotation, HubError> {
        let path = format!("/sessions/{}/annotations", percent_encode(session_id));
        self.request_json("POST", &path, Some(req), self.read_timeout)
    }

    /// `GET /annotations/pending[?sessionId=...&includeAcknowledged=true]`
    pub fn list_pending(
        &self,
        session_id: Option<&str>,
        include_acknowledged: bool,
    ) -> Result<Vec<Annotation>, HubError> {
        let mut params = Vec::new();
        if let Some(sid) = session_id {
            params.push(format!("sessionId={}", percent_encode(sid)));
        }
        if include_acknowledged {
            params.push("includeAcknowledged=true".to_string());
        }
        let path = if params.is_empty() {
            "/annotations/pending".to_string()
        } else {
            format!("/annotations/pending?{}", params.join("&"))
        };
        self.request_json("GET", &path, Option::<&()>::None, self.read_timeout)
    }

    /// `PATCH /annotations/:id`
    pub fn update_annotation(
        &self,
        annotation_id: &str,
        req: &UpdateAnnotationRequest,
    ) -> Result<Annotation, HubError> {
        let path = format!("/annotations/{}", percent_encode(annotation_id));
        self.request_json("PATCH", &path, Some(req), self.read_timeout)
    }

    /// `DELETE /annotations/:id`
    pub fn delete_annotation(
        &self,
        annotation_id: &str,
    ) -> Result<DeleteAnnotationResponse, HubError> {
        let path = format!("/annotations/{}", percent_encode(annotation_id));
        self.request_json("DELETE", &path, Option::<&()>::None, self.read_timeout)
    }

    /// `POST /annotations/:id/thread`
    pub fn add_thread_message(
        &self,
        annotation_id: &str,
        req: &AddThreadMessageRequest,
    ) -> Result<ThreadMessage, HubError> {
        let path = format!("/annotations/{}/thread", percent_encode(annotation_id));
        self.request_json("POST", &path, Some(req), self.read_timeout)
    }

    /// `GET /watch?since=<seq>[&sessionId=...][&timeoutMs=...]`
    pub fn watch(
        &self,
        since_seq: u64,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<WatchResponse, HubError> {
        let timeout_ms = timeout.as_millis().min(u128::from(u64::MAX)) as u64;
        let mut path = format!("/watch?since={since_seq}&timeoutMs={timeout_ms}");
        if let Some(sid) = session_id {
            path.push_str("&sessionId=");
            path.push_str(&percent_encode(sid));
        }
        let socket_timeout = timeout.saturating_add(Duration::from_secs(5));
        self.request_json("GET", &path, Option::<&()>::None, socket_timeout)
    }

    /// Convenience helper: transitions an annotation to `Acknowledged`.
    pub fn ack_annotation(&self, annotation_id: &str) -> Result<Annotation, HubError> {
        self.update_annotation(
            annotation_id,
            &UpdateAnnotationRequest {
                status: Some(AnnotationStatus::Acknowledged),
                ..Default::default()
            },
        )
    }

    /// Convenience helper: transitions an annotation to `Resolved` and optionally appends a note.
    pub fn resolve_annotation(
        &self,
        annotation_id: &str,
        note: Option<&str>,
        role: MessageRole,
    ) -> Result<Annotation, HubError> {
        let mut updated = self.update_annotation(
            annotation_id,
            &UpdateAnnotationRequest {
                status: Some(AnnotationStatus::Resolved),
                resolved_by: Some(role),
                ..Default::default()
            },
        )?;
        if let Some(text) = note
            && !text.trim().is_empty()
        {
            let msg = self.reply_annotation(annotation_id, role, text)?;
            updated.thread.push(msg);
        }
        Ok(updated)
    }

    /// Convenience helper: transitions an annotation to `Dismissed` and optionally appends a note.
    pub fn dismiss_annotation(
        &self,
        annotation_id: &str,
        note: Option<&str>,
        role: MessageRole,
    ) -> Result<Annotation, HubError> {
        let mut updated = self.update_annotation(
            annotation_id,
            &UpdateAnnotationRequest {
                status: Some(AnnotationStatus::Dismissed),
                ..Default::default()
            },
        )?;
        if let Some(text) = note
            && !text.trim().is_empty()
        {
            let msg = self.reply_annotation(annotation_id, role, text)?;
            updated.thread.push(msg);
        }
        Ok(updated)
    }

    /// Convenience helper: appends a reply message to an annotation thread.
    pub fn reply_annotation(
        &self,
        annotation_id: &str,
        role: MessageRole,
        content: impl Into<String>,
    ) -> Result<ThreadMessage, HubError> {
        self.add_thread_message(
            annotation_id,
            &AddThreadMessageRequest {
                id: None,
                role,
                content: content.into(),
            },
        )
    }

    /// Subscribes to `GET /events?since=<since_seq>[&sessionId=...]` SSE stream.
    ///
    /// Delivers each parsed [`LensEventEnvelope`] to `on_event`. Stops cleanly when:
    /// - `cancel` is set to `true` (checked at least every 100ms via socket read timeout),
    /// - `on_event` returns `false`, or
    /// - the server closes the stream.
    pub fn subscribe_events<F>(
        &self,
        since_seq: u64,
        session_id: Option<&str>,
        cancel: Arc<AtomicBool>,
        mut on_event: F,
    ) -> Result<(), HubError>
    where
        F: FnMut(LensEventEnvelope) -> bool,
    {
        let (host, port) = parse_host_port(&self.base_url)?;
        let mut stream = connect_with_timeout(&host, port, self.connect_timeout)?;
        stream.set_read_timeout(Some(self.read_timeout))?;
        stream.set_write_timeout(Some(self.connect_timeout))?;

        let mut path = format!("/events?since={since_seq}");
        if let Some(sid) = session_id {
            path.push_str("&sessionId=");
            path.push_str(&percent_encode(sid));
        }

        let mut req_buf = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Accept: text/event-stream\r\n\
             Connection: close\r\n"
        );
        if !self.token.is_empty() {
            req_buf.push_str("X-Lens-Token: ");
            req_buf.push_str(&self.token);
            req_buf.push_str("\r\n");
        }
        req_buf.push_str("\r\n");

        stream.write_all(req_buf.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let (status, headers) = read_response_headers(&mut reader)?;
        if !(200..300).contains(&status) {
            let body = read_response_body(&mut reader, &headers)?;
            return Err(map_http_error(status, &body));
        }

        // Switch to short read timeout so `cancel` wakes the subscriber promptly.
        reader
            .get_ref()
            .set_read_timeout(Some(SSE_POLL_TIMEOUT))?;

        let mut line = String::new();
        let mut data_lines: Vec<String> = Vec::new();

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }

            match reader.read_line(&mut line) {
                Ok(0) => {
                    // Server closed stream cleanly; dispatch any buffered frame.
                    if !data_lines.is_empty() {
                        let payload = data_lines.join("\n");
                        if let Ok(env) = serde_json::from_str::<LensEventEnvelope>(&payload) {
                            let _ = on_event(env);
                        }
                    }
                    return Ok(());
                }
                Ok(_) => {
                    if !line.ends_with('\n') {
                        // Incomplete line; wait for the remainder.
                        continue;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        if !data_lines.is_empty() {
                            let payload = data_lines.join("\n");
                            data_lines.clear();
                            let env: LensEventEnvelope = serde_json::from_str(&payload)?;
                            if !on_event(env) {
                                return Ok(());
                            }
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("data:") {
                        data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    }
                    // Comments (`: keepalive`), `id:`, and `event:` lines are ignored here.
                    line.clear();
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut
                        || err.kind() == io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(err) => return Err(HubError::Io(err)),
            }
        }
    }

    fn request_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Req>,
        read_timeout: Duration,
    ) -> Result<Resp, HubError> {
        let (host, port) = parse_host_port(&self.base_url)?;
        let mut stream = connect_with_timeout(&host, port, self.connect_timeout)?;
        stream.set_read_timeout(Some(read_timeout))?;
        stream.set_write_timeout(Some(self.connect_timeout))?;

        let body_bytes = match body {
            Some(payload) => serde_json::to_vec(payload)?,
            None => Vec::new(),
        };

        let mut req_buf = format!(
            "{method} {path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Accept: application/json\r\n\
             Connection: close\r\n"
        );
        if !self.token.is_empty() {
            req_buf.push_str("X-Lens-Token: ");
            req_buf.push_str(&self.token);
            req_buf.push_str("\r\n");
        }
        if body.is_some() {
            req_buf.push_str("Content-Type: application/json\r\n");
            req_buf.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
        }
        req_buf.push_str("\r\n");

        stream.write_all(req_buf.as_bytes())?;
        if !body_bytes.is_empty() {
            stream.write_all(&body_bytes)?;
        }
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let (status, headers) = read_response_headers(&mut reader)?;
        let resp_body = read_response_body(&mut reader, &headers)?;

        if !(200..300).contains(&status) {
            return Err(map_http_error(status, &resp_body));
        }

        serde_json::from_slice(&resp_body).map_err(HubError::Json)
    }
}

fn parse_host_port(base_url: &str) -> Result<(String, u16), HubError> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else if trimmed.starts_with("https://") {
        return Err(HubError::Protocol(
            "HTTPS is not supported by loopback std HubClient; use http://127.0.0.1:<port>"
                .to_string(),
        ));
    } else {
        trimmed
    };

    let authority = without_scheme.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(HubError::Protocol(format!("invalid base URL '{base_url}'")));
    }

    match authority.rsplit_once(':') {
        Some((host, port_str)) => {
            let port = port_str.parse::<u16>().map_err(|_| {
                HubError::Protocol(format!("invalid port in base URL '{base_url}'"))
            })?;
            Ok((host.to_string(), port))
        }
        None => Ok((authority.to_string(), 80)),
    }
}

fn connect_with_timeout(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, HubError> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(HubError::Io)?
        .collect();
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(HubError::Io(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no socket addresses resolved for {host}:{port}"),
        )
    })))
}

fn read_response_headers<R: BufRead>(
    reader: &mut R,
) -> Result<(u16, BTreeMap<String, String>), HubError> {
    let mut status_line = String::new();
    if reader.read_line(&mut status_line)? == 0 {
        return Err(HubError::Protocol(
            "unexpected EOF reading HTTP status line".to_string(),
        ));
    }
    let mut parts = status_line.split_whitespace();
    let _version = parts
        .next()
        .ok_or_else(|| HubError::Protocol("malformed HTTP status line".to_string()))?;
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            HubError::Protocol(format!("invalid HTTP status line: {}", status_line.trim()))
        })?;

    let mut headers = BTreeMap::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    Ok((status, headers))
}

fn read_response_body<R: BufRead>(
    reader: &mut R,
    headers: &BTreeMap<String, String>,
) -> Result<Vec<u8>, HubError> {
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    if is_chunked {
        let mut out = Vec::new();
        let mut size_line = String::new();
        loop {
            size_line.clear();
            if reader.read_line(&mut size_line)? == 0 {
                break;
            }
            let hex = size_line.trim().split(';').next().unwrap_or("").trim();
            let len = usize::from_str_radix(hex, 16).map_err(|_| {
                HubError::Protocol("invalid chunked HTTP response body".to_string())
            })?;
            if len == 0 {
                break;
            }
            let start = out.len();
            out.resize(start + len, 0);
            reader.read_exact(&mut out[start..])?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
        return Ok(out);
    }

    if let Some(len_str) = headers.get("content-length") {
        let len = len_str
            .parse::<usize>()
            .map_err(|_| HubError::Protocol("invalid Content-Length in response".to_string()))?;
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        return Ok(buf);
    }

    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    Ok(buf)
}

fn map_http_error(status: u16, body: &[u8]) -> HubError {
    let message = serde_json::from_slice::<ErrorResponse>(body)
        .map(|err| err.error)
        .unwrap_or_else(|_| {
            let text = String::from_utf8_lossy(body).trim().to_string();
            if text.is_empty() {
                format!("HTTP status {status}")
            } else {
                text
            }
        });

    match status {
        400 => HubError::BadRequest(message),
        401 => HubError::Unauthorized(message),
        404 => HubError::NotFound(message),
        409 => HubError::Conflict(message),
        _ => HubError::Http { status, message },
    }
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}
