use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use blitz_dom::{Document, DocumentConfig};
use blitz_traits::shell::{ColorScheme, Viewport};
use dioxus::prelude::*;
use dioxus_native_dom::DioxusDocument;
use lens_hub::{CreateAnnotationRequest, CreateSessionRequest, HubClient, HubConfig, HubServer};
use lenscore::{AnnotationIntent, AnnotationSeverity, SourceLocation, SurfaceKind};
use lensoxus::blitz::extract_target_descriptor;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn test_doc_config(width: u32, height: u32) -> DocumentConfig {
    DocumentConfig {
        viewport: Some(Viewport::new(width, height, 1.0, ColorScheme::Light)),
        ..Default::default()
    }
}

fn temp_hub_dir(label: &str) -> PathBuf {
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lensoxus-src-loc-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[component]
fn ActionToolbar() -> Element {
    rsx! {
        div {
            id: "dx-toolbar",
            "data-dx-component": "demo_app::toolbar::ActionToolbar::__DioxusComp1",
            "data-dx-source": "src/ui/toolbar.rs:30:9",
            style: "position: absolute; left: 20px; top: 20px; width: 260px; height: 90px;",

            button {
                id: "dx-btn",
                "data-dx-source": "src/ui/toolbar.rs:42:13",
                style: "width: 140px; height: 40px;",
                "Primary Action"
            }
        }
    }
}

#[component]
fn LegacyFallbackPanel() -> Element {
    rsx! {
        section {
            id: "legacy-panel",
            "data-lens-component": "LegacyPanel",
            "data-lens-source": "src/legacy/panel.rs:64:5",
            style: "position: absolute; left: 20px; top: 140px; width: 260px; height: 90px;",

            button {
                id: "lens-fallback-btn",
                "data-lens-source": "src/legacy/panel.rs:88:9",
                "data-lens-component": "LegacyButton",
                style: "width: 160px; height: 40px;",
                "Legacy Fallback"
            }
        }
    }
}

#[component]
fn WindowsDrivePrecedencePanel() -> Element {
    rsx! {
        div {
            id: "win-panel",
            "data-dx-component": "win_app::WinHost::__DioxusComp2",
            "data-lens-component": "IgnoredLegacyHost",
            style: "position: absolute; left: 20px; top: 260px; width: 260px; height: 90px;",

            button {
                id: "win-btn",
                "data-dx-source": r"C:\app\ui.rs:77:4",
                "data-lens-source": "src/should_not_win.rs:1:1",
                "data-dx-component": "win_app::WinButton::__DioxusComp3",
                "data-lens-component": "IgnoredLegacyButton",
                style: "width: 160px; height: 40px;",
                "Windows Path Button"
            }
        }
    }
}

#[component]
fn SourceLocationApp() -> Element {
    rsx! {
        main {
            id: "app-shell",
            "data-dx-component": "demo_app::AppShell::__DioxusComp0",
            style: "position: relative; width: 640px; height: 480px; margin: 0; padding: 0;",
            ActionToolbar {}
            LegacyFallbackPanel {}
            WindowsDrivePrecedencePanel {}
        }
    }
}

#[test]
fn blitz_dom_source_location_extraction_hub_json_and_markdown_roundtrip() {
    let mut doc = DioxusDocument::new(
        VirtualDom::new(SourceLocationApp),
        test_doc_config(640, 480),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let (dx_desc, fallback_desc, win_desc) = {
        let base = doc.inner();
        let dx_id = base.get_element_by_id("dx-btn").expect("#dx-btn");
        let fb_id = base
            .get_element_by_id("lens-fallback-btn")
            .expect("#lens-fallback-btn");
        let win_id = base.get_element_by_id("win-btn").expect("#win-btn");
        (
            extract_target_descriptor(&base, "native-source-loc", dx_id)
                .expect("dx-btn descriptor"),
            extract_target_descriptor(&base, "native-source-loc", fb_id)
                .expect("lens-fallback-btn descriptor"),
            extract_target_descriptor(&base, "native-source-loc", win_id)
                .expect("win-btn descriptor"),
        )
    };

    assert_eq!(
        dx_desc.source_location,
        Some(SourceLocation {
            file: "src/ui/toolbar.rs".to_string(),
            line: 42,
            column: Some(13),
            component_stack: vec!["AppShell".to_string(), "ActionToolbar".to_string()],
        })
    );

    assert_eq!(
        fallback_desc.source_location,
        Some(SourceLocation {
            file: "src/legacy/panel.rs".to_string(),
            line: 88,
            column: Some(9),
            component_stack: vec![
                "AppShell".to_string(),
                "LegacyPanel".to_string(),
                "LegacyButton".to_string(),
            ],
        })
    );

    assert_eq!(
        win_desc.source_location,
        Some(SourceLocation {
            file: "C:/app/ui.rs".to_string(),
            line: 77,
            column: Some(4),
            component_stack: vec![
                "AppShell".to_string(),
                "WinHost".to_string(),
                "WinButton".to_string(),
            ],
        })
    );

    // Roundtrip all 3 descriptors through ephemeral HubServer -> JSON -> Markdown.
    let hub_dir = temp_hub_dir("roundtrip");
    std::fs::create_dir_all(&hub_dir).expect("create isolated temp hub dir");
    let server = HubServer::start(HubConfig::ephemeral(hub_dir.clone()))
        .expect("start ephemeral HubServer");
    let client = HubClient::discover(Some(&hub_dir)).expect("discover HubServer");

    let session = client
        .create_session(&CreateSessionRequest {
            id: None,
            title: "Native Source Location E2E".to_string(),
            surface_kind: SurfaceKind::BlitzDom,
            host_pid: Some(std::process::id()),
            url_or_window: "native://source-location-test".to_string(),
        })
        .expect("create session");

    let created_dx = client
        .create_annotation(
            &session.id,
            &CreateAnnotationRequest {
                id: None,
                target: dx_desc.clone(),
                pin_offset: [0.5, 0.5],
                comment: "Verify data-dx-* source location".to_string(),
                intent: AnnotationIntent::Fix,
                severity: AnnotationSeverity::Important,
                screenshot_path: None,
            },
        )
        .expect("create dx annotation");

    let created_fb = client
        .create_annotation(
            &session.id,
            &CreateAnnotationRequest {
                id: None,
                target: fallback_desc.clone(),
                pin_offset: [0.5, 0.5],
                comment: "Verify data-lens-* fallback".to_string(),
                intent: AnnotationIntent::Question,
                severity: AnnotationSeverity::Suggestion,
                screenshot_path: None,
            },
        )
        .expect("create fallback annotation");

    let created_win = client
        .create_annotation(
            &session.id,
            &CreateAnnotationRequest {
                id: None,
                target: win_desc.clone(),
                pin_offset: [0.5, 0.5],
                comment: "Verify Windows drive colon normalization".to_string(),
                intent: AnnotationIntent::Change,
                severity: AnnotationSeverity::Blocking,
                screenshot_path: None,
            },
        )
        .expect("create windows path annotation");

    let pending = client
        .list_pending(Some(&session.id), false)
        .expect("list pending annotations");
    assert_eq!(pending.len(), 3);

    let fetched_dx = pending
        .iter()
        .find(|a| a.id == created_dx.id)
        .expect("fetched dx annotation");
    let fetched_fb = pending
        .iter()
        .find(|a| a.id == created_fb.id)
        .expect("fetched fallback annotation");
    let fetched_win = pending
        .iter()
        .find(|a| a.id == created_win.id)
        .expect("fetched windows annotation");

    assert_eq!(fetched_dx.target.source_location, dx_desc.source_location);
    assert_eq!(
        fetched_fb.target.source_location,
        fallback_desc.source_location
    );
    assert_eq!(fetched_win.target.source_location, win_desc.source_location);

    // Verify camelCase JSON wire contract (`sourceLocation` + `componentStack`).
    let dx_json = serde_json::to_value(fetched_dx).expect("serialize annotation to json");
    let src_json = &dx_json["target"]["sourceLocation"];
    assert_eq!(src_json["file"], "src/ui/toolbar.rs");
    assert_eq!(src_json["line"], 42);
    assert_eq!(src_json["column"], 13);
    assert_eq!(
        src_json["componentStack"],
        serde_json::json!(["AppShell", "ActionToolbar"])
    );

    // Verify lenscore::format Markdown output renders file:line:column and component_stack.
    let dx_md = fetched_dx.format_markdown();
    assert!(
        dx_md.contains("- **Source**: `src/ui/toolbar.rs:42:13`"),
        "expected dx source line in markdown:\n{dx_md}"
    );
    assert!(
        dx_md.contains("- **Components**: `AppShell` > `ActionToolbar`"),
        "expected dx component stack in markdown:\n{dx_md}"
    );

    let fb_md = fetched_fb.format_markdown();
    assert!(
        fb_md.contains("- **Source**: `src/legacy/panel.rs:88:9`"),
        "expected fallback source line in markdown:\n{fb_md}"
    );
    assert!(
        fb_md.contains("- **Components**: `AppShell` > `LegacyPanel` > `LegacyButton`"),
        "expected fallback component stack in markdown:\n{fb_md}"
    );

    let win_md = fetched_win.format_markdown();
    assert!(
        win_md.contains("- **Source**: `C:/app/ui.rs:77:4`"),
        "expected normalized Windows drive path in markdown:\n{win_md}"
    );
    assert!(
        win_md.contains("- **Components**: `AppShell` > `WinHost` > `WinButton`"),
        "expected Windows precedence component stack in markdown:\n{win_md}"
    );

    drop(server);
    let _ = std::fs::remove_dir_all(&hub_dir);
}
