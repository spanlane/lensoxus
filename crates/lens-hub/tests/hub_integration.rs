#![cfg(all(feature = "server", feature = "client"))]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lens_hub::{
    AddThreadMessageRequest, CreateAnnotationRequest, CreateSessionRequest, HUB_DESCRIPTOR_FILE,
    HubClient, HubConfig, HubError, HubServer, STORE_FILE, UpdateAnnotationRequest, discover_hub,
};
use lenscore::{
    Annotation, AnnotationIntent, AnnotationSeverity, AnnotationStatus, BorderRadii, LensEvent,
    LensEventEnvelope, MessageRole, Rect, Session, SurfaceKind, TargetDescriptor, ThreadMessage,
};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempHubDir {
    path: PathBuf,
}

impl TempHubDir {
    fn new(label: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lens-hub-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp hub test dir");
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
    metadata.insert("testKey".to_string(), "testVal".to_string());
    TargetDescriptor {
        surface_id: "main-window".to_string(),
        surface_kind: SurfaceKind::BlitzDom,
        node_id,
        dom_id: Some(format!("el-{node_id}")),
        tag: tag.to_string(),
        role: Some("button".to_string()),
        classes: vec!["btn".to_string(), "primary".to_string()],
        text_preview: Some("Submit".to_string()),
        selector: Some(format!("{tag}#el-{node_id}")),
        ancestor_path: vec!["body".to_string(), "main".to_string()],
        bounds: Rect::new(10.0, 20.0, 120.0, 40.0),
        border_radii: BorderRadii::uniform(6.0),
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
        url_or_window: "window://demo".to_string(),
    }
}

fn sample_annotation_req(comment: &str, node_id: u64) -> CreateAnnotationRequest {
    CreateAnnotationRequest {
        id: None,
        target: sample_target(node_id, "button"),
        pin_offset: [0.5, 0.5],
        comment: comment.to_string(),
        intent: AnnotationIntent::Fix,
        severity: AnnotationSeverity::Important,
        screenshot_path: None,
    }
}

fn raw_http_request(addr: std::net::SocketAddr, raw: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set_read_timeout");
    stream.write_all(raw.as_bytes()).expect("write raw req");
    stream.flush().expect("flush");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

#[test]
fn fm_2_1_auth_and_loopback_isolation() {
    let dir = TempHubDir::new("fm21");

    // Non-loopback host MUST be rejected.
    let non_loopback = HubServer::start(HubConfig {
        host: "0.0.0.0".to_string(),
        port: 0,
        dir: Some(dir.path().to_path_buf()),
        ..HubConfig::default()
    });
    assert!(
        non_loopback.is_err(),
        "HubServer must refuse binding non-loopback 0.0.0.0"
    );

    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    assert_eq!(server.addr().ip().to_string(), "127.0.0.1");

    let desc = discover_hub(Some(dir.path())).expect("discover hub.json");
    assert_eq!(&desc, server.descriptor());
    assert!(
        desc.token.len() >= 32 && desc.token.chars().all(|c| c.is_ascii_hexdigit()),
        "token must be >= 32 hex chars, got '{}'",
        desc.token
    );

    // Unix permissions: dir 0o700, hub.json 0o600, store.jsonl 0o600.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        let hub_mode = fs::metadata(dir.path().join(HUB_DESCRIPTOR_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let store_mode = fs::metadata(dir.path().join(STORE_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "hub dir must be 0o700");
        assert_eq!(hub_mode, 0o600, "hub.json must be 0o600");
        assert_eq!(store_mode, 0o600, "store.jsonl must be 0o600");
    }

    // GET /health works WITHOUT token.
    let no_token_client = HubClient::new(desc.base_url(), "");
    let health = no_token_client.health().expect("GET /health must be open");
    assert_eq!(health.protocol_version, lenscore::PROTOCOL_VERSION);
    assert_eq!(health.pid, std::process::id());

    // Missing token returns 401 on protected routes.
    let err = no_token_client
        .list_sessions()
        .expect_err("GET /sessions without token must fail");
    assert!(
        matches!(err, HubError::Unauthorized(_)),
        "expected Unauthorized, got {err:?}"
    );

    // Wrong token returns 401 on protected routes.
    let wrong_client = HubClient::new(desc.base_url(), "deadbeef_wrong_token");
    assert!(matches!(
        wrong_client.list_sessions(),
        Err(HubError::Unauthorized(_))
    ));
    assert!(matches!(
        wrong_client.list_pending(None, false),
        Err(HubError::Unauthorized(_))
    ));
    assert!(matches!(
        wrong_client.watch(0, None, Duration::from_millis(10)),
        Err(HubError::Unauthorized(_))
    ));
    assert!(matches!(
        wrong_client.subscribe_events(0, None, Arc::new(AtomicBool::new(false)), |_| true),
        Err(HubError::Unauthorized(_))
    ));

    // CORS: allowed for localhost / 127.0.0.1, omitted for external / spoofed origins.
    let ok_cors = raw_http_request(
        server.addr(),
        "OPTIONS /sessions HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost:8080\r\nConnection: close\r\n\r\n",
    );
    assert!(ok_cors.starts_with("HTTP/1.1 204"));
    assert!(ok_cors.contains("Access-Control-Allow-Origin: http://localhost:8080"));

    let ok_cors_ip = raw_http_request(
        server.addr(),
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://127.0.0.1:4443\r\nConnection: close\r\n\r\n",
    );
    assert!(ok_cors_ip.starts_with("HTTP/1.1 200"));
    assert!(ok_cors_ip.contains("Access-Control-Allow-Origin: https://127.0.0.1:4443"));

    let bad_cors = raw_http_request(
        server.addr(),
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost.evil.com\r\nConnection: close\r\n\r\n",
    );
    assert!(bad_cors.starts_with("HTTP/1.1 200"));
    assert!(!bad_cors.contains("Access-Control-Allow-Origin"));

    let external_cors = raw_http_request(
        server.addr(),
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://example.com\r\nConnection: close\r\n\r\n",
    );
    assert!(!external_cors.contains("Access-Control-Allow-Origin"));

    server.shutdown();
}

#[test]
fn fm_2_2_monotonic_sequence_and_sse_replay() {
    let dir = TempHubDir::new("fm22");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    // Emit 4 events: seq 1 (SessionCreated), seq 2..4 (AnnotationCreated x3).
    let session = client
        .create_session(&sample_session_req("SSE Replay Test"))
        .expect("create session");
    let _a1 = client
        .create_annotation(&session.id, &sample_annotation_req("first issue", 101))
        .expect("ann 1");
    let _a2 = client
        .create_annotation(&session.id, &sample_annotation_req("second issue", 102))
        .expect("ann 2");
    let _a3 = client
        .create_annotation(&session.id, &sample_annotation_req("third issue", 103))
        .expect("ann 3");

    // Verify `?token=` query-param authentication also works for browser EventSource SSE.
    {
        let mut raw_stream =
            TcpStream::connect_timeout(&server.addr(), Duration::from_secs(2)).unwrap();
        raw_stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let req = format!(
            "GET /events?since=3&token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            server.descriptor().token
        );
        raw_stream.write_all(req.as_bytes()).unwrap();
        let mut text = String::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(2);
        while !text.contains("id: 4\nevent: lens\ndata: ") && Instant::now() < deadline {
            match raw_stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(e) => panic!("read SSE response failed: {e}"),
            }
        }
        assert!(text.starts_with("HTTP/1.1 200 OK"), "got: {text}");
        assert!(text.contains("Content-Type: text/event-stream"), "got: {text}");
        assert!(
            text.contains("id: 4\nevent: lens\ndata: "),
            "expected SSE event id 4, got: {text}"
        );
    }

    // Subscribe via HubClient with since=2 -> expect replay of seq 3, 4 then live seq 5.
    let received: Arc<(Mutex<Vec<LensEventEnvelope>>, Condvar)> =
        Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let cancel = Arc::new(AtomicBool::new(false));

    let sub_client = client.clone();
    let sub_received = Arc::clone(&received);
    let sub_cancel = Arc::clone(&cancel);
    let sub_thread = thread::spawn(move || {
        sub_client
            .subscribe_events(2, None, sub_cancel, |env| {
                let (lock, cv) = &*sub_received;
                let mut guard = lock.lock().unwrap();
                guard.push(env);
                let count = guard.len();
                cv.notify_all();
                count < 3
            })
            .expect("subscribe_events");
    });

    // Wait for initial replay of sequences 3 and 4.
    {
        let (lock, cv) = &*received;
        let mut guard = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while guard.len() < 2 {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for SSE replay");
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        assert_eq!(guard[0].sequence, 3);
        assert_eq!(guard[1].sequence, 4);
    }

    // Emit live event (seq 5) and confirm immediate live SSE delivery.
    let _a4 = client
        .create_annotation(&session.id, &sample_annotation_req("fourth live issue", 104))
        .expect("ann 4");

    {
        let (lock, cv) = &*received;
        let mut guard = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while guard.len() < 3 {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for live SSE event");
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        let seqs: Vec<u64> = guard.iter().map(|e| e.sequence).collect();
        assert_eq!(seqs, vec![3, 4, 5], "strict monotonic sequence without gaps/dupes");
    }

    cancel.store(true, Ordering::Relaxed);
    sub_thread.join().expect("join sse subscriber");
    server.shutdown();
}

#[test]
fn fm_2_3_persistence_and_restart_recovery() {
    let dir = TempHubDir::new("fm23");

    let (session_id, ann_id, prev_max_seq) = {
        let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
            .expect("start hub #1");
        let client = HubClient::from_descriptor(server.descriptor());

        let session = client
            .create_session(&sample_session_req("Persist Session"))
            .expect("create session");
        client
            .set_selection(&session.id, Some(sample_target(77, "section")))
            .expect("set selection");
        client.set_picker(&session.id, true).expect("set picker");

        let ann = client
            .create_annotation(&session.id, &sample_annotation_req("Fix spacing", 77))
            .expect("create annotation");
        let _msg = client
            .reply_annotation(&ann.id, MessageRole::Agent, "Investigating padding")
            .expect("reply");
        let acked = client.ack_annotation(&ann.id).expect("ack");
        assert_eq!(acked.status, AnnotationStatus::Acknowledged);

        let health = client.health().expect("health");
        assert_eq!(health.sequence, 6);
        server.shutdown();
        (session.id, ann.id, health.sequence)
    };

    // Simulate a crash mid-write by appending a truncated trailing line to store.jsonl.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.path().join(STORE_FILE))
            .expect("open store.jsonl");
        f.write_all(b"{\"protocolVersion\":1,\"sequence\":999,\"truncated")
            .expect("append truncated tail");
        f.flush().unwrap();
    }

    // Restart new Hub over the exact same directory / store.jsonl.
    let server2 = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start hub #2");
    let client2 = HubClient::from_descriptor(server2.descriptor());

    let sessions = client2.list_sessions().expect("list sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session_id);

    let detail = client2.get_session(&session_id).expect("get session detail");
    assert!(detail.picker_enabled, "picker mode must survive restart");
    assert_eq!(
        detail.selected_target.as_ref().map(|t| t.node_id),
        Some(77),
        "selected target must survive restart"
    );
    assert_eq!(detail.annotations.len(), 1);
    assert_eq!(detail.annotations[0].id, ann_id);
    assert_eq!(detail.annotations[0].status, AnnotationStatus::Acknowledged);
    assert_eq!(detail.annotations[0].thread.len(), 1);
    assert_eq!(detail.annotations[0].thread[0].content, "Investigating padding");

    // Next created event MUST have sequence > prev_max_seq.
    let ann2 = client2
        .create_annotation(&session_id, &sample_annotation_req("Post-restart note", 88))
        .expect("create annotation after restart");
    let watch = client2
        .watch(prev_max_seq, Some(&session_id), Duration::from_millis(50))
        .expect("watch post-restart");
    assert!(!watch.timed_out);
    assert_eq!(watch.events.len(), 1);
    assert!(
        watch.events[0].sequence > prev_max_seq,
        "expected sequence > {prev_max_seq}, got {}",
        watch.events[0].sequence
    );
    assert_eq!(watch.events[0].sequence, prev_max_seq + 1);
    match &watch.events[0].event {
        LensEvent::AnnotationCreated(a) => assert_eq!(a.id, ann2.id),
        other => panic!("expected AnnotationCreated, got {other:?}"),
    }

    server2.shutdown();
}

#[test]
fn fm_2_4_blocking_watch_and_timeout() {
    let dir = TempHubDir::new("fm24");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    let session = client
        .create_session(&sample_session_req("Watch Blocking Test"))
        .expect("create session");
    let base_seq = client.health().unwrap().sequence;

    // Spawn blocking watch with 2s timeout, post annotation after 80ms -> wakes promptly (<500ms).
    let watch_client = client.clone();
    let watch_sid = session.id.clone();
    let start = Instant::now();
    let handle = thread::spawn(move || {
        watch_client
            .watch(base_seq, Some(&watch_sid), Duration::from_secs(2))
            .expect("blocking watch")
    });

    thread::sleep(Duration::from_millis(80));
    let created = client
        .create_annotation(&session.id, &sample_annotation_req("Wake watch now", 201))
        .expect("create annotation");

    let watch_resp = handle.join().expect("join watch thread");
    let elapsed = start.elapsed();
    assert!(
        !watch_resp.timed_out,
        "watch must wake with event instead of timing out"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "watch should wake immediately on condvar notify (took {elapsed:?})"
    );
    assert_eq!(watch_resp.events.len(), 1);
    match &watch_resp.events[0].event {
        LensEvent::AnnotationCreated(a) => assert_eq!(a.id, created.id),
        other => panic!("expected AnnotationCreated, got {other:?}"),
    }

    // Now watch with 120ms timeout and no events -> clean timeout with timed_out == true.
    let t0 = Instant::now();
    let empty_resp = client
        .watch(
            watch_resp.last_sequence,
            Some(&session.id),
            Duration::from_millis(120),
        )
        .expect("timeout watch");
    let timeout_elapsed = t0.elapsed();
    assert!(empty_resp.timed_out);
    assert!(empty_resp.events.is_empty());
    assert!(
        timeout_elapsed >= Duration::from_millis(100),
        "watch returned too early ({timeout_elapsed:?})"
    );

    server.shutdown();
}

#[test]
fn fm_2_5_bidirectional_agent_ack_reply_resolve_and_invalid_transition() {
    let dir = TempHubDir::new("fm25");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    let session = client
        .create_session(&sample_session_req("Bidirectional Flow"))
        .expect("create session");

    // Empty comment must fail with 400 BadRequest.
    let empty_err = client
        .create_annotation(&session.id, &sample_annotation_req("   ", 301))
        .expect_err("empty comment must fail");
    assert!(
        matches!(empty_err, HubError::BadRequest(_)),
        "expected BadRequest, got {empty_err:?}"
    );

    let ann = client
        .create_annotation(&session.id, &sample_annotation_req("Align button icon", 301))
        .expect("create annotation");
    let start_seq = client.health().unwrap().sequence;

    // Subscribe to SSE from `start_seq` to verify ordered event delivery for ack -> reply -> resolve.
    let captured: Arc<(Mutex<Vec<LensEventEnvelope>>, Condvar)> =
        Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let cancel = Arc::new(AtomicBool::new(false));
    let sub_client = client.clone();
    let sub_captured = Arc::clone(&captured);
    let sub_cancel = Arc::clone(&cancel);
    let sub_sid = session.id.clone();

    let sub_thread = thread::spawn(move || {
        sub_client
            .subscribe_events(start_seq, Some(&sub_sid), sub_cancel, |env| {
                let (lock, cv) = &*sub_captured;
                let mut guard = lock.lock().unwrap();
                guard.push(env);
                let count = guard.len();
                cv.notify_all();
                count < 3
            })
            .expect("subscribe_events");
    });

    // Execute ack -> reply -> resolve.
    let acked = client.ack_annotation(&ann.id).expect("ack");
    assert_eq!(acked.status, AnnotationStatus::Acknowledged);

    let reply = client
        .reply_annotation(&ann.id, MessageRole::Agent, "Centered flex alignment")
        .expect("reply");
    assert_eq!(reply.role, MessageRole::Agent);

    let resolved = client
        .resolve_annotation(&ann.id, None, MessageRole::Agent)
        .expect("resolve");
    assert_eq!(resolved.status, AnnotationStatus::Resolved);
    assert_eq!(resolved.resolved_by, Some(MessageRole::Agent));

    // Wait for all 3 SSE events.
    {
        let (lock, cv) = &*captured;
        let mut guard = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while guard.len() < 3 {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for ack/reply/resolve SSE events");
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }

        assert!(matches!(
            &guard[0].event,
            LensEvent::AnnotationUpdated(a) if a.id == ann.id && a.status == AnnotationStatus::Acknowledged
        ));
        assert!(matches!(
            &guard[1].event,
            LensEvent::ThreadMessageAdded { annotation_id, message }
                if annotation_id == &ann.id && message.content == "Centered flex alignment"
        ));
        assert!(matches!(
            &guard[2].event,
            LensEvent::AnnotationUpdated(a)
                if a.id == ann.id
                    && a.status == AnnotationStatus::Resolved
                    && a.resolved_by == Some(MessageRole::Agent)
        ));
    }

    cancel.store(true, Ordering::Relaxed);
    sub_thread.join().expect("join sse subscriber");

    // Verify invalid transition: Dismissed -> Acknowledged MUST fail with HTTP 409 Conflict.
    let ann2 = client
        .create_annotation(&session.id, &sample_annotation_req("Second note", 302))
        .expect("create ann2");
    let dismissed = client
        .dismiss_annotation(&ann2.id, None, MessageRole::Agent)
        .expect("dismiss ann2");
    assert_eq!(dismissed.status, AnnotationStatus::Dismissed);

    let invalid_err = client
        .update_annotation(
            &ann2.id,
            &UpdateAnnotationRequest {
                status: Some(AnnotationStatus::Acknowledged),
                ..Default::default()
            },
        )
        .expect_err("Dismissed -> Acknowledged must fail with 409");
    assert!(
        matches!(invalid_err, HubError::Conflict(_)),
        "expected Conflict (HTTP 409), got {invalid_err:?}"
    );
    assert_eq!(invalid_err.status_code(), 409);

    // Delete works and returns 404 on second delete.
    let del = client.delete_annotation(&ann2.id).expect("delete ann2");
    assert!(del.deleted);
    assert!(matches!(
        client.delete_annotation(&ann2.id),
        Err(HubError::NotFound(_))
    ));

    // Adding thread message to deleted annotation fails with 404.
    assert!(matches!(
        client.add_thread_message(
            &ann2.id,
            &AddThreadMessageRequest {
                id: None,
                role: MessageRole::Human,
                content: "hello".to_string(),
            }
        ),
        Err(HubError::NotFound(_))
    ));

    server.shutdown();
}

#[test]
fn cli_binary_roundtrip() {
    let dir = TempHubDir::new("cli");
    let server = HubServer::start(HubConfig::ephemeral(dir.path().to_path_buf()))
        .expect("start ephemeral hub");
    let client = HubClient::from_descriptor(server.descriptor());

    let session = client
        .create_session(&sample_session_req("CLI Roundtrip Session"))
        .expect("create session");
    client
        .set_selection(&session.id, Some(sample_target(401, "header")))
        .expect("set selection");
    let ann = client
        .create_annotation(&session.id, &sample_annotation_req("Fix header contrast", 401))
        .expect("create annotation");

    let bin = env!("CARGO_BIN_EXE_lens");
    let dir_arg = dir.path().to_string_lossy().into_owned();

    let run_cli = |args: &[&str]| -> String {
        let out = Command::new(bin)
            .args(args)
            .output()
            .expect("spawn lens cli");
        assert!(
            out.status.success(),
            "lens {:?} failed (code={:?})\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8 stdout")
    };

    // `lens sessions`
    let sessions_json = run_cli(&["sessions", "--dir", &dir_arg]);
    let sessions: Vec<Session> = serde_json::from_str(&sessions_json).expect("parse sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session.id);

    // `lens selected`
    let selected_json = run_cli(&["selected", "--session", &session.id, "--dir", &dir_arg]);
    let selected_val: serde_json::Value =
        serde_json::from_str(&selected_json).expect("parse selected");
    assert_eq!(selected_val["sessionId"], session.id);
    assert_eq!(selected_val["selectedTarget"]["nodeId"], 401);

    // `lens picker on`
    let picker_json = run_cli(&["picker", "on", "--session", &session.id, "--dir", &dir_arg]);
    let picker_val: serde_json::Value = serde_json::from_str(&picker_json).expect("parse picker");
    assert_eq!(picker_val["pickerEnabled"], true);

    // `lens pending`
    let pending_json = run_cli(&["pending", "--session", &session.id, "--dir", &dir_arg]);
    let pending: Vec<Annotation> = serde_json::from_str(&pending_json).expect("parse pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, ann.id);

    // `lens ack <ID>`
    let ack_json = run_cli(&["ack", &ann.id, "--dir", &dir_arg]);
    let acked: Annotation = serde_json::from_str(&ack_json).expect("parse ack");
    assert_eq!(acked.status, AnnotationStatus::Acknowledged);

    // `lens reply <ID> <TEXT>`
    let reply_json = run_cli(&["reply", &ann.id, "Increased contrast to 7:1", "--dir", &dir_arg]);
    let msg: ThreadMessage = serde_json::from_str(&reply_json).expect("parse reply");
    assert_eq!(msg.role, MessageRole::Agent);
    assert_eq!(msg.content, "Increased contrast to 7:1");

    // `lens resolve <ID> --note <TEXT>`
    let resolve_json = run_cli(&[
        "resolve",
        &ann.id,
        "--note",
        "Verified in Blitz",
        "--dir",
        &dir_arg,
    ]);
    let resolved: Annotation = serde_json::from_str(&resolve_json).expect("parse resolve");
    assert_eq!(resolved.status, AnnotationStatus::Resolved);
    assert_eq!(resolved.resolved_by, Some(MessageRole::Agent));

    // `lens pending` should now be empty!
    let pending_after_json = run_cli(&["pending", "--session", &session.id, "--dir", &dir_arg]);
    let pending_after: Vec<Annotation> =
        serde_json::from_str(&pending_after_json).expect("parse pending after");
    assert!(pending_after.is_empty());

    // `lens watch --since 999999 --timeout 0.05` returns timedOut == true with exit 0.
    let watch_json = run_cli(&[
        "watch",
        "--since",
        "999999",
        "--timeout",
        "0.05",
        "--dir",
        &dir_arg,
    ]);
    let watch_val: serde_json::Value = serde_json::from_str(&watch_json).expect("parse watch");
    assert_eq!(watch_val["timedOut"], true);

    // `lens mcp` exits cleanly (code 0) on immediate stdin EOF when Hub is discoverable.
    let mcp_out = Command::new(bin)
        .args(["mcp", "--dir", &dir_arg])
        .output()
        .expect("spawn lens mcp");
    assert!(
        mcp_out.status.success(),
        "expected lens mcp to exit 0 on EOF, stderr: {}",
        String::from_utf8_lossy(&mcp_out.stderr)
    );
    assert!(mcp_out.stdout.is_empty());

    server.shutdown();
}
