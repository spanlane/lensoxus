//! JSON-RPC 2.0 MCP stdio server for `lens mcp`.
//!
//! Exposes 10 `lens_*` tools over line-delimited JSON-RPC 2.0 on stdin/stdout,
//! backed by [`HubClient`] (and optionally an embedded [`HubServer`] when
//! `--auto-hub` is enabled).

use std::path::PathBuf;

#[cfg(feature = "client")]
use std::io::{self, BufRead, Write};
#[cfg(feature = "client")]
use std::time::Duration;

#[cfg(feature = "client")]
use lenscore::{Annotation, MessageRole, Session, SessionStatus};
#[cfg(feature = "client")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "client")]
use serde_json::{Value, json};

#[cfg(feature = "client")]
use crate::client::HubClient;
#[cfg(feature = "client")]
use crate::discovery::discover_hub;
use crate::error::HubError;
#[cfg(all(feature = "client", feature = "server"))]
use crate::server::{HubConfig, HubServer};

/// Default MCP protocol version advertised by `lens-mcp`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Supported MCP protocol versions echoed back when requested by a client.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// MCP server implementation name reported in `initialize`.
pub const MCP_SERVER_NAME: &str = "lens-mcp";

/// MCP server version reported in `initialize`.
pub const MCP_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default timeout in seconds for `lens_watch_annotations`.
pub const DEFAULT_WATCH_TIMEOUT_SECS: f64 = 30.0;

/// Maximum permitted timeout in seconds for `lens_watch_annotations`.
pub const MAX_WATCH_TIMEOUT_SECS: f64 = 120.0;

#[cfg(feature = "client")]
const JSONRPC_PARSE_ERROR: i64 = -32700;
#[cfg(feature = "client")]
const JSONRPC_INVALID_REQUEST: i64 = -32600;
#[cfg(feature = "client")]
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
#[cfg(feature = "client")]
const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// Configuration passed from `lens mcp` CLI subcommand to the MCP server entrypoint.
#[derive(Debug, Clone, Default)]
pub struct McpCliOptions {
    pub url: Option<String>,
    pub token: Option<String>,
    pub dir: Option<PathBuf>,
    /// Start an embedded loopback [`HubServer`] if discovery fails (or points to a stale Hub).
    pub auto_hub: bool,
    /// Optional TCP port when `--auto-hub` spawns an embedded Hub (`None` => ephemeral `0`).
    pub port: Option<u16>,
}

/// Runs the Lens MCP stdio server over process stdin/stdout.
///
/// If discovery fails and `options.auto_hub` is `true`, starts an embedded
/// [`HubServer`] in `options.dir` (bound to `127.0.0.1:0` or `options.port`)
/// and shuts it down cleanly on stdin EOF.
#[cfg(feature = "client")]
pub fn run_stdio_server(options: &McpCliOptions) -> Result<(), HubError> {
    let (client, embedded_hub) = resolve_mcp_client(options)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let result = run_stdio_loop(stdin.lock(), stdout.lock(), client);
    #[cfg(feature = "server")]
    if let Some(hub) = embedded_hub {
        hub.shutdown();
    }
    #[cfg(not(feature = "server"))]
    let _ = embedded_hub;
    result
}

/// Fallback entrypoint when compiled without the `client` feature.
#[cfg(not(feature = "client"))]
pub fn run_stdio_server(_options: &McpCliOptions) -> Result<(), HubError> {
    Err(HubError::Protocol(
        "lens mcp server requires the 'client' feature on lens-hub".to_string(),
    ))
}

#[cfg(all(feature = "client", feature = "server"))]
fn resolve_mcp_client(options: &McpCliOptions) -> Result<(HubClient, Option<HubServer>), HubError> {
    if let (Some(url), Some(token)) = (&options.url, &options.token) {
        return Ok((HubClient::new(url.clone(), token.clone()), None));
    }

    match discover_hub(options.dir.as_deref()) {
        Ok(mut desc) => {
            if let Some(token) = &options.token {
                desc.token = token.clone();
            }
            let client = match &options.url {
                Some(url) => HubClient::new(url.clone(), desc.token),
                None => HubClient::from_descriptor(&desc),
            };
            if options.auto_hub && options.url.is_none() && client.health().is_err() {
                return start_embedded_hub(options);
            }
            Ok((client, None))
        }
        Err(_) if options.auto_hub => start_embedded_hub(options),
        Err(err) => Err(err),
    }
}

#[cfg(all(feature = "client", feature = "server"))]
fn start_embedded_hub(options: &McpCliOptions) -> Result<(HubClient, Option<HubServer>), HubError> {
    let config = HubConfig {
        port: options.port.unwrap_or(0),
        dir: options.dir.clone(),
        token: options.token.clone(),
        ..HubConfig::default()
    };
    let server = HubServer::start(config)?;
    let client = HubClient::from_descriptor(server.descriptor());
    Ok((client, Some(server)))
}

#[cfg(all(feature = "client", not(feature = "server")))]
fn resolve_mcp_client(options: &McpCliOptions) -> Result<(HubClient, Option<()>), HubError> {
    if let (Some(url), Some(token)) = (&options.url, &options.token) {
        return Ok((HubClient::new(url.clone(), token.clone()), None));
    }

    match discover_hub(options.dir.as_deref()) {
        Ok(mut desc) => {
            if let Some(token) = &options.token {
                desc.token = token.clone();
            }
            let client = match &options.url {
                Some(url) => HubClient::new(url.clone(), desc.token),
                None => HubClient::from_descriptor(&desc),
            };
            Ok((client, None))
        }
        Err(_) if options.auto_hub => Err(HubError::Protocol(
            "--auto-hub requires lens-hub compiled with the 'server' feature".to_string(),
        )),
        Err(err) => Err(err),
    }
}

/// Runs the line-delimited JSON-RPC 2.0 MCP stdio loop against an arbitrary
/// [`BufRead`] / [`Write`] pair and [`HubClient`].
///
/// Exits cleanly (`Ok(())`) on reader EOF. Malformed JSON lines emit `-32700`
/// parse errors and unknown methods emit `-32601` without terminating the loop.
#[cfg(feature = "client")]
pub fn run_stdio_loop<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    client: HubClient,
) -> Result<(), HubError> {
    let mut line = String::new();
    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(response) = handle_jsonrpc_line(&client, trimmed) {
            let encoded = serde_json::to_string(&response)?;
            writeln!(writer, "{encoded}")?;
            writer.flush()?;
        }
    }
}

/// Returns the static MCP `tools/list` schema definitions for all 10 `lens_*` tools.
#[cfg(feature = "client")]
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "lens_list_sessions",
            "description": "List all registered Lens inspection sessions from the local Hub.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": []
            }
        }),
        json!({
            "name": "lens_get_session",
            "description": "Fetch full details for a Lens session including selectedTarget, pickerEnabled, and annotations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": {
                        "type": "string",
                        "description": "Unique identifier of the Lens session."
                    }
                },
                "required": ["sessionId"]
            }
        }),
        json!({
            "name": "lens_get_selected_target",
            "description": "Return the currently selected UI target for a session (or the latest active session if sessionId is omitted).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": {
                        "type": "string",
                        "description": "Optional session ID. Defaults to the latest active session."
                    }
                },
                "required": []
            }
        }),
        json!({
            "name": "lens_set_picker_mode",
            "description": "Enable or disable interactive UI element picker mode on a Lens session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": {
                        "type": "boolean",
                        "description": "Whether interactive picker mode should be enabled."
                    },
                    "sessionId": {
                        "type": "string",
                        "description": "Optional session ID. Defaults to the latest active session."
                    }
                },
                "required": ["enabled"]
            }
        }),
        json!({
            "name": "lens_get_pending",
            "description": "List pending UI annotations (optionally including acknowledged annotations) as structured JSON plus a formatted Markdown summary.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": {
                        "type": "string",
                        "description": "Optional session ID filter."
                    },
                    "includeAcknowledged": {
                        "type": "boolean",
                        "description": "If true, include acknowledged annotations alongside pending ones."
                    }
                },
                "required": []
            }
        }),
        json!({
            "name": "lens_watch_annotations",
            "description": "Block on the Hub long-poll /watch endpoint until new annotation, selection, picker, or thread events arrive or timeoutSecs elapses.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": {
                        "type": "string",
                        "description": "Optional session ID filter."
                    },
                    "sinceSequence": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Return events strictly newer than this Hub sequence number (defaults to 0)."
                    },
                    "timeoutSecs": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 120,
                        "description": "Maximum seconds to block waiting for events (default 30, capped at 120)."
                    }
                },
                "required": []
            }
        }),
        json!({
            "name": "lens_acknowledge",
            "description": "Transition a pending annotation to Acknowledged status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "annotationId": {
                        "type": "string",
                        "description": "Unique identifier of the annotation to acknowledge."
                    }
                },
                "required": ["annotationId"]
            }
        }),
        json!({
            "name": "lens_resolve",
            "description": "Transition an annotation to Resolved status (resolvedBy: agent) and optionally append an agent reply note.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "annotationId": {
                        "type": "string",
                        "description": "Unique identifier of the annotation to resolve."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional resolution note appended as an agent thread message."
                    }
                },
                "required": ["annotationId"]
            }
        }),
        json!({
            "name": "lens_dismiss",
            "description": "Transition an annotation to Dismissed status and optionally append an agent reply note.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "annotationId": {
                        "type": "string",
                        "description": "Unique identifier of the annotation to dismiss."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional dismissal reason appended as an agent thread message."
                    }
                },
                "required": ["annotationId"]
            }
        }),
        json!({
            "name": "lens_reply",
            "description": "Append an agent reply message to an annotation discussion thread.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "annotationId": {
                        "type": "string",
                        "description": "Unique identifier of the target annotation."
                    },
                    "content": {
                        "type": "string",
                        "description": "Reply text authored by the agent."
                    }
                },
                "required": ["annotationId", "content"]
            }
        }),
    ]
}

#[cfg(feature = "client")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CallToolContent {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

#[cfg(feature = "client")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CallToolResult {
    content: Vec<CallToolContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_error: Option<bool>,
}

#[cfg(feature = "client")]
impl CallToolResult {
    fn ok_json<T: Serialize>(value: &T) -> Self {
        match serde_json::to_string(value) {
            Ok(text) => Self {
                content: vec![CallToolContent { kind: "text", text }],
                is_error: None,
            },
            Err(err) => Self::error("serialization_error", &err.to_string()),
        }
    }

    fn ok_json_with_markdown<T: Serialize>(value: &T, markdown: String) -> Self {
        match serde_json::to_string(value) {
            Ok(text) => Self {
                content: vec![
                    CallToolContent { kind: "text", text },
                    CallToolContent {
                        kind: "text",
                        text: markdown,
                    },
                ],
                is_error: None,
            },
            Err(err) => Self::error("serialization_error", &err.to_string()),
        }
    }

    fn error(code: &str, message: &str) -> Self {
        let payload = json!({
            "error": message,
            "code": code,
        });
        Self {
            content: vec![CallToolContent {
                kind: "text",
                text: payload.to_string(),
            }],
            is_error: Some(true),
        }
    }

    fn from_hub_error(err: &HubError) -> Self {
        Self::error(err.error_code(), &err.to_string())
    }
}

#[cfg(feature = "client")]
fn handle_jsonrpc_line(client: &HubClient, line: &str) -> Option<Value> {
    let raw: Value = match serde_json::from_str(line) {
        Ok(val) => val,
        Err(err) => {
            return Some(jsonrpc_error(
                Value::Null,
                JSONRPC_PARSE_ERROR,
                "Parse error",
                Some(json!({ "details": err.to_string() })),
            ));
        }
    };

    let obj = match raw.as_object() {
        Some(map) => map,
        None => {
            return Some(jsonrpc_error(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: expected JSON object",
                None,
            ));
        }
    };

    let id = obj.get("id").cloned();

    if let Some(version) = obj.get("jsonrpc")
        && version.as_str() != Some("2.0")
    {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
            None,
        ));
    }

    let method = match obj.get("method").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m,
        _ => {
            return Some(jsonrpc_error(
                id.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: missing string method",
                None,
            ));
        }
    };

    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    // JSON-RPC 2.0 notifications carry no `id` and MUST NOT emit a response.
    let req_id = id?;

    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let protocol_version = requested
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(MCP_PROTOCOL_VERSION);
            Some(jsonrpc_result(
                req_id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": MCP_SERVER_NAME,
                        "version": MCP_SERVER_VERSION
                    }
                }),
            ))
        }
        "notifications/initialized" => Some(jsonrpc_result(req_id, json!({}))),
        "ping" => Some(jsonrpc_result(req_id, json!({}))),
        "tools/list" => Some(jsonrpc_result(
            req_id,
            json!({ "tools": tool_definitions() }),
        )),
        "tools/call" => {
            let Some(params_obj) = params.as_object() else {
                return Some(jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "Invalid params: tools/call requires an object",
                    None,
                ));
            };
            let Some(tool_name) = params_obj.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "Invalid params: tools/call requires string 'name'",
                    None,
                ));
            };
            let arguments = match params_obj.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(val @ Value::Object(_)) => val.clone(),
                Some(_) => {
                    let err_res = CallToolResult::error(
                        "invalid_arguments",
                        "tools/call 'arguments' must be a JSON object",
                    );
                    return Some(jsonrpc_result(
                        req_id,
                        serde_json::to_value(&err_res).unwrap_or(Value::Null),
                    ));
                }
            };

            let call_result = dispatch_tool(client, tool_name, arguments);
            let encoded = serde_json::to_value(&call_result).unwrap_or_else(|err| {
                json!({
                    "content": [{ "type": "text", "text": err.to_string() }],
                    "isError": true
                })
            });
            Some(jsonrpc_result(req_id, encoded))
        }
        other => Some(jsonrpc_error(
            req_id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("Method not found: {other}"),
            None,
        )),
    }
}

#[cfg(feature = "client")]
fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

#[cfg(feature = "client")]
fn jsonrpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = serde_json::Map::new();
    err.insert("code".to_string(), json!(code));
    err.insert("message".to_string(), json!(message));
    if let Some(d) = data {
        err.insert("data".to_string(), d);
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": Value::Object(err)
    })
}

#[cfg(feature = "client")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetSessionArgs {
    session_id: String,
}

#[cfg(feature = "client")]
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionalSessionArgs {
    #[serde(default)]
    session_id: Option<String>,
}

#[cfg(feature = "client")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPickerModeArgs {
    enabled: bool,
    #[serde(default)]
    session_id: Option<String>,
}

#[cfg(feature = "client")]
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetPendingArgs {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    include_acknowledged: bool,
}

#[cfg(feature = "client")]
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WatchAnnotationsArgs {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    since_sequence: Option<u64>,
    #[serde(default)]
    timeout_secs: Option<f64>,
}

#[cfg(feature = "client")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationIdArgs {
    annotation_id: String,
}

#[cfg(feature = "client")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationActionWithNoteArgs {
    annotation_id: String,
    #[serde(default)]
    note: Option<String>,
}

#[cfg(feature = "client")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyArgs {
    annotation_id: String,
    content: String,
}

#[cfg(feature = "client")]
fn parse_args<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, CallToolResult> {
    serde_json::from_value(arguments)
        .map_err(|err| CallToolResult::error("invalid_arguments", &format!("invalid arguments: {err}")))
}

#[cfg(feature = "client")]
fn require_non_empty<'a>(value: &'a str, field: &str) -> Result<&'a str, CallToolResult> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CallToolResult::error(
            "invalid_arguments",
            &format!("'{field}' must be a non-empty string"),
        ));
    }
    Ok(trimmed)
}

#[cfg(feature = "client")]
fn pick_latest_session(sessions: &[Session]) -> Option<&Session> {
    sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Active)
        .max_by_key(|s| (s.updated_at_ms, s.created_at_ms))
        .or_else(|| {
            sessions
                .iter()
                .max_by_key(|s| (s.updated_at_ms, s.created_at_ms))
        })
}

#[cfg(feature = "client")]
fn format_pending_markdown(annotations: &[Annotation]) -> String {
    if annotations.is_empty() {
        return "No pending annotations.".to_string();
    }
    let mut out = format!("## Pending Annotations ({})\n\n", annotations.len());
    for (idx, ann) in annotations.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n---\n\n");
        }
        out.push_str(&ann.format_markdown());
    }
    out
}

#[cfg(feature = "client")]
fn dispatch_tool(client: &HubClient, name: &str, arguments: Value) -> CallToolResult {
    match name {
        "lens_list_sessions" => match client.list_sessions() {
            Ok(sessions) => CallToolResult::ok_json(&json!({
                "sessions": sessions,
                "count": sessions.len(),
            })),
            Err(err) => CallToolResult::from_hub_error(&err),
        },
        "lens_get_session" => {
            let args: GetSessionArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let session_id = match require_non_empty(&args.session_id, "sessionId") {
                Ok(id) => id,
                Err(res) => return res,
            };
            match client.get_session(session_id) {
                Ok(detail) => CallToolResult::ok_json(&detail),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_get_selected_target" => {
            let args: OptionalSessionArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let resolved_id = match args.session_id {
                Some(ref explicit) if !explicit.trim().is_empty() => explicit.trim().to_string(),
                _ => match client.list_sessions() {
                    Ok(sessions) => match pick_latest_session(&sessions) {
                        Some(session) => session.id.clone(),
                        None => {
                            return CallToolResult::ok_json(&json!({
                                "sessionId": null,
                                "selectedTarget": null,
                                "pickerEnabled": false,
                                "message": "No active Lens sessions registered with Hub."
                            }));
                        }
                    },
                    Err(err) => return CallToolResult::from_hub_error(&err),
                },
            };

            match client.get_session(&resolved_id) {
                Ok(detail) => {
                    let markdown = detail
                        .selected_target
                        .as_ref()
                        .map(|target| target.format_markdown());
                    let payload = json!({
                        "sessionId": detail.session.id,
                        "selectedTarget": detail.selected_target,
                        "pickerEnabled": detail.picker_enabled,
                        "markdown": markdown,
                    });
                    CallToolResult::ok_json(&payload)
                }
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_set_picker_mode" => {
            let args: SetPickerModeArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let resolved_id = match args.session_id {
                Some(ref explicit) if !explicit.trim().is_empty() => explicit.trim().to_string(),
                _ => match client.list_sessions() {
                    Ok(sessions) => match pick_latest_session(&sessions) {
                        Some(session) => session.id.clone(),
                        None => {
                            return CallToolResult::error(
                                "not_found",
                                "no active Lens sessions registered with Hub",
                            );
                        }
                    },
                    Err(err) => return CallToolResult::from_hub_error(&err),
                },
            };
            match client.set_picker(&resolved_id, args.enabled) {
                Ok(resp) => CallToolResult::ok_json(&resp),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_get_pending" => {
            let args: GetPendingArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let session_filter = args
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match client.list_pending(session_filter, args.include_acknowledged) {
                Ok(annotations) => {
                    let markdown = format_pending_markdown(&annotations);
                    let payload = json!({
                        "count": annotations.len(),
                        "annotations": annotations,
                        "markdown": markdown,
                    });
                    CallToolResult::ok_json_with_markdown(&payload, markdown)
                }
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_watch_annotations" => {
            let args: WatchAnnotationsArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let timeout_secs = args.timeout_secs.unwrap_or(DEFAULT_WATCH_TIMEOUT_SECS);
            if !timeout_secs.is_finite() || timeout_secs < 0.0 {
                return CallToolResult::error(
                    "invalid_arguments",
                    "'timeoutSecs' must be a non-negative finite number",
                );
            }
            let clamped_secs = timeout_secs.min(MAX_WATCH_TIMEOUT_SECS);
            let since_seq = args.since_sequence.unwrap_or(0);
            let session_filter = args
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match client.watch(
                since_seq,
                session_filter,
                Duration::from_secs_f64(clamped_secs),
            ) {
                Ok(resp) => CallToolResult::ok_json(&resp),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_acknowledge" => {
            let args: AnnotationIdArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let ann_id = match require_non_empty(&args.annotation_id, "annotationId") {
                Ok(id) => id,
                Err(res) => return res,
            };
            match client.ack_annotation(ann_id) {
                Ok(updated) => CallToolResult::ok_json(&updated),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_resolve" => {
            let args: AnnotationActionWithNoteArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let ann_id = match require_non_empty(&args.annotation_id, "annotationId") {
                Ok(id) => id,
                Err(res) => return res,
            };
            match client.resolve_annotation(ann_id, args.note.as_deref(), MessageRole::Agent) {
                Ok(updated) => CallToolResult::ok_json(&updated),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_dismiss" => {
            let args: AnnotationActionWithNoteArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let ann_id = match require_non_empty(&args.annotation_id, "annotationId") {
                Ok(id) => id,
                Err(res) => return res,
            };
            match client.dismiss_annotation(ann_id, args.note.as_deref(), MessageRole::Agent) {
                Ok(updated) => CallToolResult::ok_json(&updated),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        "lens_reply" => {
            let args: ReplyArgs = match parse_args(arguments) {
                Ok(a) => a,
                Err(res) => return res,
            };
            let ann_id = match require_non_empty(&args.annotation_id, "annotationId") {
                Ok(id) => id,
                Err(res) => return res,
            };
            let content = match require_non_empty(&args.content, "content") {
                Ok(c) => c,
                Err(res) => return res,
            };
            match client.reply_annotation(ann_id, MessageRole::Agent, content) {
                Ok(msg) => CallToolResult::ok_json(&msg),
                Err(err) => CallToolResult::from_hub_error(&err),
            }
        }
        unknown => CallToolResult::error("unknown_tool", &format!("unknown tool: {unknown}")),
    }
}
