#![cfg(all(feature = "server", feature = "client"))]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lens_hub::mcp::{MCP_PROTOCOL_VERSION, MCP_SERVER_NAME, run_stdio_loop};
use lens_hub::{
    CreateAnnotationRequest, CreateSessionRequest, HUB_DESCRIPTOR_FILE, HubClient, HubConfig,
    HubServer,
};
use lenscore::{
    AnnotationIntent, AnnotationSeverity, BorderRadii, Rect, SurfaceKind, TargetDescriptor,
};
use serde_json::{Value, json};

static MCP_TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempHubDir {
    path: PathBuf,
}

impl TempHubDir {
    fn new(label: &str) -> Self {
        let id = MCP_TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lens-mcp-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp mcp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempHubDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_target(node_id: u64, tag: &str) -> TargetDescriptor {
    let mut metadata = BTreeMap::new();
    metadata.insert("surfaceTag".to_string(), "mcp-test".to_string());
    TargetDescriptor {
        surface_id: "main-window".to_string(),
        surface_kind: SurfaceKind::BlitzDom,
        node_id,
        dom_id: Some(format!("node-{node_id}")),
        tag: tag.to_string(),
        role: Some("button".to_string()),
        classes: vec!["btn".to_string(), "accent".to_string()],
        text_preview: Some("Confirm".to_string()),
        selector: Some(format!("{tag}#node-{node_id}")),
        ancestor_path: vec!["body".to_string(), "section".to_string()],
        bounds: Rect::new(12.0, 24.0, 140.0, 36.0),
        border_radii: BorderRadii::uniform(4.0),
        inlay_slot_id: None,
        source_location: None,
        metadata,
    }
}

fn sample_session_req(title: &str) -> CreateSessionRequest {
    CreateSessionRequest {
        id: None,
        title: title.to_string(),
        surface_kind: SurfaceKind::BlitzDom,
        host_pid: Some(std::process::id()),
        url_or_window: "window://mcp-demo".to_string(),
    }
}

fn sample_annotation_req(comment: &str, node_id: u64) -> CreateAnnotationRequest {
    CreateAnnotationRequest {
        id: None,
        target: sample_target(node_id, "button"),
        pin_offset: [0.5, 0.5],
        comment: comment.to_string(),
        intent: AnnotationIntent::Fix,
        severity: AnnotationSeverity::Blocking,
        screenshot_path: None,
    }
}

fn run_lines(client: HubClient, lines: &[String]) -> Vec<Value> {
    let mut input = String::new();
    for line in lines {
        input.push_str(line);
        input.push('\n');
    }
    let reader = Cursor::new(input.into_bytes());
    let mut output = Vec::new();
    run_stdio_loop(reader, &mut output, client).expect("run_stdio_loop should succeed");
    let text = String::from_utf8(output).expect("utf8 mcp output");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC response line"))
        .collect()
}

fn tool_call_req(id: u64, name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    })
    .to_string()
}

fn parse_tool_json(resp: &Value) -> Value {
    assert!(
        resp.get("error").is_none(),
        "unexpected JSON-RPC error: {resp}"
    );
    let result = resp.get("result").expect("missing result");
    assert!(
        !result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "unexpected MCP tool error: {result}"
    );
    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text string");
    serde_json::from_str(text).expect("tool JSON payload")
}

#[test]
fn mcp_initialize_and_tools_list_exposes_all_10_tools() {
    let dir = TempHubDir::new("init");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    let requests = vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        })
        .to_string(),
        // Notification without `id` -> MUST NOT emit any response!
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        })
        .to_string(),
        // Malformed JSON -> -32700 Parse error, loop continues.
        "{not valid json".to_string(),
        // Unknown method -> -32601 Method not found, loop continues.
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/nonexistent"
        })
        .to_string(),
        // Final ping verifies loop stayed alive after bad lines.
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "ping"
        })
        .to_string(),
    ];

    let responses = run_lines(client, &requests);
    // 7 lines sent, 1 notification -> strictly 6 responses.
    assert_eq!(responses.len(), 6, "responses: {responses:#?}");

    // 1. initialize
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    assert!(responses[0]["result"]["capabilities"]["tools"].is_object());
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
    assert_eq!(
        responses[0]["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    // 2. ping (confirming notifications/initialized emitted no reply)
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"], json!({}));

    // 3. tools/list
    assert_eq!(responses[2]["id"], 3);
    let tools = responses[2]["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 10, "must expose exactly 10 tools");

    let expected_names: BTreeSet<&str> = [
        "lens_list_sessions",
        "lens_get_session",
        "lens_get_selected_target",
        "lens_set_picker_mode",
        "lens_get_pending",
        "lens_watch_annotations",
        "lens_acknowledge",
        "lens_resolve",
        "lens_dismiss",
        "lens_reply",
    ]
    .into_iter()
    .collect();

    let mut actual_names = BTreeSet::new();
    for tool in tools {
        let name = tool["name"].as_str().expect("tool name");
        actual_names.insert(name);
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty()),
            "tool {name} missing description"
        );
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "tool {name} schema type");
        assert!(
            schema["properties"].is_object(),
            "tool {name} schema properties"
        );
        assert!(
            schema["required"].is_array(),
            "tool {name} schema required array"
        );
    }
    assert_eq!(actual_names, expected_names);

    // 4. Parse error (-32700)
    assert_eq!(responses[3]["id"], Value::Null);
    assert_eq!(responses[3]["error"]["code"], -32700);

    // 5. Method not found (-32601)
    assert_eq!(responses[4]["id"], 4);
    assert_eq!(responses[4]["error"]["code"], -32601);

    // 6. Post-error ping still succeeds
    assert_eq!(responses[5]["id"], 5);
    assert_eq!(responses[5]["result"], json!({}));

    server.shutdown();
}

#[test]
fn mcp_all_10_tools_roundtrip_over_real_hub() {
    let dir = TempHubDir::new("roundtrip");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    // First verify lens_get_selected_target with zero sessions returns a clear non-error message.
    let empty_res = run_lines(
        client.clone(),
        &[tool_call_req(1, "lens_get_selected_target", json!({}))],
    );
    let empty_payload = parse_tool_json(&empty_res[0]);
    assert!(empty_payload["selectedTarget"].is_null());
    assert!(
        empty_payload["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "expected clear message when no sessions exist: {empty_payload}"
    );

    // Seed session, selected target, and two annotations through HubClient.
    let session = client
        .create_session(&sample_session_req("MCP Roundtrip App"))
        .expect("create session");
    client
        .set_selection(&session.id, Some(sample_target(501, "button")))
        .expect("set selection");
    let ann1 = client
        .create_annotation(&session.id, &sample_annotation_req("Fix button padding", 501))
        .expect("create ann1");
    let ann2 = client
        .create_annotation(&session.id, &sample_annotation_req("Remove stale badge", 502))
        .expect("create ann2");

    // Drive all tools through a single persistent stdio loop.
    let requests = vec![
        tool_call_req(10, "lens_list_sessions", json!({})),
        tool_call_req(11, "lens_get_session", json!({ "sessionId": session.id })),
        tool_call_req(12, "lens_set_picker_mode", json!({ "enabled": true })),
        tool_call_req(13, "lens_get_selected_target", json!({})),
        tool_call_req(
            14,
            "lens_get_pending",
            json!({ "sessionId": session.id }),
        ),
        tool_call_req(
            15,
            "lens_acknowledge",
            json!({ "annotationId": ann1.id }),
        ),
        tool_call_req(
            16,
            "lens_get_pending",
            json!({ "sessionId": session.id, "includeAcknowledged": false }),
        ),
        tool_call_req(
            17,
            "lens_get_pending",
            json!({ "sessionId": session.id, "includeAcknowledged": true }),
        ),
        tool_call_req(
            18,
            "lens_reply",
            json!({ "annotationId": ann1.id, "content": "Adjusting horizontal padding to 16px" }),
        ),
        tool_call_req(
            19,
            "lens_resolve",
            json!({ "annotationId": ann1.id, "note": "Updated button padding and verified" }),
        ),
        tool_call_req(
            20,
            "lens_dismiss",
            json!({ "annotationId": ann2.id, "note": "Badge is intentional per design spec" }),
        ),
        // Invalid transition: Dismissed -> Acknowledged MUST return isError: true without crashing loop!
        tool_call_req(
            21,
            "lens_acknowledge",
            json!({ "annotationId": ann2.id }),
        ),
        // Subsequent call proves the stdio loop survived the error cleanly.
        tool_call_req(
            22,
            "lens_get_pending",
            json!({ "sessionId": session.id, "includeAcknowledged": true }),
        ),
    ];

    let responses = run_lines(client, &requests);
    assert_eq!(responses.len(), requests.len());

    // 10: lens_list_sessions
    let list_payload = parse_tool_json(&responses[0]);
    assert_eq!(list_payload["count"], 1);
    assert_eq!(list_payload["sessions"][0]["id"], session.id);

    // 11: lens_get_session
    let detail_payload = parse_tool_json(&responses[1]);
    assert_eq!(detail_payload["session"]["id"], session.id);
    assert_eq!(detail_payload["selectedTarget"]["nodeId"], 501);
    assert_eq!(detail_payload["pickerEnabled"], false);
    assert_eq!(detail_payload["annotations"].as_array().unwrap().len(), 2);

    // 12: lens_set_picker_mode
    let picker_payload = parse_tool_json(&responses[2]);
    assert_eq!(picker_payload["sessionId"], session.id);
    assert_eq!(picker_payload["pickerEnabled"], true);

    // 13: lens_get_selected_target (resolved automatically from latest active session)
    let target_payload = parse_tool_json(&responses[3]);
    assert_eq!(target_payload["sessionId"], session.id);
    assert_eq!(target_payload["pickerEnabled"], true);
    assert_eq!(target_payload["selectedTarget"]["nodeId"], 501);
    assert!(
        target_payload["markdown"]
            .as_str()
            .is_some_and(|md| md.contains("<button>"))
    );

    // 14: lens_get_pending (both annotations pending + markdown summary included)
    let pending_payload = parse_tool_json(&responses[4]);
    assert_eq!(pending_payload["count"], 2);
    assert_eq!(pending_payload["annotations"].as_array().unwrap().len(), 2);
    let md = pending_payload["markdown"].as_str().expect("markdown field");
    assert!(md.contains("Fix button padding"));
    assert!(md.contains("Remove stale badge"));
    let second_content = responses[4]["result"]["content"][1]["text"]
        .as_str()
        .expect("second content block with markdown summary");
    assert!(second_content.contains("Fix button padding"));

    // 15: lens_acknowledge
    let ack_payload = parse_tool_json(&responses[5]);
    assert_eq!(ack_payload["id"], ann1.id);
    assert_eq!(ack_payload["status"], "acknowledged");

    // 16: lens_get_pending (includeAcknowledged=false -> only ann2)
    let pending_only = parse_tool_json(&responses[6]);
    assert_eq!(pending_only["count"], 1);
    assert_eq!(pending_only["annotations"][0]["id"], ann2.id);

    // 17: lens_get_pending (includeAcknowledged=true -> both ann1 & ann2)
    let pending_with_ack = parse_tool_json(&responses[7]);
    assert_eq!(pending_with_ack["count"], 2);

    // 18: lens_reply
    let reply_payload = parse_tool_json(&responses[8]);
    assert_eq!(reply_payload["role"], "agent");
    assert_eq!(
        reply_payload["content"],
        "Adjusting horizontal padding to 16px"
    );

    // 19: lens_resolve (with note + resolvedBy == "agent")
    let resolve_payload = parse_tool_json(&responses[9]);
    assert_eq!(resolve_payload["id"], ann1.id);
    assert_eq!(resolve_payload["status"], "resolved");
    assert_eq!(resolve_payload["resolvedBy"], "agent");
    let resolve_thread = resolve_payload["thread"].as_array().expect("thread array");
    assert_eq!(resolve_thread.len(), 2);
    assert_eq!(
        resolve_thread[1]["content"],
        "Updated button padding and verified"
    );

    // 20: lens_dismiss (with note)
    let dismiss_payload = parse_tool_json(&responses[10]);
    assert_eq!(dismiss_payload["id"], ann2.id);
    assert_eq!(dismiss_payload["status"], "dismissed");
    let dismiss_thread = dismiss_payload["thread"].as_array().expect("thread array");
    assert_eq!(dismiss_thread.len(), 1);
    assert_eq!(dismiss_thread[0]["role"], "agent");
    assert_eq!(
        dismiss_thread[0]["content"],
        "Badge is intentional per design spec"
    );

    // 21: invalid transition returns MCP CallToolResult with isError: true
    assert!(responses[11].get("error").is_none());
    assert_eq!(responses[11]["result"]["isError"], true);
    let err_text = responses[11]["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    let err_json: Value = serde_json::from_str(err_text).expect("error json");
    assert_eq!(err_json["code"], "conflict");

    // 22: loop remained healthy and returns 0 pending annotations
    let final_pending = parse_tool_json(&responses[12]);
    assert_eq!(final_pending["count"], 0);

    server.shutdown();
}

#[test]
fn mcp_watch_annotations_blocks_and_wakes_and_times_out() {
    let dir = TempHubDir::new("watch");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    let session = client
        .create_session(&sample_session_req("Watch MCP Test"))
        .expect("create session");
    let base_seq = client.health().expect("health").sequence;

    // 1. Blocking watch wakes promptly (<500ms) when an annotation arrives concurrently.
    let watch_client = client.clone();
    let watch_sid = session.id.clone();
    let start = Instant::now();
    let watch_thread = thread::spawn(move || {
        let req = tool_call_req(
            1,
            "lens_watch_annotations",
            json!({
                "sessionId": watch_sid,
                "sinceSequence": base_seq,
                "timeoutSecs": 3.0
            }),
        );
        run_lines(watch_client, &[req])
    });

    thread::sleep(Duration::from_millis(80));
    let created = client
        .create_annotation(&session.id, &sample_annotation_req("Wake MCP watch", 601))
        .expect("create annotation");

    let watch_responses = watch_thread.join().expect("join watch thread");
    let elapsed = start.elapsed();
    assert_eq!(watch_responses.len(), 1);
    let watch_payload = parse_tool_json(&watch_responses[0]);
    assert_eq!(watch_payload["timedOut"], false);
    assert!(
        elapsed < Duration::from_millis(500),
        "expected lens_watch_annotations to wake in <500ms, took {elapsed:?}"
    );
    let events = watch_payload["events"].as_array().expect("events array");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"]["type"], "annotationCreated");
    assert_eq!(events[0]["event"]["payload"]["id"], created.id);
    let next_seq = watch_payload["lastSequence"].as_u64().expect("lastSequence");
    assert!(next_seq > base_seq);

    // 2. Idle watch times out cleanly with timedOut: true.
    let t0 = Instant::now();
    let timeout_responses = run_lines(
        client,
        &[tool_call_req(
            2,
            "lens_watch_annotations",
            json!({
                "sessionId": session.id,
                "sinceSequence": next_seq,
                "timeoutSecs": 0.12
            }),
        )],
    );
    let timeout_elapsed = t0.elapsed();
    assert_eq!(timeout_responses.len(), 1);
    let timeout_payload = parse_tool_json(&timeout_responses[0]);
    assert_eq!(timeout_payload["timedOut"], true);
    assert!(
        timeout_payload["events"]
            .as_array()
            .is_some_and(|e| e.is_empty())
    );
    assert!(
        timeout_elapsed >= Duration::from_millis(90),
        "idle watch returned too early ({timeout_elapsed:?})"
    );

    server.shutdown();
}

#[test]
fn mcp_cli_binary_stdio_process_roundtrip() {
    let dir = TempHubDir::new("cli-bin");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());
    let session = client
        .create_session(&sample_session_req("Spawned CLI Session"))
        .expect("create session");

    let bin = env!("CARGO_BIN_EXE_lens");
    let mut child = Command::new(bin)
        .args([
            "mcp",
            "--url",
            &server.descriptor().base_url(),
            "--token",
            &server.descriptor().token,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `lens mcp`");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let lines = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            })
            .to_string(),
            tool_call_req(3, "lens_list_sessions", json!({})),
        ];
        for line in &lines {
            writeln!(stdin, "{line}").expect("write line to lens mcp");
        }
        stdin.flush().expect("flush stdin");
        // Drop stdin -> EOF triggers clean exit(0).
    }

    let output = child.wait_with_output().expect("wait on lens mcp");
    assert!(
        output.status.success(),
        "lens mcp exited non-zero: {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0));

    let stdout_text = String::from_utf8(output.stdout).expect("utf8 stdout");
    let responses: Vec<Value> = stdout_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC line"))
        .collect();

    assert_eq!(responses.len(), 3, "got: {responses:#?}");
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"]["tools"].as_array().unwrap().len(), 10);
    assert_eq!(responses[2]["id"], 3);
    let sessions_payload = parse_tool_json(&responses[2]);
    assert_eq!(sessions_payload["count"], 1);
    assert_eq!(sessions_payload["sessions"][0]["id"], session.id);

    server.shutdown();
}

#[test]
fn mcp_cli_auto_hub_starts_and_shuts_down_on_eof() {
    let dir = TempHubDir::new("auto-hub");
    let dir_arg = dir.path().to_string_lossy().into_owned();
    let hub_json_path = dir.path().join(HUB_DESCRIPTOR_FILE);
    assert!(!hub_json_path.exists());

    let bin = env!("CARGO_BIN_EXE_lens");
    let mut child = Command::new(bin)
        .args(["mcp", "--dir", &dir_arg, "--auto-hub"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `lens mcp --auto-hub`");

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);

    // Send initialize and read live response interactively before EOF.
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" })
    )
    .expect("write initialize");
    stdin.flush().expect("flush");

    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).expect("read initialize response");
    let init_resp: Value = serde_json::from_str(&resp_line).expect("parse init");
    assert_eq!(init_resp["id"], 1);
    assert!(
        hub_json_path.exists(),
        "auto-hub must write hub.json while active"
    );

    // Query lens_list_sessions against the embedded Hub.
    writeln!(stdin, "{}", tool_call_req(2, "lens_list_sessions", json!({})))
        .expect("write list_sessions");
    stdin.flush().expect("flush");
    resp_line.clear();
    reader
        .read_line(&mut resp_line)
        .expect("read list_sessions response");
    let list_resp: Value = serde_json::from_str(&resp_line).expect("parse list");
    let list_payload = parse_tool_json(&list_resp);
    assert_eq!(list_payload["count"], 0);

    // Close stdin -> embedded Hub must shut down cleanly and remove hub.json.
    drop(stdin);
    let status = child.wait().expect("wait for lens mcp --auto-hub");
    assert_eq!(status.code(), Some(0));
    assert!(
        !hub_json_path.exists(),
        "auto-hub must remove hub.json on clean EOF shutdown"
    );
}
