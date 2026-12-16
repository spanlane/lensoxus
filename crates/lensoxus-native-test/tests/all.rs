use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use blitz_dom::{BaseDocument, Document, DocumentConfig, NodeId, taffy};
use blitz_html::HtmlDocument;
use blitz_traits::events::{
    BlitzPointerEvent, BlitzPointerId, MouseEventButton, MouseEventButtons, Point, PointerCoords,
    PointerDetails, UiEvent, UiEventData,
};
use blitz_traits::shell::{ColorScheme, Viewport};
use dioxus::prelude::*;
use dioxus_native_dom::DioxusDocument;
use lenscore::{BorderRadii, SurfaceKind};
use lensoxus::blitz::{
    LENS_OVERLAY_ATTR, LENS_OVERLAY_ROOT_VALUE, LENS_OVERLAY_Z_INDEX, capture_target_png_bytes,
    capture_target_png_to_file, capture_target_rgba, extract_border_radii,
    extract_target_descriptor, find_overlay_root, hit_ignoring_overlay, is_in_overlay_subtree,
    resolve_node_viewport_rect, with_overlay_hidden,
};

fn test_doc_config(width: u32, height: u32) -> DocumentConfig {
    DocumentConfig {
        viewport: Some(Viewport::new(width, height, 1.0, ColorScheme::Light)),
        ..Default::default()
    }
}

fn find_by_id(doc: &BaseDocument, dom_id: &str) -> NodeId {
    blitz_dom::traversal::TreeTraverser::new(doc)
        .find(|&id| {
            doc.get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.id.as_ref())
                .is_some_and(|a| &**a == dom_id)
        })
        .unwrap_or_else(|| panic!("expected element with id='{dom_id}'"))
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

fn assert_layout_bit_identical(a: &taffy::Layout, b: &taffy::Layout) {
    assert_eq!(a.order, b.order, "layout.order differed");
    assert_eq!(
        a.location.x.to_bits(),
        b.location.x.to_bits(),
        "layout.location.x bits differed"
    );
    assert_eq!(
        a.location.y.to_bits(),
        b.location.y.to_bits(),
        "layout.location.y bits differed"
    );
    assert_eq!(
        a.size.width.to_bits(),
        b.size.width.to_bits(),
        "layout.size.width bits differed"
    );
    assert_eq!(
        a.size.height.to_bits(),
        b.size.height.to_bits(),
        "layout.size.height bits differed"
    );
    assert_eq!(
        a.scrollbar_size.width.to_bits(),
        b.scrollbar_size.width.to_bits(),
        "layout.scrollbar_size.width bits differed"
    );
    assert_eq!(
        a.scrollbar_size.height.to_bits(),
        b.scrollbar_size.height.to_bits(),
        "layout.scrollbar_size.height bits differed"
    );
    assert_eq!(
        a.scrollable_overflow_rect, b.scrollable_overflow_rect,
        "layout.scrollable_overflow_rect differed"
    );
    for (name, lhs, rhs) in [
        ("border", a.border, b.border),
        ("padding", a.padding, b.padding),
        ("margin", a.margin, b.margin),
    ] {
        assert_eq!(lhs.left.to_bits(), rhs.left.to_bits(), "{name}.left");
        assert_eq!(lhs.right.to_bits(), rhs.right.to_bits(), "{name}.right");
        assert_eq!(lhs.top.to_bits(), rhs.top.to_bits(), "{name}.top");
        assert_eq!(lhs.bottom.to_bits(), rhs.bottom.to_bits(), "{name}.bottom");
    }
}

#[derive(Clone)]
struct ClickCounterProps {
    clicks: Arc<AtomicUsize>,
    shield_active: bool,
}

impl PartialEq for ClickCounterProps {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.clicks, &other.clicks) && self.shield_active == other.shield_active
    }
}

#[component]
fn fm_4_1_app(props: ClickCounterProps) -> Element {
    let clicks = props.clicks.clone();
    let shield_active = props.shield_active;
    let overlay_style = format!(
        "position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX}; pointer-events: none; overflow: hidden;"
    );

    rsx! {
        div {
            style: "position: relative; width: 640px; height: 480px; margin: 0; padding: 0;",
            button {
                id: "target-btn",
                class: "primary action",
                role: "button",
                style: "position: absolute; left: 40px; top: 40px; width: 160px; height: 48px; border-radius: 12px; padding: 0; border: 0;",
                onclick: move |_| {
                    clicks.fetch_add(1, Ordering::SeqCst);
                },
                "Inspect Me"
            }
            div {
                "data-lens-overlay": LENS_OVERLAY_ROOT_VALUE,
                style: "{overlay_style}",
                if shield_active {
                    div {
                        id: "lens-picker-shield",
                        "data-lens-overlay": "shield",
                        style: "position: absolute; inset: 0; pointer-events: auto;",
                    }
                }
            }
        }
    }
}

#[test]
fn scaffold_compiles() {
    assert_eq!(lensoxus::lenscore::PROTOCOL_VERSION, 1);
    assert_eq!(LENS_OVERLAY_ATTR, "data-lens-overlay");
    assert_eq!(LENS_OVERLAY_ROOT_VALUE, "root");
    assert_eq!(LENS_OVERLAY_Z_INDEX, 2_147_483_640);
}

#[test]
fn fm_4_1_zero_leak_click_interception() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let vdom = VirtualDom::new_with_props(
        fm_4_1_app,
        ClickCounterProps {
            clicks: Arc::clone(&clicks),
            shield_active: true,
        },
    );
    let mut doc = DioxusDocument::new(vdom, test_doc_config(640, 480));
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let (target_id, overlay_root_id, cx, cy) = {
        let base = doc.inner();
        let target_id = find_by_id(&base, "target-btn");
        let overlay_root_id =
            find_overlay_root(&base).expect("overlay root must be discoverable in DioxusDocument");
        let rect = resolve_node_viewport_rect(&base, target_id)
            .expect("target button must resolve valid viewport rect");
        assert!(rect.is_valid());
        assert!((rect.width - 160.0).abs() <= 1.0, "rect={rect:?}");
        assert!((rect.height - 48.0).abs() <= 1.0, "rect={rect:?}");

        // Confirm raw hit without OverlayHitGuard lands on the active picker shield.
        let raw_hit = base
            .element_from_point(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
            .expect("raw hit should land on picker shield");
        assert!(
            is_in_overlay_subtree(&base, raw_hit, Some(overlay_root_id)),
            "expected raw hit to land inside overlay subtree, got {raw_hit:?}"
        );

        (
            target_id,
            overlay_root_id,
            rect.x + rect.width * 0.5,
            rect.y + rect.height * 0.5,
        )
    };

    // Dispatch real Blitz pointer move + down + up events over #target-btn's center.
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerMove(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerDown(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::Primary,
    ))));
    doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerUp(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    let _ = doc.poll(None);

    // Zero-leak assertion: underlying button click handler must never fire.
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        0,
        "button onclick leaked through active Lens picker shield"
    );

    // Overlay-ignoring hit resolves exact #target-btn and extracts full TargetDescriptor.
    let mut base = doc.inner_mut();
    let hit_id = hit_ignoring_overlay(&mut base, None, cx, cy)
        .expect("hit_ignoring_overlay must resolve underlying target button");
    assert_eq!(hit_id, target_id);
    assert!(!is_in_overlay_subtree(&base, hit_id, Some(overlay_root_id)));

    let desc = extract_target_descriptor(&base, "native-window-1", hit_id)
        .expect("extract_target_descriptor must succeed for #target-btn");
    assert_eq!(desc.surface_id, "native-window-1");
    assert_eq!(desc.surface_kind, SurfaceKind::BlitzDom);
    assert_eq!(desc.node_id, target_id.as_u64());
    assert_eq!(desc.dom_id.as_deref(), Some("target-btn"));
    assert_eq!(desc.tag, "button");
    assert_eq!(desc.role.as_deref(), Some("button"));
    assert_eq!(desc.classes, vec!["primary", "action"]);
    assert_eq!(desc.text_preview.as_deref(), Some("Inspect Me"));
    assert_eq!(desc.selector.as_deref(), Some("#target-btn"));
    assert!(desc.bounds.is_valid());
    assert_eq!(desc.border_radii, BorderRadii::uniform(12.0));
    assert!(desc.inlay_slot_id.is_none());
    assert!(desc.source_location.is_none());
    assert!(desc.metadata.is_empty());

    // Non-vacuous control check: with shield_active = false, the exact same click sequence fires onclick.
    let unshielded_clicks = Arc::new(AtomicUsize::new(0));
    let mut unshielded_doc = DioxusDocument::new(
        VirtualDom::new_with_props(
            fm_4_1_app,
            ClickCounterProps {
                clicks: Arc::clone(&unshielded_clicks),
                shield_active: false,
            },
        ),
        test_doc_config(640, 480),
    );
    unshielded_doc.initial_build();
    unshielded_doc.inner_mut().resolve_at_time_origin();
    unshielded_doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerMove(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    unshielded_doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerDown(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::Primary,
    ))));
    unshielded_doc.handle_ui_event(UiEvent::untimed(UiEventData::PointerUp(pointer_event(
        cx,
        cy,
        MouseEventButton::Main,
        MouseEventButtons::None,
    ))));
    let _ = unshielded_doc.poll(None);
    assert_eq!(
        unshielded_clicks.load(Ordering::SeqCst),
        1,
        "control check failed: button onclick must fire when picker shield is inactive"
    );
}

#[test]
fn fm_4_2_stacking_context_transform_scroll_clip_and_fixed_fidelity() {
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 800px; height: 600px; }}
  #fixed-banner {{
    position: fixed; top: 0; left: 0; width: 300px; height: 30px; z-index: 10;
    background: #123456;
  }}
  #z-low {{
    position: absolute; left: 20px; top: 50px; width: 100px; height: 60px; z-index: 5;
  }}
  #z-high {{
    position: absolute; left: 20px; top: 50px; width: 100px; height: 60px; z-index: 20;
  }}
  #transformed {{
    position: absolute; left: 20px; top: 140px; width: 80px; height: 40px;
    transform: translate(120px, 40px);
  }}
  #scroller {{
    position: absolute; left: 20px; top: 240px; width: 140px; height: 80px;
    overflow: auto;
  }}
  #scrolled-spacer {{ height: 120px; }}
  #scrolled-target {{ height: 40px; width: 120px; }}
  #clip-box {{
    position: absolute; left: 220px; top: 240px; width: 80px; height: 40px;
    overflow: hidden;
  }}
  #clipped-child {{ width: 200px; height: 40px; }}
  #contents-wrapper {{ display: contents; }}
  #contents-a {{
    position: absolute; left: 400px; top: 80px; width: 50px; height: 30px;
  }}
  #contents-b {{
    position: absolute; left: 480px; top: 130px; width: 60px; height: 40px;
  }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #overlay-shield {{
    position: absolute; inset: 0; pointer-events: auto;
  }}
</style>
</head>
<body>
  <div id="fixed-banner">Banner</div>
  <div id="z-high">High</div>
  <div id="z-low">Low</div>
  <div id="transformed">Moved</div>
  <div id="scroller">
    <div id="scrolled-spacer"></div>
    <div id="scrolled-target">Scrolled Target</div>
  </div>
  <div id="clip-box">
    <div id="clipped-child">Clipped Child</div>
  </div>
  <div id="contents-wrapper">
    <div id="contents-a">A</div>
    <div id="contents-b">B</div>
  </div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="overlay-shield" {LENS_OVERLAY_ATTR}="shield"></div>
  </div>
</body>
</html>"#
    );

    let mut doc = HtmlDocument::from_html(&html, test_doc_config(800, 600));
    doc.resolve_at_time_origin();

    let z_high_id = find_by_id(&doc, "z-high");
    let transformed_id = find_by_id(&doc, "transformed");
    let scroller_id = find_by_id(&doc, "scroller");
    let scrolled_target_id = find_by_id(&doc, "scrolled-target");
    let clipped_child_id = find_by_id(&doc, "clipped-child");
    let fixed_banner_id = find_by_id(&doc, "fixed-banner");
    let contents_wrapper_id = find_by_id(&doc, "contents-wrapper");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");

    // Confirm raw hit without OverlayHitGuard hits overlay shield first.
    let raw_hit = doc.element_from_point(70.0, 80.0).expect("raw hit");
    assert!(is_in_overlay_subtree(&doc, raw_hit, Some(overlay_root_id)));

    // (a) Higher z-index sibling wins over lower sibling at overlapping coords.
    let hit_z = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 70.0, 80.0);
    assert_eq!(hit_z, Some(z_high_id), "(a) higher z-index sibling must win");

    // (b) transform: translate(120px, 40px) hits at transformed visual rect (140..220, 180..220)
    //     and NOT at its untransformed origin (20..100, 140..180).
    let transformed_rect = resolve_node_viewport_rect(&doc, transformed_id)
        .expect("transformed element must resolve valid viewport rect");
    assert!((transformed_rect.x - 140.0).abs() <= 1.0, "{transformed_rect:?}");
    assert!((transformed_rect.y - 180.0).abs() <= 1.0, "{transformed_rect:?}");
    let hit_transformed = hit_ignoring_overlay(
        &mut doc,
        Some(overlay_root_id),
        transformed_rect.x + 20.0,
        transformed_rect.y + 20.0,
    );
    assert_eq!(
        hit_transformed,
        Some(transformed_id),
        "(b) transformed element must be hit at visual rect"
    );
    let hit_untransformed = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 50.0, 160.0);
    assert_ne!(
        hit_untransformed,
        Some(transformed_id),
        "(b) transformed element must NOT be hit at untransformed origin"
    );

    // (c) Scrolled container child after mutating scroll_offset.
    doc.get_node_mut(scroller_id)
        .expect("scroller node")
        .scroll_offset_mut()
        .y = 100.0;
    let scrolled_rect = resolve_node_viewport_rect(&doc, scrolled_target_id)
        .expect("scrolled target must resolve valid viewport rect");
    // Scroller top is 240, spacer is 120, scroll_offset.y is 100 -> scrolled target at y = 260..300.
    assert!((scrolled_rect.y - 260.0).abs() <= 1.0, "{scrolled_rect:?}");
    let hit_scrolled = hit_ignoring_overlay(
        &mut doc,
        Some(overlay_root_id),
        scrolled_rect.x + 20.0,
        scrolled_rect.y + 15.0,
    );
    assert_eq!(
        hit_scrolled,
        Some(scrolled_target_id),
        "(c) scrolled child must be hit after mutating scroll_offset"
    );

    // (d) overflow: hidden clipped child hit inside clip rect, NOT outside clip rect.
    let hit_inside_clip = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 250.0, 260.0);
    assert_eq!(
        hit_inside_clip,
        Some(clipped_child_id),
        "(d) clipped child must be hit inside clip rect"
    );
    let hit_outside_clip = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 350.0, 260.0);
    assert_ne!(
        hit_outside_clip,
        Some(clipped_child_id),
        "(d) overflow: hidden clipped child must NOT be falsely hit outside clip rect"
    );

    // (e) position: fixed app banner.
    let hit_fixed = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 50.0, 15.0);
    assert_eq!(
        hit_fixed,
        Some(fixed_banner_id),
        "(e) position: fixed banner must be hit"
    );

    // (f) display: contents wrapper resolves tight union rect of children A and B.
    let union_rect = resolve_node_viewport_rect(&doc, contents_wrapper_id)
        .expect("(f) display: contents wrapper must resolve union rect");
    // A: x=400..450, y=80..110; B: x=480..540, y=130..170 -> union: x=400, y=80, w=140, h=90.
    assert!((union_rect.x - 400.0).abs() <= 1.0, "{union_rect:?}");
    assert!((union_rect.y - 80.0).abs() <= 1.0, "{union_rect:?}");
    assert!((union_rect.width - 140.0).abs() <= 1.0, "{union_rect:?}");
    assert!((union_rect.height - 90.0).abs() <= 1.0, "{union_rect:?}");
}

#[test]
fn fm_4_3_raii_layout_restoration_and_panic_safety() {
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 400px; height: 300px; }}
  #box {{ position: absolute; left: 20px; top: 20px; width: 100px; height: 60px; }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #overlay-shield {{ position: absolute; inset: 0; pointer-events: auto; }}
</style>
</head>
<body>
  <div id="box">Box</div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="overlay-shield" {LENS_OVERLAY_ATTR}="shield"></div>
  </div>
</body>
</html>"#
    );

    let mut doc = HtmlDocument::from_html(&html, test_doc_config(400, 300));
    doc.resolve_at_time_origin();

    let box_id = find_by_id(&doc, "box");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");
    let before_layout = *doc.get_node(overlay_root_id).unwrap().final_layout();

    // Normal hit_ignoring_overlay must restore bit-identical final_layout.
    let hit = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), 50.0, 40.0);
    assert_eq!(hit, Some(box_id));
    let after_hit = *doc.get_node(overlay_root_id).unwrap().final_layout();
    assert_layout_bit_identical(&before_layout, &after_hit);

    // Panicking inside with_overlay_hidden must still restore bit-identical final_layout.
    let panic_result = catch_unwind(AssertUnwindSafe(|| {
        with_overlay_hidden(&mut doc, Some(overlay_root_id), |hidden_doc| {
            let during = *hidden_doc.get_node(overlay_root_id).unwrap().final_layout();
            assert_eq!(during.location.x, -1_000_000.0);
            assert_eq!(during.location.y, -1_000_000.0);
            assert_eq!(during.size.width, 0.0);
            assert_eq!(during.size.height, 0.0);
            panic!("intentional panic to verify RAII Drop restoration");
        });
    }));
    assert!(panic_result.is_err(), "expected panic inside guard closure");

    let after_panic = *doc.get_node(overlay_root_id).unwrap().final_layout();
    assert_layout_bit_identical(&before_layout, &after_panic);
}

#[test]
fn fm_4_4_overlay_free_screenshot_capture() {
    let base_body = r#"
  <div id="green-target"></div>
"#;
    let overlay_body = format!(
        r#"
  <div id="green-target"></div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="highlight-box" {LENS_OVERLAY_ATTR}="highlight"></div>
    <div id="overlay-toolbar" {LENS_OVERLAY_ATTR}="toolbar"></div>
  </div>
"#
    );
    let unguarded_body = r#"
  <div id="green-target"></div>
  <div id="overlay-root">
    <div id="highlight-box"></div>
    <div id="overlay-toolbar"></div>
  </div>
"#;

    let make_html = |body: &str| {
        format!(
            r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 320px; height: 240px; background: rgb(255, 255, 255); }}
  #green-target {{
    position: absolute; left: 50px; top: 50px; width: 100px; height: 80px;
    background: rgb(0, 200, 0);
    border-radius: 6px;
  }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #highlight-box {{
    position: absolute; left: 46px; top: 46px; width: 108px; height: 88px;
    box-sizing: border-box;
    border: 8px solid rgb(255, 0, 0);
  }}
  #overlay-toolbar {{
    position: absolute; left: 60px; top: 60px; width: 80px; height: 40px;
    background: rgb(255, 0, 0);
  }}
</style>
</head>
<body>
{body}
</body>
</html>"#
        )
    };

    // 1. Baseline document without any overlay.
    let mut baseline_doc = HtmlDocument::from_html(&make_html(base_body), test_doc_config(320, 240));
    baseline_doc.resolve_at_time_origin();
    let baseline_target = find_by_id(&baseline_doc, "green-target");
    let (base_w, base_h, base_rgba) =
        capture_target_rgba(&mut baseline_doc, None, Some(baseline_target))
            .expect("baseline capture must succeed");
    assert_eq!((base_w, base_h), (100, 80));

    // 2. Sanity proof: without OverlayHitGuard, the red highlight + toolbar DO contaminate the crop.
    let mut unguarded_doc =
        HtmlDocument::from_html(&make_html(unguarded_body), test_doc_config(320, 240));
    unguarded_doc.resolve_at_time_origin();
    let unguarded_target = find_by_id(&unguarded_doc, "green-target");
    let (_, _, unguarded_rgba) =
        capture_target_rgba(&mut unguarded_doc, None, Some(unguarded_target))
            .expect("unguarded capture must succeed");
    let unguarded_red_pixels = unguarded_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 200 && px[1] < 50 && px[2] < 50)
        .count();
    assert!(
        unguarded_red_pixels > 1000,
        "sanity check failed: expected unguarded overlay to paint red pixels over target, got {unguarded_red_pixels}"
    );

    // 3. Guarded document WITH active overlay_root + red highlight border + opaque red toolbar.
    let mut doc = HtmlDocument::from_html(&make_html(&overlay_body), test_doc_config(320, 240));
    doc.resolve_at_time_origin();
    let target_id = find_by_id(&doc, "green-target");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");
    let before_layout = *doc.get_node(overlay_root_id).unwrap().final_layout();

    let (w, h, rgba) = capture_target_rgba(&mut doc, None, Some(target_id))
        .expect("overlay-free RGBA capture must succeed");
    assert_eq!((w, h), (base_w, base_h));

    // Exact pixel match against no-overlay baseline, and strictly zero red contamination!
    let red_pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 100 && px[1] < 100 && px[2] < 100)
        .count();
    assert_eq!(
        red_pixels, 0,
        "Lens overlay leaked {red_pixels} red pixels into captured target crop"
    );
    let green_pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] == 0 && px[1] == 200 && px[2] == 0 && px[3] == 255)
        .count();
    assert!(
        green_pixels > 7000,
        "expected solid green target pixels, got {green_pixels}"
    );
    assert_eq!(
        rgba, base_rgba,
        "captured pixels with overlay hidden must match no-overlay baseline identically"
    );

    // PNG bytes capture + magic header verification.
    let (png_w, png_h, png_bytes) = capture_target_png_bytes(&mut doc, None, Some(target_id))
        .expect("overlay-free PNG bytes capture must succeed");
    assert_eq!((png_w, png_h), (100, 80));
    assert!(png_bytes.len() > 8);
    assert_eq!(
        &png_bytes[..8],
        b"\x89PNG\r\n\x1a\n",
        "captured bytes must carry valid PNG signature"
    );

    // PNG file capture roundtrip.
    let out_path = std::env::temp_dir().join(format!(
        "lensoxus-fm-4-4-{}-{}.png",
        std::process::id(),
        target_id.as_u64()
    ));
    let artifact = capture_target_png_to_file(&mut doc, None, Some(target_id), &out_path)
        .expect("capture_target_png_to_file must succeed");
    assert_eq!(artifact.width, 100);
    assert_eq!(artifact.height, 80);
    assert_eq!(artifact.node_id, Some(target_id.as_u64()));
    assert_eq!(artifact.bytes, png_bytes.len());
    let disk_bytes = std::fs::read(&out_path).expect("written PNG file must be readable");
    assert_eq!(disk_bytes, png_bytes);
    let _ = std::fs::remove_file(&out_path);

    // Verify extract_border_radii on #green-target too.
    let bounds = resolve_node_viewport_rect(&doc, target_id).unwrap();
    assert_eq!(
        extract_border_radii(&doc, target_id, bounds),
        BorderRadii::uniform(6.0)
    );

    // overlay_root.final_layout() must remain bit-identical after all captures.
    let after_layout = *doc.get_node(overlay_root_id).unwrap().final_layout();
    assert_layout_bit_identical(&before_layout, &after_layout);
}

#[test]
fn descriptor_selector_inline_input_and_radii_edge_cases() {
    let long_utf8 = "가나다라 ".repeat(40);
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 640px; height: 480px; }}
  .pill {{ width: 200px; height: 40px; border-radius: 50%; }}
  input {{ width: 180px; height: 32px; }}
</style>
</head>
<body>
  <section id="panel">
    <div class="card first">First</div>
    <div class="card second pill">{long_utf8}</div>
    <p id="para">Hello <span class="inline-mark">inline span</span> world</p>
    <input id="name-input" type="text" value="  typed value  " />
  </section>
</body>
</html>"#
    );

    let mut doc = HtmlDocument::from_html(&html, test_doc_config(640, 480));
    doc.resolve_at_time_origin();

    // Second .card has no dom_id -> compact CSS selector anchored at #panel with :nth-of-type(2).
    let second_card_id = blitz_dom::traversal::TreeTraverser::new(&doc)
        .find(|&id| {
            doc.get_node(id)
                .and_then(|n| n.element_data())
                .is_some_and(|el| el.classes.iter().any(|c| &**c == "second"))
        })
        .expect("second card element");
    let card_desc = extract_target_descriptor(&doc, "edge-surface", second_card_id)
        .expect("card descriptor");
    assert_eq!(card_desc.dom_id, None);
    assert_eq!(
        card_desc.selector.as_deref(),
        Some("#panel > div.card.second:nth-of-type(2)")
    );
    assert_eq!(card_desc.ancestor_path, vec!["html", "body", "section#panel"]);
    // border-radius: 50% on 200x40 clamps to 20px on all four corners.
    assert_eq!(card_desc.border_radii, BorderRadii::uniform(20.0));
    let preview = card_desc.text_preview.expect("text preview");
    assert!(preview.chars().count() <= 120);
    assert!(preview.starts_with("가나다라"));

    // Non-atomic inline <span> resolves valid viewport rect via inline_fragment_rects fallback.
    let inline_span_id = blitz_dom::traversal::TreeTraverser::new(&doc)
        .find(|&id| {
            doc.get_node(id)
                .and_then(|n| n.element_data())
                .is_some_and(|el| el.classes.iter().any(|c| &**c == "inline-mark"))
        })
        .expect("inline span element");
    let span_rect = resolve_node_viewport_rect(&doc, inline_span_id)
        .expect("inline span must resolve valid viewport rect");
    assert!(span_rect.is_valid());

    // Text input value extraction.
    let input_id = find_by_id(&doc, "name-input");
    let input_desc =
        extract_target_descriptor(&doc, "edge-surface", input_id).expect("input descriptor");
    assert_eq!(input_desc.text_preview.as_deref(), Some("typed value"));
}

#[test]
fn fm_4_5_viewport_scroll_hit_test_and_viewport_rect_parity() {
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 1200px; height: 2000px; }}
  #normal-target {{
    position: absolute; left: 180px; top: 520px; width: 120px; height: 60px;
    background: #224466;
  }}
  #fixed-target {{
    position: fixed; left: 40px; top: 30px; width: 140px; height: 50px; z-index: 15;
    background: #664422;
  }}
  #nested-scroller {{
    position: absolute; left: 320px; top: 560px; width: 180px; height: 120px;
    overflow: auto;
  }}
  #nested-spacer {{ height: 150px; }}
  #nested-target {{ width: 140px; height: 50px; background: #226644; }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #overlay-shield {{
    position: absolute; inset: 0; pointer-events: auto;
  }}
</style>
</head>
<body>
  <div id="normal-target">Normal</div>
  <div id="fixed-target">Fixed</div>
  <div id="nested-scroller">
    <div id="nested-spacer"></div>
    <div id="nested-target">Nested</div>
  </div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="overlay-shield" {LENS_OVERLAY_ATTR}="shield"></div>
  </div>
</body>
</html>"#
    );

    let mut doc = HtmlDocument::from_html(&html, test_doc_config(800, 600));
    doc.resolve_at_time_origin();

    let normal_id = find_by_id(&doc, "normal-target");
    let fixed_id = find_by_id(&doc, "fixed-target");
    let nested_scroller_id = find_by_id(&doc, "nested-scroller");
    let nested_target_id = find_by_id(&doc, "nested-target");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");

    // Scroll both the document viewport and the nested overflow container.
    let mut scroll = doc.viewport_scroll();
    scroll.x = 60.0;
    scroll.y = 400.0;
    doc.set_viewport_scroll(scroll);
    doc.get_node_mut(nested_scroller_id)
        .expect("nested scroller")
        .scroll_offset_mut()
        .y = 120.0;

    // 1. Scrolled normal-flow target: page (180, 520) - scroll (60, 400) = viewport (120, 120).
    let normal_rect = resolve_node_viewport_rect(&doc, normal_id)
        .expect("normal target must resolve viewport rect");
    assert!((normal_rect.x - 120.0).abs() <= 1.0, "{normal_rect:?}");
    assert!((normal_rect.y - 120.0).abs() <= 1.0, "{normal_rect:?}");
    assert_eq!(
        hit_ignoring_overlay(
            &mut doc,
            Some(overlay_root_id),
            normal_rect.x + normal_rect.width * 0.5,
            normal_rect.y + normal_rect.height * 0.5,
        ),
        Some(normal_id),
        "scrolled normal-flow target must be hit at its viewport rect center"
    );

    // 2. position: fixed target stays anchored at viewport (40, 30) despite viewport_scroll > 0.
    let fixed_rect = resolve_node_viewport_rect(&doc, fixed_id)
        .expect("fixed target must resolve viewport rect");
    assert!((fixed_rect.x - 40.0).abs() <= 1.0, "{fixed_rect:?}");
    assert!((fixed_rect.y - 30.0).abs() <= 1.0, "{fixed_rect:?}");
    assert_eq!(
        hit_ignoring_overlay(
            &mut doc,
            Some(overlay_root_id),
            fixed_rect.x + fixed_rect.width * 0.5,
            fixed_rect.y + fixed_rect.height * 0.5,
        ),
        Some(fixed_id),
        "position: fixed target must be hit at its viewport rect center while scrolled"
    );

    // 3. Nested overflow: auto child: page (320, 560+150-120=590) - scroll (60, 400) = viewport (260, 190).
    let nested_rect = resolve_node_viewport_rect(&doc, nested_target_id)
        .expect("nested target must resolve viewport rect");
    assert!((nested_rect.x - 260.0).abs() <= 1.0, "{nested_rect:?}");
    assert!((nested_rect.y - 190.0).abs() <= 1.0, "{nested_rect:?}");
    assert_eq!(
        hit_ignoring_overlay(
            &mut doc,
            Some(overlay_root_id),
            nested_rect.x + nested_rect.width * 0.5,
            nested_rect.y + nested_rect.height * 0.5,
        ),
        Some(nested_target_id),
        "nested scrolled target must be hit at its viewport rect center while document is scrolled"
    );
}

#[test]
fn fm_4_6_overlay_hit_guard_hoisted_content_bbox_restoration_after_scroll() {
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 600px; height: 1600px; }}
  #target {{
    position: absolute; left: 80px; top: 500px; width: 120px; height: 60px;
    background: #336699;
  }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #overlay-shield {{
    position: absolute; inset: 0; pointer-events: auto;
  }}
</style>
</head>
<body>
  <div id="target">Target</div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="overlay-shield" {LENS_OVERLAY_ATTR}="shield"></div>
  </div>
</body>
</html>"#
    );

    let mut doc = HtmlDocument::from_html(&html, test_doc_config(600, 400));
    doc.resolve_at_time_origin();

    let target_id = find_by_id(&doc, "target");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");
    let overlay_shield_id = find_by_id(&doc, "overlay-shield");

    let mut scroll = doc.viewport_scroll();
    scroll.y = 420.0;
    doc.set_viewport_scroll(scroll);

    let rect =
        resolve_node_viewport_rect(&doc, target_id).expect("target must resolve viewport rect");
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;

    // Before guard: raw hit lands on the active picker shield.
    let raw_before = doc
        .element_from_point(cx, cy)
        .expect("raw hit before guard must hit overlay shield");
    assert_eq!(raw_before, overlay_shield_id);

    // Run hit_ignoring_overlay: hides overlay at -1_000_000, populates hoisted_content_bbox,
    // and drops guard restoring layout + invalidating geometry_generation.
    let underlying = hit_ignoring_overlay(&mut doc, Some(overlay_root_id), cx, cy);
    assert_eq!(underlying, Some(target_id));

    // After guard drop: raw element_from_point MUST still hit the restored overlay shield
    // (proving hoisted_content_bbox cache was not left poisoned at -1_000_000).
    let raw_after = doc
        .element_from_point(cx, cy)
        .expect("raw hit after guard drop must still hit overlay shield");
    assert_eq!(
        raw_after, overlay_shield_id,
        "hoisted_content_bbox remained poisoned after OverlayHitGuard drop"
    );
    assert!(is_in_overlay_subtree(&doc, raw_after, Some(overlay_root_id)));
}

#[test]
fn fm_4_7_retina_scale_2x_crop_capture_no_double_scaling() {
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
<style>
  html, body {{ margin: 0; padding: 0; width: 200px; height: 100px; background: rgb(255, 255, 255); }}
  #target-box {{
    position: absolute; left: 40px; top: 20px; width: 60px; height: 40px;
    background: rgb(0, 180, 220);
  }}
  #overlay-root {{
    position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX};
    pointer-events: none; overflow: hidden;
  }}
  #overlay-cover {{
    position: absolute; inset: 0; background: rgb(255, 0, 0);
  }}
</style>
</head>
<body>
  <div id="target-box"></div>
  <div id="overlay-root" {LENS_OVERLAY_ATTR}="{LENS_OVERLAY_ROOT_VALUE}">
    <div id="overlay-cover" {LENS_OVERLAY_ATTR}="cover"></div>
  </div>
</body>
</html>"#
    );

    let config = DocumentConfig {
        viewport: Some(Viewport::new(400, 200, 2.0, ColorScheme::Light)),
        ..Default::default()
    };
    let mut doc = HtmlDocument::from_html(&html, config);
    doc.resolve_at_time_origin();

    let target_id = find_by_id(&doc, "target-box");
    let overlay_root_id = find_overlay_root(&doc).expect("overlay root must exist");

    let (png_w, png_h, png_bytes) =
        capture_target_png_bytes(&mut doc, Some(overlay_root_id), Some(target_id))
            .expect("Retina 2x PNG capture must succeed");
    assert_eq!((png_w, png_h), (120, 80), "expected physical crop 60*2 x 40*2");

    let decoder = png::Decoder::new(png_bytes.as_slice());
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("valid PNG frame");
    assert_eq!((info.width, info.height), (120, 80));
    assert_eq!(info.color_type, png::ColorType::Rgba);

    let pixels = &buf[..info.buffer_size()];
    let center_idx = ((40 * info.width + 60) * 4) as usize;
    let center_px = &pixels[center_idx..center_idx + 4];
    assert_eq!(
        center_px,
        &[0, 180, 220, 255],
        "center pixel must match target color (no double-scaling or overlay leak)"
    );

    let red_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 100 && px[1] < 50 && px[2] < 50)
        .count();
    assert_eq!(
        red_pixels, 0,
        "overlay leaked {red_pixels} red pixels into Retina 2x capture"
    );
}
