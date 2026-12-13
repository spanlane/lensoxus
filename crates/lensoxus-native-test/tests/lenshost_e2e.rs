use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use blitz_dom::{BaseDocument, Document, DocumentConfig, NodeId};
use blitz_traits::events::{
    BlitzKeyEvent, BlitzPointerEvent, BlitzPointerId, KeyState, MouseEventButton, MouseEventButtons,
    Point, PointerCoords, PointerDetails, UiEvent, UiEventData,
};
use dioxus::html::input_data::keyboard_types::{Code, Key, Location, Modifiers, NamedKey};
use blitz_traits::shell::{ColorScheme, Viewport};
use dioxus::prelude::*;
use dioxus_native_dom::DioxusDocument;
use lens_hub::{HubClient, HubConfig, HubServer};
use lenscore::{AnnotationStatus, MessageRole, Rect, SurfaceKind};
use lensoxus::blitz::{
    LENS_OVERLAY_ATTR, find_overlay_root, resolve_node_viewport_rect,
};
use lensoxus::{
    HubCommand, HubSyncConfig, HubSyncWorker, LensController, LensHost, LensHostConfig,
    NativeEscapeDedup, compute_popover_position,
};

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn test_doc_config(width: u32, height: u32) -> DocumentConfig {
    DocumentConfig {
        viewport: Some(Viewport::new(width, height, 1.0, ColorScheme::Light)),
        ..Default::default()
    }
}

fn pointer_event(
    x: f32,
    y: f32,
    button: MouseEventButton,
    buttons: MouseEventButtons,
) -> BlitzPointerEvent {
    BlitzPointerEvent {
        id: BlitzPointerId::MOUSE,
        is_primary: true,
        coords: PointerCoords {
            page_x: x,
            page_y: y,
            screen_x: x,
            screen_y: y,
            client_x: x,
            client_y: y,
        },
        button,
        buttons,
        mods: Default::default(),
        details: PointerDetails::default(),
        element: Point::default(),
        active_pointers: Default::default(),
    }
}

fn find_by_overlay_role(doc: &BaseDocument, role: &str) -> Option<NodeId> {
    blitz_dom::traversal::TreeTraverser::new(doc).find(|&id| {
        doc.get_node(id).is_some_and(|node| {
            node.is_element()
                && node.attrs().is_some_and(|attrs| {
                    attrs
                        .iter()
                        .any(|a| &*a.name.local == LENS_OVERLAY_ATTR && a.value == role)
                })
        })
    })
}

fn temp_hub_dir(label: &str) -> PathBuf {
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lensoxus-e2e-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn rect_distance_l1(a: Rect, b: Rect) -> f32 {
    (a.x - b.x).abs()
        + (a.y - b.y).abs()
        + (a.width - b.width).abs()
        + (a.height - b.height).abs()
}

#[component]
fn three_boxes_app() -> Element {
    rsx! {
        div {
            style: "position: relative; width: 800px; height: 600px; margin: 0; padding: 0;",
            div {
                id: "box-a",
                style: "position: absolute; left: 20px; top: 20px; width: 100px; height: 60px; border-radius: 4px;",
                "Box A"
            }
            div {
                id: "box-b",
                style: "position: absolute; left: 260px; top: 140px; width: 120px; height: 80px; border-radius: 10px;",
                "Box B"
            }
            div {
                id: "box-c",
                style: "position: absolute; left: 520px; top: 320px; width: 140px; height: 90px; border-radius: 16px;",
                "Box C"
            }
        }
    }
}

#[test]
fn fm_5_1_interruptible_hover_retargeting_and_redraw_quiescence() {
    let mut doc = DioxusDocument::new(VirtualDom::new(three_boxes_app), test_doc_config(800, 600));
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let (rect_a, rect_b, rect_c) = {
        let base = doc.inner();
        let id_a = base.get_element_by_id("box-a").expect("box-a");
        let id_b = base.get_element_by_id("box-b").expect("box-b");
        let id_c = base.get_element_by_id("box-c").expect("box-c");
        (
            resolve_node_viewport_rect(&base, id_a).expect("rect A"),
            resolve_node_viewport_rect(&base, id_b).expect("rect B"),
            resolve_node_viewport_rect(&base, id_c).expect("rect C"),
        )
    };

    let mut controller = LensController::new(false);
    controller.set_picker_active(true);

    // 1. Hover Box A -> initial snap (needs_redraw == false).
    let needs_redraw_a = {
        let mut base = doc.inner_mut();
        controller.on_hover_point(
            &mut base,
            None,
            "fm-5-1",
            rect_a.x + rect_a.width * 0.5,
            rect_a.y + rect_a.height * 0.5,
        )
    };
    assert!(
        !needs_redraw_a,
        "initial hover on Box A must snap immediately without requesting extra redraw"
    );
    assert_eq!(controller.hover_bounds.state().current, rect_a);

    // 2. Hover Box B -> starts animation (needs_redraw == true).
    let needs_redraw_b = {
        let mut base = doc.inner_mut();
        controller.on_hover_point(
            &mut base,
            None,
            "fm-5-1",
            rect_b.x + rect_b.width * 0.5,
            rect_b.y + rect_b.height * 0.5,
        )
    };
    assert!(
        needs_redraw_b,
        "hover retargeting from Box A to Box B must animate and request redraw"
    );

    // Tick 2 frames (16.67ms each) -> intermediate rect strictly between A and B.
    let redraw_1 = controller.tick_frame(&doc.inner(), 16.67);
    let redraw_2 = controller.tick_frame(&doc.inner(), 16.67);
    assert!(redraw_1 && redraw_2, "animation should still be in flight after 2 frames");
    let mid = controller.hover_bounds.state().current;
    assert!(
        mid.x > rect_a.x && mid.x < rect_b.x,
        "mid.x={} must be strictly between A.x={} and B.x={}",
        mid.x,
        rect_a.x,
        rect_b.x
    );
    assert!(
        mid.y > rect_a.y && mid.y < rect_b.y,
        "mid.y={} must be strictly between A.y={} and B.y={}",
        mid.y,
        rect_a.y,
        rect_b.y
    );

    // 3. Mid-flight retarget to Box C -> zero jump back to A or B!
    let needs_redraw_c = {
        let mut base = doc.inner_mut();
        controller.on_hover_point(
            &mut base,
            None,
            "fm-5-1",
            rect_c.x + rect_c.width * 0.5,
            rect_c.y + rect_c.height * 0.5,
        )
    };
    assert!(needs_redraw_c, "retargeting mid-flight to Box C must request redraw");
    let immediately_after_retarget = controller.hover_bounds.state().current;
    assert_eq!(
        immediately_after_retarget, mid,
        "mid-flight retarget to Box C must preserve intermediate rect without jumping back to A or B"
    );

    // 4. Tick frames until quiescence -> monotonic convergence to C and needs_redraw == false.
    let mut prev_dist = rect_distance_l1(immediately_after_retarget, rect_c);
    let mut settled_frame = None;
    for frame in 1..=60 {
        let still_animating = controller.tick_frame(&doc.inner(), 16.67);
        let cur = controller.hover_bounds.state().current;
        let dist = rect_distance_l1(cur, rect_c);
        assert!(
            dist <= prev_dist + 1e-4,
            "frame {frame}: expected monotonic convergence toward C (prev_dist={prev_dist}, dist={dist})"
        );
        prev_dist = dist;
        if !still_animating {
            settled_frame = Some(frame);
            break;
        }
    }

    let settled = settled_frame.expect("animation must reach redraw quiescence within 60 frames");
    assert!(settled <= 40, "expected rapid convergence, took {settled} frames");
    assert_eq!(controller.hover_bounds.state().current, rect_c);
    assert!(
        !controller.tick_frame(&doc.inner(), 16.67),
        "subsequent idle frame must remain quiescent (needs_redraw == false)"
    );
}

#[component]
fn corner_popover_host_app() -> Element {
    rsx! {
        LensHost {
            config: LensHostConfig {
                surface_id: "fm-5-2".to_string(),
                initial_picker_active: true,
                enable_hub_sync: false,
                ..Default::default()
            },
            div {
                style: "position: relative; width: 800px; height: 600px; margin: 0; padding: 0;",
                button {
                    id: "bottom-right-btn",
                    style: "position: absolute; left: 720px; top: 470px; width: 60px; height: 50px;",
                    "Corner"
                }
            }
        }
    }
}

#[test]
fn fm_5_2_viewport_clamped_popover_geometry() {
    let viewport = (800.0_f32, 600.0_f32);
    let popover_size = (300.0_f32, 196.0_f32);
    let margin = 12.0_f32;

    let corners = [
        ("top-left", Rect::new(4.0, 4.0, 50.0, 32.0)),
        ("top-right", Rect::new(745.0, 4.0, 50.0, 32.0)),
        ("bottom-left", Rect::new(4.0, 560.0, 50.0, 32.0)),
        ("bottom-right", Rect::new(745.0, 560.0, 50.0, 32.0)),
    ];

    for (label, target) in corners {
        let p = compute_popover_position(target, popover_size, viewport, margin);
        assert!(p.width >= 0.0 && p.height >= 0.0, "{label}: {p:?}");
        assert!(p.x >= 0.0, "{label}: x must be >= 0 ({p:?})");
        assert!(p.y >= 0.0, "{label}: y must be >= 0 ({p:?})");
        assert!(
            p.right() <= viewport.0,
            "{label}: right {} must be <= {}",
            p.right(),
            viewport.0
        );
        assert!(
            p.bottom() <= viewport.1,
            "{label}: bottom {} must be <= {}",
            p.bottom(),
            viewport.1
        );
        if label.starts_with("bottom") {
            assert!(
                p.bottom() <= target.y,
                "{label}: bottom corner popover must flip above target ({p:?}, target={target:?})"
            );
        }
    }

    // Constrained viewport smaller than requested popover shrinks width/height cleanly.
    let tiny_vp = (220.0_f32, 140.0_f32);
    let tiny = compute_popover_position(Rect::new(150.0, 100.0, 50.0, 30.0), popover_size, tiny_vp, margin);
    assert!(tiny.x >= 0.0 && tiny.y >= 0.0);
    assert!(tiny.width >= 0.0 && tiny.height >= 0.0);
    assert!(tiny.right() <= tiny_vp.0, "tiny right overflowed: {tiny:?}");
    assert!(tiny.bottom() <= tiny_vp.1, "tiny bottom overflowed: {tiny:?}");

    // Mounted <LensHost> live DOM proof: clicking bottom-right button opens viewport-clamped popover.
    let mut doc = DioxusDocument::new(
        VirtualDom::new(corner_popover_host_app),
        test_doc_config(800, 600),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    // Dispatch real pointer down over #bottom-right-btn center (750, 495),
    // positioned in the bottom-right quadrant above the compact toolbar pill so both
    // right-edge X clamping and flip-above Y clamping are exercised live.
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerDown(pointer_event(
        750.0,
        495.0,
        MouseEventButton::Main,
        MouseEventButtons::Primary,
    ))));
    let _ = doc.poll(None);
    doc.inner_mut().resolve_at_time_origin();

    let base = doc.inner();
    let popover_id =
        find_by_overlay_role(&base, "popover").expect("clicking target must mount inline popover");
    let popover_rect = resolve_node_viewport_rect(&base, popover_id)
        .expect("mounted popover must resolve valid viewport bounds");
    assert!(popover_rect.is_valid(), "popover_rect={popover_rect:?}");
    assert!(popover_rect.x >= 0.0, "popover_rect={popover_rect:?}");
    assert!(popover_rect.y >= 0.0, "popover_rect={popover_rect:?}");
    assert!(
        popover_rect.right() <= 800.0 + 0.5,
        "mounted popover overflowed right viewport edge: {popover_rect:?}"
    );
    assert!(
        popover_rect.bottom() <= 600.0 + 0.5,
        "mounted popover overflowed bottom viewport edge: {popover_rect:?}"
    );
    assert!(
        popover_rect.bottom() <= 470.0 + 0.5,
        "mounted popover over bottom-right corner must flip above target: {popover_rect:?}"
    );
}

#[component]
fn ephemeral_card_app() -> Element {
    let mut visible = use_signal(|| true);
    let mut generation = use_signal(|| 0u32);

    let card_style = if generation() == 0 {
        "position: absolute; left: 40px; top: 80px; width: 180px; height: 70px;"
    } else {
        "position: absolute; left: 120px; top: 180px; width: 200px; height: 90px;"
    };

    rsx! {
        div {
            style: "position: relative; width: 640px; height: 480px; margin: 0; padding: 0;",
            button {
                id: "toggle-ephemeral",
                style: "position: absolute; left: 10px; top: 10px; width: 120px; height: 32px;",
                onclick: move |_| {
                    let next = !visible();
                    if next {
                        generation += 1;
                    }
                    visible.set(next);
                },
                "Toggle Card"
            }
            if visible() {
                div {
                    id: "ephemeral-card",
                    style: "{card_style}",
                    "Ephemeral Card"
                }
            }
        }
    }
}

fn click_point(doc: &mut DioxusDocument, x: f32, y: f32) {
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerMove(pointer_event(
        x,
        y,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerDown(pointer_event(
        x,
        y,
        MouseEventButton::Main,
        MouseEventButtons::Primary,
    ))));
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerUp(pointer_event(
        x,
        y,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    let _ = doc.poll(None);
    doc.inner_mut().resolve_at_time_origin();
}

#[test]
fn fm_5_3_stale_unmounted_target_handling() {
    let mut doc = DioxusDocument::new(
        VirtualDom::new(ephemeral_card_app),
        test_doc_config(640, 480),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let initial_rect = {
        let base = doc.inner();
        let card_id = base
            .get_element_by_id("ephemeral-card")
            .expect("initial #ephemeral-card must exist");
        resolve_node_viewport_rect(&base, card_id).expect("initial rect")
    };

    let mut controller = LensController::new(false);
    controller.set_picker_active(true);

    // Click and pin an annotation on #ephemeral-card.
    {
        let mut base = doc.inner_mut();
        let selected = controller
            .on_click_point(
                &mut base,
                None,
                "fm-5-3",
                None,
                initial_rect.x + 20.0,
                initial_rect.y + 20.0,
            )
            .expect("must select #ephemeral-card");
        assert_eq!(selected.dom_id.as_deref(), Some("ephemeral-card"));
    }
    controller.draft_comment = "Check ephemeral card spacing".to_string();
    let ann = controller.submit_draft(1_700_000_000_000).expect("submit pin");
    assert_eq!(controller.pins.len(), 1);
    assert!(!controller.pins[0].orphaned);

    // Hover #ephemeral-card as well so we test hover cleanup simultaneously.
    {
        let mut base = doc.inner_mut();
        controller.on_hover_point(
            &mut base,
            None,
            "fm-5-3",
            initial_rect.x + 20.0,
            initial_rect.y + 20.0,
        );
    }
    assert!(controller.hover_target.is_some());
    assert!(controller.hover_bounds.state().visible);

    // Toggle signal to unmount #ephemeral-card.
    click_point(&mut doc, 50.0, 24.0);
    assert!(
        doc.inner().get_element_by_id("ephemeral-card").is_none(),
        "#ephemeral-card must be unmounted after clicking toggle"
    );

    // Tick frame -> zero panics, hover clears to hidden, pin degrades to orphaned retaining TargetDescriptor.
    let needs_redraw = controller.tick_frame(&doc.inner(), 16.67);
    assert!(!needs_redraw);
    assert!(
        controller.hover_target.is_none(),
        "hover target must clear when hovered element unmounts"
    );
    assert!(
        !controller.hover_bounds.state().visible,
        "hover highlight must hide when hovered element unmounts"
    );
    assert_eq!(controller.pins.len(), 1);
    assert!(
        controller.pins[0].orphaned,
        "pin must degrade to orphaned when its target unmounts"
    );
    assert_eq!(controller.pins[0].annotation.id, ann.id);
    assert_eq!(
        controller.pins[0].annotation.target.dom_id.as_deref(),
        Some("ephemeral-card")
    );
    assert_eq!(controller.pins[0].rect, initial_rect);

    // Toggle signal again to remount #ephemeral-card at refreshed bounds (120, 180, 200, 90).
    click_point(&mut doc, 50.0, 24.0);
    let remounted_rect = {
        let base = doc.inner();
        let card_id = base
            .get_element_by_id("ephemeral-card")
            .expect("#ephemeral-card must exist after remount");
        resolve_node_viewport_rect(&base, card_id).expect("remounted rect")
    };
    assert_ne!(remounted_rect, initial_rect);

    // Tick frame -> pin automatically re-links via dom_id with refreshed bounds!
    controller.tick_frame(&doc.inner(), 16.67);
    assert!(
        !controller.pins[0].orphaned,
        "pin must re-link (orphaned == false) once #ephemeral-card remounts"
    );
    assert_eq!(
        controller.pins[0].rect, remounted_rect,
        "re-linked pin must reflect refreshed viewport bounds"
    );
}

#[test]
fn fm_5_4_offline_hub_resilience_and_bidirectional_sync() {
    let hub_dir = temp_hub_dir("fm-5-4");
    std::fs::create_dir_all(&hub_dir).expect("create isolated temp hub_dir");

    let waker_hits = Arc::new(AtomicUsize::new(0));
    let waker_hits_clone = Arc::clone(&waker_hits);
    let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        waker_hits_clone.fetch_add(1, Ordering::SeqCst);
    });

    let worker = HubSyncWorker::start(
        HubSyncConfig {
            hub_dir: Some(hub_dir.clone()),
            session_title: "FM-5.4 Test App".to_string(),
            surface_kind: SurfaceKind::BlitzDom,
            url_or_window: "native://fm-5-4".to_string(),
            initial_backoff: Duration::from_millis(40),
            max_backoff: Duration::from_millis(150),
            ..Default::default()
        },
        waker,
    );

    // Part A: Submit annotation while NO lens-hub is running -> non-blocking (<100ms), offline queued_count == 1.
    let mut controller = LensController::new(false);
    controller.selected_target = Some(lenscore::TargetDescriptor {
        surface_id: "fm-5-4".to_string(),
        surface_kind: SurfaceKind::BlitzDom,
        node_id: 42,
        dom_id: Some("checkout-btn".to_string()),
        tag: "button".to_string(),
        role: Some("button".to_string()),
        classes: vec!["primary".to_string()],
        text_preview: Some("Checkout".to_string()),
        selector: Some("#checkout-btn".to_string()),
        ancestor_path: vec!["html".to_string(), "body".to_string()],
        bounds: Rect::new(100.0, 200.0, 140.0, 44.0),
        border_radii: lenscore::BorderRadii::uniform(8.0),
        inlay_slot_id: None,
        source_location: None,
        metadata: Default::default(),
    });
    controller.popover_open = true;
    controller.draft_comment = "Button contrast is too low".to_string();

    let submit_start = Instant::now();
    let ann = controller.submit_draft(1_700_000_001_000).expect("submit draft");
    worker.send(HubCommand::CreateAnnotation(ann.clone()));
    let submit_elapsed = submit_start.elapsed();
    assert!(
        submit_elapsed < Duration::from_millis(100),
        "offline annotation submission must be non-blocking (<100ms), took {submit_elapsed:?}"
    );

    for ev in worker.try_drain_events() {
        controller.apply_hub_inbound(&ev);
    }
    assert!(!controller.hub_online, "hub must report offline before server starts");
    assert_eq!(
        controller.queued_outbound_count, 1,
        "offline queued_outbound_count must be 1"
    );

    // Start real HubServer in isolated hub_dir -> worker reconnects, registers session, flushes queued annotation!
    let server = HubServer::start(HubConfig::ephemeral(hub_dir.clone()))
        .expect("start ephemeral HubServer");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        for ev in worker.try_drain_events() {
            controller.apply_hub_inbound(&ev);
        }
        if controller.hub_online
            && controller.session_id.is_some()
            && controller.queued_outbound_count == 0
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(controller.hub_online, "worker must reconnect automatically once HubServer starts");
    assert_eq!(
        controller.queued_outbound_count, 0,
        "queued annotation must be flushed once connected"
    );
    let session_id = controller
        .session_id
        .clone()
        .expect("worker must register a session_id with HubServer");

    // Verify HubServer persisted the flushed annotation via GET /annotations/pending.
    let agent = HubClient::discover(Some(&hub_dir)).expect("agent discovers running HubServer");
    let pending = agent
        .list_pending(Some(&session_id), false)
        .expect("GET /annotations/pending");
    assert_eq!(pending.len(), 1, "expected 1 flushed pending annotation: {pending:?}");
    assert_eq!(pending[0].id, ann.id);
    assert_eq!(pending[0].comment, "Button contrast is too low");

    // Part B: Agent mutates annotation (ack -> reply -> resolve) & enables picker mode -> SSE + waker update LensController!
    let waker_before_agent = waker_hits.load(Ordering::SeqCst);
    agent
        .ack_annotation(&ann.id)
        .expect("agent acknowledge annotation");
    agent
        .reply_annotation(&ann.id, MessageRole::Agent, "Increased contrast to WCAG AA")
        .expect("agent reply annotation");
    agent
        .resolve_annotation(&ann.id, None, MessageRole::Agent)
        .expect("agent resolve annotation");
    agent
        .set_picker(&session_id, true)
        .expect("agent enable picker mode");

    let sse_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < sse_deadline {
        for ev in worker.try_drain_events() {
            controller.apply_hub_inbound(&ev);
        }
        let resolved = controller
            .pins
            .first()
            .is_some_and(|p| p.annotation.status == AnnotationStatus::Resolved);
        let has_reply = controller.pins.first().is_some_and(|p| {
            p.annotation
                .thread
                .iter()
                .any(|m| m.role == MessageRole::Agent && m.content == "Increased contrast to WCAG AA")
        });
        if resolved && has_reply && controller.picker_active {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(
        waker_hits.load(Ordering::SeqCst) > waker_before_agent,
        "HubSyncWorker must invoke waker callback when SSE events arrive"
    );
    assert_eq!(
        controller.pins.len(),
        1,
        "echoed SSE AnnotationCreated must never duplicate local pin"
    );
    assert_eq!(controller.pins[0].annotation.status, AnnotationStatus::Resolved);
    assert_eq!(
        controller.pins[0].annotation.resolved_by,
        Some(MessageRole::Agent)
    );
    assert!(
        controller.pins[0]
            .annotation
            .thread
            .iter()
            .any(|m| m.role == MessageRole::Agent && m.content == "Increased contrast to WCAG AA"),
        "expected agent reply in pin thread: {:?}",
        controller.pins[0].annotation.thread
    );
    assert!(
        controller.picker_active,
        "remote PickerModeChanged(true) must activate local picker_active"
    );

    drop(worker);
    drop(server);
    let _ = std::fs::remove_dir_all(&hub_dir);
}

#[derive(Clone, PartialEq)]
struct MountHostProps {
    initial_picker_active: bool,
}

#[component]
fn mount_host_app(props: MountHostProps) -> Element {
    rsx! {
        LensHost {
            config: LensHostConfig {
                surface_id: "headless-mount".to_string(),
                initial_picker_active: props.initial_picker_active,
                enable_hub_sync: false,
                ..Default::default()
            },
            div {
                id: "app-child",
                style: "width: 200px; height: 80px;",
                "Hello Native App"
            }
        }
    }
}

#[test]
fn lenshost_component_mounts_in_headless_dioxus_document() {
    // Active picker: mounts data-lens-overlay="root" and picker shield without panicking.
    let mut active_doc = DioxusDocument::new(
        VirtualDom::new_with_props(
            mount_host_app,
            MountHostProps {
                initial_picker_active: true,
            },
        ),
        test_doc_config(640, 480),
    );
    active_doc.initial_build();
    active_doc.inner_mut().resolve_at_time_origin();

    {
        let base = active_doc.inner();
        assert!(
            base.get_element_by_id("app-child").is_some(),
            "wrapped app child must remain mounted inside LensHost"
        );
        assert!(
            find_overlay_root(&base).is_some(),
            "LensHost must mount data-lens-overlay=\"root\""
        );
        assert!(
            find_by_overlay_role(&base, "shield").is_some(),
            "picker shield must be mounted when initial_picker_active is true"
        );
        assert!(
            find_by_overlay_role(&base, "highlight").is_some(),
            "persistent highlight layer must be mounted"
        );
        assert!(
            find_by_overlay_role(&base, "toolbar").is_some(),
            "floating toolbar pill must be mounted"
        );
    }

    // Inactive picker: mounts overlay root, omits picker shield.
    let mut inactive_doc = DioxusDocument::new(
        VirtualDom::new_with_props(
            mount_host_app,
            MountHostProps {
                initial_picker_active: false,
            },
        ),
        test_doc_config(640, 480),
    );
    inactive_doc.initial_build();
    inactive_doc.inner_mut().resolve_at_time_origin();

    {
        let base = inactive_doc.inner();
        assert!(find_overlay_root(&base).is_some());
        assert!(
            find_by_overlay_role(&base, "shield").is_none(),
            "picker shield must NOT be mounted when initial_picker_active is false"
        );
    }
}

fn escape_keydown_event() -> UiEvent {
    UiEvent::untimed(UiEventData::KeyDown(BlitzKeyEvent {
        key: Key::Named(NamedKey::Escape),
        code: Code::Escape,
        modifiers: Modifiers::empty(),
        location: Location::Standard,
        is_auto_repeating: false,
        is_composing: false,
        state: KeyState::Pressed,
        text: None,
    }))
}

#[test]
fn synthetic_dom_escape_closes_popover_then_exits_picker_without_double_close() {
    // Part A: Real headless DioxusDocument mounting <LensHost> — synthetic DOM Escape events
    // (as dispatched by `blitz-host key Escape` without a physical winit KeyboardInput) must
    // close the popover on the first Escape and exit picker mode on the second Escape.
    let mut doc = DioxusDocument::new(
        VirtualDom::new_with_props(
            mount_host_app,
            MountHostProps {
                initial_picker_active: true,
            },
        ),
        test_doc_config(640, 480),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    // 1. Click #app-child through the mounted picker shield to open the annotation popover.
    let child_rect = {
        let base = doc.inner();
        let child_id = base
            .get_element_by_id("app-child")
            .expect("#app-child must exist");
        resolve_node_viewport_rect(&base, child_id).expect("#app-child must have valid bounds")
    };
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerDown(pointer_event(
        child_rect.x + child_rect.width * 0.5,
        child_rect.y + child_rect.height * 0.5,
        MouseEventButton::Main,
        MouseEventButtons::Primary,
    ))));
    doc.poll(None);
    doc.inner_mut().resolve_at_time_origin();

    let comment_input_id = {
        let base = doc.inner();
        assert!(
            find_by_overlay_role(&base, "popover").is_some(),
            "clicking target with picker active must open [data-lens-overlay=\"popover\"]"
        );
        assert!(
            find_by_overlay_role(&base, "shield").is_some(),
            "picker shield must remain mounted while popover is open"
        );
        find_by_overlay_role(&base, "comment-input")
            .expect("[data-lens-overlay=\"comment-input\"] must exist inside open popover")
    };

    // 2. First synthetic DOM Escape (dispatched to focused comment-input) closes popover ONLY.
    doc.inner_mut().set_focus_to(comment_input_id);
    doc.handle_ui_event(escape_keydown_event());
    doc.poll(None);
    doc.inner_mut().resolve_at_time_origin();

    let shield_id = {
        let base = doc.inner();
        assert!(
            find_by_overlay_role(&base, "popover").is_none(),
            "first synthetic DOM Escape must close the open popover"
        );
        find_by_overlay_role(&base, "shield")
            .expect("first synthetic DOM Escape must NOT exit picker mode when popover was open")
    };

    // 3. Second synthetic DOM Escape (dispatched to focused picker shield) exits picker mode.
    doc.inner_mut().set_focus_to(shield_id);
    doc.handle_ui_event(escape_keydown_event());
    doc.poll(None);
    doc.inner_mut().resolve_at_time_origin();

    {
        let base = doc.inner();
        assert!(
            find_by_overlay_role(&base, "popover").is_none(),
            "popover must remain closed after second Escape"
        );
        assert!(
            find_by_overlay_role(&base, "shield").is_none(),
            "second synthetic DOM Escape must exit picker mode and unmount shield"
        );
    }

    // Part B: Physical winit WindowEvent::KeyboardInput(Escape) followed immediately by its
    // paired Blitz DOM keydown(Escape) reflection must close ONLY one level (zero double-close).
    let dedup = NativeEscapeDedup::new();
    let mut ctrl = LensController::new(true);
    ctrl.set_picker_active(true);
    ctrl.popover_open = true;

    let t0 = Instant::now();
    let (winit_handled, picker_after_winit, picker_changed_winit) =
        dedup.handle_winit_escape(&mut ctrl, t0);
    assert!(winit_handled, "physical winit Escape must close popover");
    assert!(!ctrl.popover_open, "popover must be closed");
    assert!(
        picker_after_winit && !picker_changed_winit && ctrl.picker_active,
        "physical winit Escape must leave picker active after closing popover"
    );

    // Paired DOM keydown arriving 2ms later MUST be suppressed (no double-close of picker).
    let (paired_dom_handled, picker_after_paired, picker_changed_paired) =
        dedup.handle_dom_escape(&mut ctrl, t0 + Duration::from_millis(2));
    assert!(
        !paired_dom_handled && picker_after_paired && !picker_changed_paired && ctrl.picker_active,
        "paired DOM Escape after physical winit Escape must NOT double-close picker mode"
    );

    // A subsequent independent synthetic DOM Escape cleanly exits picker mode.
    let (next_dom_handled, picker_after_next, picker_changed_next) =
        dedup.handle_dom_escape(&mut ctrl, t0 + Duration::from_millis(10));
    assert!(
        next_dom_handled && !picker_after_next && picker_changed_next && !ctrl.picker_active,
        "subsequent synthetic DOM Escape must exit picker mode"
    );
}
