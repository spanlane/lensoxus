use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use blitz_dom::{Document, DocumentConfig};
use blitz_traits::shell::{ColorScheme, Viewport};
use dioxus::prelude::*;
use dioxus_native_dom::DioxusDocument;
use lenscore::{BorderRadii, Rect, SurfaceKind, TargetDescriptor};
use lensoxus::blitz::{find_overlay_root, resolve_node_viewport_rect};
use lensoxus::{
    LENS_INLAY_SLOT_ATTR, LensController, LensHost, LensHostConfig, LensInlayDelegate,
    LensInlayRegistry, ResolvedInlayTarget, use_lens_inlay_registry,
};

fn test_doc_config(width: u32, height: u32) -> DocumentConfig {
    DocumentConfig {
        viewport: Some(Viewport::new(width, height, 1.0, ColorScheme::Light)),
        ..Default::default()
    }
}

fn rect_distance_l1(a: Rect, b: Rect) -> f32 {
    (a.x - b.x).abs()
        + (a.y - b.y).abs()
        + (a.width - b.width).abs()
        + (a.height - b.height).abs()
}

fn rect_contains(rect: Rect, x: f32, y: f32) -> bool {
    x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height
}

#[derive(Debug, Clone)]
struct MockInlayState {
    card_mounted: bool,
    card_node_id: u64,
    card_local_bounds: Rect,
    card_radii: BorderRadii,
    edge_mounted: bool,
    edge_local_bounds: Rect,
    edge_radii: BorderRadii,
}

impl Default for MockInlayState {
    fn default() -> Self {
        Self {
            card_mounted: true,
            card_node_id: 101,
            card_local_bounds: Rect::new(20.0, 30.0, 120.0, 60.0),
            card_radii: BorderRadii::uniform(8.0),
            edge_mounted: true,
            edge_local_bounds: Rect::new(160.0, 110.0, 80.0, 24.0),
            edge_radii: BorderRadii::uniform(4.0),
        }
    }
}

struct MockInlayDelegate {
    slot_id: String,
    state: Rc<RefCell<MockInlayState>>,
}

impl MockInlayDelegate {
    fn new(slot_id: impl Into<String>, state: Rc<RefCell<MockInlayState>>) -> Self {
        Self {
            slot_id: slot_id.into(),
            state,
        }
    }
}

impl LensInlayDelegate for MockInlayDelegate {
    fn slot_id(&self) -> &str {
        &self.slot_id
    }

    fn hit_test_inlay(&self, local_x: f32, local_y: f32) -> Option<TargetDescriptor> {
        let state = self.state.try_borrow().ok()?;

        if state.card_mounted && rect_contains(state.card_local_bounds, local_x, local_y) {
            return Some(TargetDescriptor {
                surface_id: "mock-canvas".to_string(),
                surface_kind: SurfaceKind::GraphicsUiInlay,
                node_id: state.card_node_id,
                dom_id: Some("canvas-card".to_string()),
                tag: "div".to_string(),
                role: Some("region".to_string()),
                classes: vec!["canvas-card".to_string()],
                text_preview: Some("Canvas Card".to_string()),
                selector: Some("#canvas-card".to_string()),
                ancestor_path: vec!["canvas#ui-inlay".to_string()],
                bounds: state.card_local_bounds,
                border_radii: state.card_radii,
                inlay_slot_id: None, // Controller must enforce `Some(slot_id)`.
                source_location: None,
                metadata: BTreeMap::new(),
            });
        }

        if state.edge_mounted && rect_contains(state.edge_local_bounds, local_x, local_y) {
            let mut metadata = BTreeMap::new();
            metadata.insert("entity_kind".to_string(), "edge".to_string());
            metadata.insert("stable_id".to_string(), "edge-42".to_string());
            return Some(TargetDescriptor {
                surface_id: "mock-canvas".to_string(),
                surface_kind: SurfaceKind::GraphicsUi, // Controller must enforce `GraphicsUiInlay`.
                node_id: 202,
                dom_id: None,
                tag: "canvas-edge".to_string(),
                role: None,
                classes: Vec::new(),
                text_preview: Some("Edge 42".to_string()),
                selector: Some("edge[stable_id=edge-42]".to_string()),
                ancestor_path: vec!["canvas#ui-inlay".to_string()],
                bounds: state.edge_local_bounds,
                border_radii: state.edge_radii,
                inlay_slot_id: None,
                source_location: None,
                metadata,
            });
        }

        None
    }

    fn resolve_inlay_target(&self, target: &TargetDescriptor) -> Option<ResolvedInlayTarget> {
        let state = self.state.try_borrow().ok()?;

        if target.metadata.get("entity_kind").map(String::as_str) == Some("edge")
            && target.metadata.get("stable_id").map(String::as_str) == Some("edge-42")
        {
            if !state.edge_mounted {
                return None;
            }
            return Some(ResolvedInlayTarget {
                bounds: state.edge_local_bounds,
                border_radii: state.edge_radii,
                rematched_node_id: None,
            });
        }

        if target.dom_id.as_deref() == Some("canvas-card") {
            if !state.card_mounted {
                return None;
            }
            let rematched_node_id = if target.node_id != state.card_node_id {
                Some(state.card_node_id)
            } else {
                None
            };
            return Some(ResolvedInlayTarget {
                bounds: state.card_local_bounds,
                border_radii: state.card_radii,
                rematched_node_id,
            });
        }

        None
    }
}

#[component]
fn dom_and_inlay_page() -> Element {
    rsx! {
        div {
            style: "position: fixed; left: 0px; top: 0px; width: 900px; height: 600px; margin: 0; padding: 0;",
            button {
                id: "dom-btn",
                style: "position: absolute; left: 40px; top: 48px; width: 140px; height: 48px; border-radius: 6px;",
                "DOM Button"
            }
            div {
                id: "ui-inlay",
                "data-lens-inlay-slot": "ui-inlay",
                style: "position: absolute; left: 480px; top: 48px; width: 320px; height: 260px; border-radius: 12px;",
                "Embedded Canvas Slot"
            }
        }
    }
}

#[test]
fn fm_w2_4_mock_inlay_unified_glide_and_tick_persistence() {
    assert_eq!(LENS_INLAY_SLOT_ATTR, "data-lens-inlay-slot");

    let mut doc = DioxusDocument::new(
        VirtualDom::new(dom_and_inlay_page),
        test_doc_config(900, 600),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let (dom_btn_rect, slot_rect) = {
        let base = doc.inner();
        let btn_id = base.get_element_by_id("dom-btn").expect("dom-btn");
        let slot_id = base.get_element_by_id("ui-inlay").expect("ui-inlay");
        (
            resolve_node_viewport_rect(&base, btn_id).expect("dom-btn rect"),
            resolve_node_viewport_rect(&base, slot_id).expect("ui-inlay rect"),
        )
    };
    assert_eq!(slot_rect.x, 480.0);
    assert_eq!(slot_rect.y, 48.0);

    let mock_state = Rc::new(RefCell::new(MockInlayState::default()));
    let registry = LensInlayRegistry::default();
    let guard = registry.register(Rc::new(MockInlayDelegate::new(
        "ui-inlay",
        Rc::clone(&mock_state),
    )));
    assert_eq!(registry.len(), 1);
    assert_eq!(guard.slot_id(), "ui-inlay");

    let mut controller = LensController::new(false);
    controller.set_picker_active(true);

    // 1. Hover `#dom-btn` -> SurfaceKind::BlitzDom (initial snap, zero redraws requested).
    let redraw_dom = {
        let mut base = doc.inner_mut();
        controller.on_hover_point_with_inlays(
            &mut base,
            None,
            "fm-w2-4",
            dom_btn_rect.x + dom_btn_rect.width * 0.5,
            dom_btn_rect.y + dom_btn_rect.height * 0.5,
            Some(&registry),
        )
    };
    assert!(!redraw_dom, "initial hover on #dom-btn must snap immediately");
    let dom_hover = controller.hover_target.as_ref().expect("dom hover target");
    assert_eq!(dom_hover.surface_kind, SurfaceKind::BlitzDom);
    assert_eq!(dom_hover.inlay_slot_id, None);
    assert_eq!(dom_hover.dom_id.as_deref(), Some("dom-btn"));
    assert_eq!(controller.hover_bounds.state().current, dom_btn_rect);

    // 2. Sweep into `(480 + 50, 48 + 50)` -> delegates to inner `#canvas-card` with viewport bounds `(500, 78, 120, 60)`.
    let expected_card_rect = Rect::new(500.0, 78.0, 120.0, 60.0);
    let redraw_inlay = {
        let mut base = doc.inner_mut();
        controller.on_hover_point_with_inlays(
            &mut base,
            None,
            "fm-w2-4",
            480.0 + 50.0,
            48.0 + 50.0,
            Some(&registry),
        )
    };
    assert!(
        redraw_inlay,
        "transition from Blitz DOM #dom-btn to inlay #canvas-card must animate"
    );
    let inlay_hover = controller
        .hover_target
        .as_ref()
        .expect("inlay hover target");
    assert_eq!(inlay_hover.surface_kind, SurfaceKind::GraphicsUiInlay);
    assert_eq!(inlay_hover.inlay_slot_id.as_deref(), Some("ui-inlay"));
    assert_eq!(inlay_hover.dom_id.as_deref(), Some("canvas-card"));
    assert_eq!(inlay_hover.bounds, expected_card_rect);

    // Immediately after retargeting, AnimatedBounds must remain at dom_btn_rect (no jump/reset).
    assert_eq!(controller.hover_bounds.state().current, dom_btn_rect);

    // Glide monotonically from `#dom-btn` toward `#canvas-card` across `tick_frame_with_inlays`.
    let mut prev_dist = rect_distance_l1(dom_btn_rect, expected_card_rect);
    let mut settled = false;
    for frame in 1..=60 {
        let animating = controller.tick_frame_with_inlays(&doc.inner(), 16.67, Some(&registry));
        assert!(
            controller.hover_target.is_some(),
            "frame {frame}: inlay hover_target must NOT be wiped by Blitz DOM validation"
        );
        let cur = controller.hover_bounds.state().current;
        let dist = rect_distance_l1(cur, expected_card_rect);
        assert!(
            dist <= prev_dist + 1e-4,
            "frame {frame}: expected monotonic glide toward inlay card (prev={prev_dist}, cur={dist})"
        );
        prev_dist = dist;
        if !animating {
            settled = true;
            break;
        }
    }
    assert!(settled, "AnimatedBounds must settle within 60 frames");
    assert_eq!(controller.hover_bounds.state().current, expected_card_rect);

    // 3. Click `#canvas-card` -> opens popover, submit draft -> pin #0.
    let clicked_card = {
        let mut base = doc.inner_mut();
        controller
            .on_click_point_with_inlays(
                &mut base,
                None,
                "fm-w2-4",
                None,
                480.0 + 50.0,
                48.0 + 50.0,
                Some(&registry),
            )
            .expect("click on #canvas-card")
    };
    assert!(controller.popover_open);
    assert_eq!(clicked_card.surface_kind, SurfaceKind::GraphicsUiInlay);
    assert_eq!(clicked_card.inlay_slot_id.as_deref(), Some("ui-inlay"));
    assert_eq!(clicked_card.bounds, expected_card_rect);

    controller.draft_comment = "Align canvas card padding".to_string();
    let card_ann = controller.submit_draft(1_000).expect("submit card pin");
    assert_eq!(card_ann.target.dom_id.as_deref(), Some("canvas-card"));
    assert_eq!(controller.pins.len(), 1);

    // 4. Click custom painted edge entity (`metadata["entity_kind"] == "edge"`) and pin it -> pin #1.
    let expected_edge_rect = Rect::new(480.0 + 160.0, 48.0 + 110.0, 80.0, 24.0);
    let clicked_edge = {
        let mut base = doc.inner_mut();
        controller
            .on_click_point_with_inlays(
                &mut base,
                None,
                "fm-w2-4",
                None,
                480.0 + 180.0,
                48.0 + 120.0,
                Some(&registry),
            )
            .expect("click on custom painted edge")
    };
    assert!(controller.popover_open);
    assert_eq!(clicked_edge.surface_kind, SurfaceKind::GraphicsUiInlay);
    assert_eq!(clicked_edge.inlay_slot_id.as_deref(), Some("ui-inlay"));
    assert_eq!(
        clicked_edge.metadata.get("entity_kind").map(String::as_str),
        Some("edge")
    );
    assert_eq!(clicked_edge.bounds, expected_edge_rect);

    controller.draft_comment = "Smooth edge routing curve".to_string();
    let edge_ann = controller.submit_draft(2_000).expect("submit edge pin");
    assert_eq!(
        edge_ann.target.metadata.get("entity_kind").map(String::as_str),
        Some("edge")
    );
    assert_eq!(controller.pins.len(), 2);

    // 5. Re-select `#canvas-card` so hover_target, selected_target (popover_open == true),
    //    pinned widget, AND pinned custom entity are ALL live simultaneously.
    {
        let mut base = doc.inner_mut();
        controller
            .on_click_point_with_inlays(
                &mut base,
                None,
                "fm-w2-4",
                None,
                480.0 + 50.0,
                48.0 + 50.0,
                Some(&registry),
            )
            .expect("re-select #canvas-card");
    }
    assert!(controller.popover_open);
    assert!(controller.hover_target.is_some());
    assert!(controller.selected_target.is_some());

    // Pan/move inner canvas bounds by (+15, +25) and tick multiple frames.
    {
        let mut st = mock_state.borrow_mut();
        st.card_local_bounds = Rect::new(35.0, 55.0, 120.0, 60.0);
        st.edge_local_bounds = Rect::new(175.0, 135.0, 80.0, 24.0);
    }
    let panned_card_rect = Rect::new(480.0 + 35.0, 48.0 + 55.0, 120.0, 60.0);
    let panned_edge_rect = Rect::new(480.0 + 175.0, 48.0 + 135.0, 80.0, 24.0);

    for _ in 0..5 {
        controller.tick_frame_with_inlays(&doc.inner(), 16.67, Some(&registry));
    }

    assert!(
        controller.popover_open,
        "selected inlay target popover must stay open across tick_frame_with_inlays"
    );
    assert_eq!(
        controller.hover_target.as_ref().expect("hover alive").bounds,
        panned_card_rect
    );
    assert_eq!(
        controller
            .selected_target
            .as_ref()
            .expect("selected alive")
            .bounds,
        panned_card_rect
    );
    assert!(!controller.pins[0].orphaned);
    assert_eq!(controller.pins[0].rect, panned_card_rect);
    assert_eq!(controller.pins[0].annotation.target.bounds, panned_card_rect);
    assert!(!controller.pins[1].orphaned);
    assert_eq!(controller.pins[1].rect, panned_edge_rect);
    assert_eq!(controller.pins[1].annotation.target.bounds, panned_edge_rect);

    // 6. Simulate unmount of `#canvas-card` -> hover/selected clear, pin #0 becomes orphaned
    //    retaining last rect, while pin #1 (edge) stays live.
    mock_state.borrow_mut().card_mounted = false;
    controller.tick_frame_with_inlays(&doc.inner(), 16.67, Some(&registry));

    assert!(controller.hover_target.is_none());
    assert!(controller.selected_target.is_none());
    assert!(!controller.popover_open);
    assert!(controller.pins[0].orphaned);
    assert_eq!(
        controller.pins[0].rect, panned_card_rect,
        "orphaned pin must retain last known viewport rect"
    );
    assert!(!controller.pins[1].orphaned);

    // 7. Remount `#canvas-card` with new node_id = 999 at updated local rect ->
    //    pin #0 re-links (`orphaned == false`, `node_id == 999`) with updated viewport rect.
    {
        let mut st = mock_state.borrow_mut();
        st.card_mounted = true;
        st.card_node_id = 999;
        st.card_local_bounds = Rect::new(40.0, 60.0, 130.0, 70.0);
    }
    let remounted_card_rect = Rect::new(480.0 + 40.0, 48.0 + 60.0, 130.0, 70.0);
    controller.tick_frame_with_inlays(&doc.inner(), 16.67, Some(&registry));

    assert!(!controller.pins[0].orphaned);
    assert_eq!(controller.pins[0].annotation.target.node_id, 999);
    assert_eq!(controller.pins[0].rect, remounted_card_rect);
    assert_eq!(
        controller.pins[0].annotation.target.bounds,
        remounted_card_rect
    );

    // 8. Hit empty area inside inlay slot (delegate returns None) -> falls back to outer Blitz DOM slot.
    {
        let mut base = doc.inner_mut();
        controller.on_hover_point_with_inlays(
            &mut base,
            None,
            "fm-w2-4",
            480.0 + 5.0,
            48.0 + 5.0,
            Some(&registry),
        );
    }
    let fallback_hover = controller
        .hover_target
        .as_ref()
        .expect("outer slot DOM fallback");
    assert_eq!(fallback_hover.surface_kind, SurfaceKind::BlitzDom);
    assert_eq!(fallback_hover.inlay_slot_id, None);
    assert_eq!(fallback_hover.dom_id.as_deref(), Some("ui-inlay"));

    // 9. Drop `LensInlayGuard` -> clean unregistration & fallback to outer Blitz DOM element with zero panics.
    drop(guard);
    assert!(registry.is_empty());

    {
        let mut base = doc.inner_mut();
        controller.on_hover_point_with_inlays(
            &mut base,
            None,
            "fm-w2-4",
            480.0 + 50.0,
            48.0 + 50.0,
            Some(&registry),
        );
    }
    let post_drop_hover = controller
        .hover_target
        .as_ref()
        .expect("outer Blitz DOM after guard drop");
    assert_eq!(post_drop_hover.surface_kind, SurfaceKind::BlitzDom);
    assert_eq!(post_drop_hover.inlay_slot_id, None);
    assert_eq!(post_drop_hover.dom_id.as_deref(), Some("ui-inlay"));

    // Ticking after guard drop marks inlay pins orphaned with zero panics.
    controller.tick_frame_with_inlays(&doc.inner(), 16.67, Some(&registry));
    assert!(controller.pins[0].orphaned);
    assert!(controller.pins[1].orphaned);
}

#[component]
fn child_inlay_consumer() -> Element {
    let registry = use_lens_inlay_registry();
    let guard_slot = use_hook(|| {
        let guard = registry.as_ref().map(|reg| {
            reg.register(Rc::new(MockInlayDelegate::new(
                "host-inlay",
                Rc::new(RefCell::new(MockInlayState::default())),
            )))
        });
        Rc::new(RefCell::new(guard))
    });
    {
        let guard_for_drop = Rc::clone(&guard_slot);
        use_drop(move || {
            let _ = guard_for_drop.borrow_mut().take();
        });
    }
    let status = match registry {
        Some(reg) => format!("registered:{}", reg.len()),
        None => "missing".to_string(),
    };
    rsx! {
        div {
            id: "host-inlay",
            "data-lens-inlay-slot": "host-inlay",
            "data-inlay-status": "{status}",
            style: "position: absolute; left: 200px; top: 40px; width: 300px; height: 220px;",
            "{status}"
        }
    }
}

#[component]
fn lens_host_inlay_context_app() -> Element {
    rsx! {
        LensHost {
            config: LensHostConfig {
                surface_id: "host-inlay-ctx".to_string(),
                initial_picker_active: true,
                enable_hub_sync: false,
                ..Default::default()
            },
            div {
                style: "position: relative; width: 800px; height: 600px;",
                child_inlay_consumer {}
            }
        }
    }
}

#[test]
fn lens_host_provides_inlay_registry_context_to_descendants() {
    let mut doc = DioxusDocument::new(
        VirtualDom::new(lens_host_inlay_context_app),
        test_doc_config(800, 600),
    );
    doc.initial_build();
    doc.inner_mut().resolve_at_time_origin();

    let base = doc.inner();
    assert!(
        find_overlay_root(&base).is_some(),
        "LensHost overlay root should mount"
    );
    let slot_id = base
        .get_element_by_id("host-inlay")
        .expect("child_inlay_consumer slot should mount");
    let status = base
        .get_node(slot_id)
        .and_then(|n| n.attrs())
        .and_then(|attrs| {
            attrs
                .iter()
                .find(|a| &*a.name.local == "data-inlay-status")
                .map(|a| a.value.clone())
        });
    assert_eq!(
        status.as_deref(),
        Some("registered:1"),
        "child component inside LensHost must receive LensInlayRegistry via use_lens_inlay_registry()"
    );
}
