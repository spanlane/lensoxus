use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use dioxus::prelude::*;
use dioxus_native::winit::event::{ElementState, WindowEvent};
use dioxus_native::winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use dioxus_native::winit::window::Window;
use lenscore::{AnnotationIntent, AnnotationStatus, OUTSET_PADDING_PX, Rect, TargetDescriptor};

use crate::blitz::{LENS_OVERLAY_ROOT_VALUE, LENS_OVERLAY_Z_INDEX};
use crate::controller::{
    LensController, POPOVER_DEFAULT_HEIGHT_PX, POPOVER_DEFAULT_MARGIN_PX, POPOVER_DEFAULT_WIDTH_PX,
    compute_popover_position, current_time_ms,
};
#[cfg(feature = "hub-client")]
use crate::hub_sync::{HubCommand, HubSyncConfig, HubSyncWorker};
use crate::inlay::LensInlayRegistry;

/// Configuration for the [`LensHost`] interactive inspection wrapper component.
#[derive(Debug, Clone, PartialEq)]
pub struct LensHostConfig {
    pub surface_id: String,
    pub hub_dir: Option<PathBuf>,
    pub hub_url: Option<String>,
    pub hub_token: Option<String>,
    pub capture_dir: Option<PathBuf>,
    pub initial_picker_active: bool,
    pub reduced_motion: bool,
    pub enable_hub_sync: bool,
}

impl Default for LensHostConfig {
    fn default() -> Self {
        Self {
            surface_id: "native-main".to_string(),
            hub_dir: None,
            hub_url: None,
            hub_token: None,
            capture_dir: None,
            initial_picker_active: false,
            reduced_motion: false,
            enable_hub_sync: true,
        }
    }
}

#[cfg(all(target_os = "macos", feature = "hub-client"))]
fn wake_macos_main_runloop() {
    unsafe extern "C" {
        fn CFRunLoopGetMain() -> *mut std::ffi::c_void;
        fn CFRunLoopWakeUp(rl: *mut std::ffi::c_void);
    }
    unsafe {
        let main_rl = CFRunLoopGetMain();
        if !main_rl.is_null() {
            CFRunLoopWakeUp(main_rl);
        }
    }
}

fn format_target_badge(target: &TargetDescriptor) -> String {
    if let Some(ref dom_id) = target.dom_id
        && !dom_id.is_empty()
    {
        return format!("{}#{dom_id}", target.tag);
    }
    if let Some(first_class) = target.classes.first() {
        return format!("{}.{first_class}", target.tag);
    }
    target.tag.clone()
}

fn pin_status_color(status: AnnotationStatus) -> &'static str {
    match status {
        AnnotationStatus::Pending => "#3b82f6",
        AnnotationStatus::Acknowledged => "#f59e0b",
        AnnotationStatus::Resolved => "#10b981",
        AnnotationStatus::Dismissed => "#6b7280",
    }
}

fn pin_status_symbol(status: AnnotationStatus) -> &'static str {
    match status {
        AnnotationStatus::Pending => "",
        AnnotationStatus::Acknowledged => "•",
        AnnotationStatus::Resolved => "✓",
        AnnotationStatus::Dismissed => "×",
    }
}

fn read_viewport_size(
    host_handle: &Rc<RefCell<Option<dioxus_native::NodeHandle>>>,
    fallback: (f32, f32),
) -> (f32, f32) {
    if let Some(handle) = host_handle.borrow().as_ref()
        && let Some(doc) = handle.try_doc()
    {
        let (w, h) = doc.viewport().logical_size();
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            return (w, h);
        }
    }
    fallback
}

#[derive(Clone)]
struct SharedHostRuntime {
    controller: Rc<RefCell<LensController>>,
    inlay_registry: LensInlayRegistry,
    host_handle: Rc<RefCell<Option<dioxus_native::NodeHandle>>>,
    overlay_root_handle: Rc<RefCell<Option<dioxus_native::NodeHandle>>>,
    last_viewport: Rc<Cell<(f32, f32)>>,
    #[cfg(feature = "hub-client")]
    hub_worker: Rc<RefCell<Option<HubSyncWorker>>>,
    rev: Signal<u64>,
}

impl PartialEq for SharedHostRuntime {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.controller, &other.controller)
    }
}

impl SharedHostRuntime {
    fn bump_rev(&mut self) {
        let next = self.rev.peek().wrapping_add(1);
        self.rev.set(next);
    }

    #[cfg(feature = "hub-client")]
    fn send_hub(&self, cmd: HubCommand) {
        if let Some(worker) = self.hub_worker.borrow().as_ref() {
            worker.send(cmd);
        }
    }
}

#[component]
fn LensNativeWindowBridge(runtime: SharedHostRuntime) -> Element {
    let window = dioxus_native::use_window();
    let window_for_event = window.clone();
    let modifiers_state = use_hook(|| Rc::new(Cell::new(ModifiersState::empty())));
    let last_frame = use_hook(|| Rc::new(Cell::new(None::<Instant>)));

    let mut rt_for_event = runtime.clone();
    dioxus_native::use_window_event(move |event, _target| match event {
        WindowEvent::ModifiersChanged(mods) => {
            modifiers_state.set(mods.state());
        }
        WindowEvent::KeyboardInput { event, .. }
            if event.state == ElementState::Pressed && !event.repeat =>
        {
            let mods = modifiers_state.get();
            let toggle_chord = event.physical_key == PhysicalKey::Code(KeyCode::KeyL)
                && (mods == (ModifiersState::META | ModifiersState::SHIFT)
                    || mods == (ModifiersState::CONTROL | ModifiersState::SHIFT));
            let is_escape = event.logical_key == Key::Named(NamedKey::Escape)
                || event.physical_key == PhysicalKey::Code(KeyCode::Escape);

            if toggle_chord {
                let _picker_now = {
                    let mut ctrl = rt_for_event.controller.borrow_mut();
                    ctrl.toggle_picker();
                    ctrl.picker_active
                };
                #[cfg(feature = "hub-client")]
                rt_for_event.send_hub(HubCommand::SetPickerMode(_picker_now));
                rt_for_event.bump_rev();
                window_for_event.request_redraw();
            } else if is_escape {
                let (handled, _picker_after, _picker_changed) = {
                    let mut ctrl = rt_for_event.controller.borrow_mut();
                    let was_picking = ctrl.picker_active;
                    let handled = ctrl.handle_escape();
                    (handled, ctrl.picker_active, was_picking != ctrl.picker_active)
                };
                if handled {
                    #[cfg(feature = "hub-client")]
                    if _picker_changed {
                        rt_for_event.send_hub(HubCommand::SetPickerMode(_picker_after));
                    }
                    rt_for_event.bump_rev();
                    window_for_event.request_redraw();
                }
            }
        }
        WindowEvent::RedrawRequested => {
            let mut dirty = false;

            // 1. Drain inbound Hub events without blocking.
            #[cfg(feature = "hub-client")]
            {
                let inbound_events = rt_for_event
                    .hub_worker
                    .borrow()
                    .as_ref()
                    .map(|w| w.try_drain_events())
                    .unwrap_or_default();
                if !inbound_events.is_empty() {
                    let mut ctrl = rt_for_event.controller.borrow_mut();
                    for ev in &inbound_events {
                        ctrl.apply_hub_inbound(ev);
                    }
                    dirty = true;
                }
            }

            // 2. Step frame animations and re-validate live DOM rects against BaseDocument.
            let now = Instant::now();
            let dt_ms = last_frame
                .replace(Some(now))
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32() * 1000.0)
                .unwrap_or(16.666_666);

            let mut needs_redraw = false;
            if let Some(handle) = rt_for_event.host_handle.borrow().as_ref()
                && let Some(doc) = handle.try_doc()
            {
                let vp = doc.viewport().logical_size();
                if vp.0.is_finite() && vp.1.is_finite() && vp.0 > 0.0 && vp.1 > 0.0 {
                    rt_for_event.last_viewport.set(vp);
                }

                let mut ctrl = rt_for_event.controller.borrow_mut();
                let before_bounds = ctrl.hover_bounds.state();
                let before_hover_key = ctrl
                    .hover_target
                    .as_ref()
                    .map(|t| (t.node_id, t.inlay_slot_id.clone()));
                let before_popover = ctrl.popover_open;
                let before_selected_bounds = ctrl.selected_target.as_ref().map(|t| t.bounds);
                let before_pins: Vec<(Rect, bool)> =
                    ctrl.pins.iter().map(|p| (p.rect, p.orphaned)).collect();

                needs_redraw = ctrl.tick_frame_with_inlays(
                    &doc,
                    dt_ms,
                    Some(&rt_for_event.inlay_registry),
                );

                let after_bounds = ctrl.hover_bounds.state();
                let after_hover_key = ctrl
                    .hover_target
                    .as_ref()
                    .map(|t| (t.node_id, t.inlay_slot_id.clone()));
                let after_popover = ctrl.popover_open;
                let after_selected_bounds = ctrl.selected_target.as_ref().map(|t| t.bounds);
                let pins_changed = ctrl.pins.len() != before_pins.len()
                    || ctrl
                        .pins
                        .iter()
                        .zip(before_pins.iter())
                        .any(|(p, (r, o))| p.rect != *r || p.orphaned != *o);

                if before_bounds != after_bounds
                    || before_hover_key != after_hover_key
                    || before_popover != after_popover
                    || before_selected_bounds != after_selected_bounds
                    || pins_changed
                {
                    dirty = true;
                }
            }

            if dirty {
                rt_for_event.bump_rev();
            }
            if needs_redraw {
                window_for_event.request_redraw();
            }
        }
        _ => {}
    });

    rsx! {}
}

/// Interactive Lens overlay host component for Dioxus Native (Blitz) applications.
///
/// Wraps application `children` without disturbing layout (`display: contents;`) and
/// mounts a single `data-lens-overlay="root"` fixed container holding strictly
/// `position: absolute` overlay layers (picker shield, animated highlight box, numbered
/// pin badges, viewport-clamped inline annotation popover, and compact toolbar pill).
#[component]
pub fn LensHost(children: Element, #[props(default)] config: LensHostConfig) -> Element {
    let maybe_window = use_hook(|| {
        dioxus_native::prelude::try_consume_context::<Arc<dyn Window>>()
    });
    let has_native_window = maybe_window.is_some();

    let rev = use_signal(|| 0u64);
    let controller = use_hook(|| {
        let mut ctrl = LensController::new(config.reduced_motion);
        ctrl.set_picker_active(config.initial_picker_active);
        Rc::new(RefCell::new(ctrl))
    });
    let inlay_registry = use_hook(LensInlayRegistry::default);
    use_hook(|| {
        provide_context(inlay_registry.clone());
    });
    let host_handle = use_hook(|| Rc::new(RefCell::new(None::<dioxus_native::NodeHandle>)));
    let overlay_root_handle =
        use_hook(|| Rc::new(RefCell::new(None::<dioxus_native::NodeHandle>)));
    let last_viewport = use_hook(|| Rc::new(Cell::new((800.0_f32, 600.0_f32))));

    #[cfg(feature = "hub-client")]
    let hub_worker = use_hook(|| {
        if !config.enable_hub_sync {
            return Rc::new(RefCell::new(None::<HubSyncWorker>));
        }
        let waker: Arc<dyn Fn() + Send + Sync> = if let Some(win) = maybe_window.clone() {
            Arc::new(move || {
                win.request_redraw();
                #[cfg(target_os = "macos")]
                wake_macos_main_runloop();
            })
        } else {
            Arc::new(|| {})
        };
        let sync_cfg = HubSyncConfig {
            base_url: config.hub_url.clone(),
            token: config.hub_token.clone(),
            hub_dir: config.hub_dir.clone(),
            session_title: config.surface_id.clone(),
            surface_kind: lenscore::SurfaceKind::BlitzDom,
            url_or_window: format!("native://{}", config.surface_id),
            ..Default::default()
        };
        Rc::new(RefCell::new(Some(HubSyncWorker::start(sync_cfg, waker))))
    });

    #[cfg(feature = "hub-client")]
    {
        let worker_for_drop = hub_worker.clone();
        use_drop(move || {
            if let Some(worker) = worker_for_drop.borrow_mut().take() {
                drop(worker);
            }
        });
    }

    let runtime = SharedHostRuntime {
        controller: controller.clone(),
        inlay_registry: inlay_registry.clone(),
        host_handle: host_handle.clone(),
        overlay_root_handle: overlay_root_handle.clone(),
        last_viewport: last_viewport.clone(),
        #[cfg(feature = "hub-client")]
        hub_worker: hub_worker.clone(),
        rev,
    };

    // Subscribe component rendering to controller revision changes.
    let _current_rev = rev();

    // Snapshot view state cleanly before building RSX so RefCell is never held across renders.
    let (
        picker_active,
        bounds_state,
        hover_badge,
        pins_snapshot,
        active_pin_id,
        popover_open,
        selected_target,
        draft_comment,
        draft_intent,
        pending_count,
        hub_online,
        queued_count,
    ) = {
        let ctrl = controller.borrow();
        (
            ctrl.picker_active,
            ctrl.hover_bounds.state(),
            ctrl.hover_target.as_ref().map(format_target_badge),
            ctrl.pins.clone(),
            ctrl.active_pin_id.clone(),
            ctrl.popover_open,
            ctrl.selected_target.clone(),
            ctrl.draft_comment.clone(),
            ctrl.draft_intent,
            ctrl.pending_count(),
            ctrl.hub_online,
            ctrl.queued_outbound_count,
        )
    };

    let viewport = read_viewport_size(&host_handle, last_viewport.get());
    last_viewport.set(viewport);

    let overlay_root_style = format!(
        "position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX}; pointer-events: none; overflow: hidden;"
    );

    // Layer 2: Persistent highlight box styling.
    let highlight_style = if bounds_state.visible && bounds_state.current.is_valid() {
        let outset = bounds_state.current.outset(OUTSET_PADDING_PX);
        let r = bounds_state.radii;
        let tl = if r.top_left > 0.0 { r.top_left } else { 2.0 };
        let tr = if r.top_right > 0.0 { r.top_right } else { 2.0 };
        let br = if r.bottom_right > 0.0 {
            r.bottom_right
        } else {
            2.0
        };
        let bl = if r.bottom_left > 0.0 {
            r.bottom_left
        } else {
            2.0
        };
        format!(
            "position: absolute; left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px; \
             z-index: 2; pointer-events: none; box-sizing: border-box; \
             border: 2px solid #3b82f6; background: rgba(59, 130, 246, 0.12); \
             border-radius: {:.2}px {:.2}px {:.2}px {:.2}px;",
            outset.x, outset.y, outset.width, outset.height, tl, tr, br, bl
        )
    } else {
        "position: absolute; left: 0px; top: 0px; width: 0px; height: 0px; \
         z-index: 2; pointer-events: none; display: none;"
            .to_string()
    };

    // Layer 4: Inline popover geometry (strictly viewport-clamped).
    let popover_placement = if popover_open {
        selected_target.as_ref().map(|target| {
            compute_popover_position(
                target.bounds,
                (POPOVER_DEFAULT_WIDTH_PX, POPOVER_DEFAULT_HEIGHT_PX),
                viewport,
                POPOVER_DEFAULT_MARGIN_PX,
            )
        })
    } else {
        None
    };

    let surface_id_move = config.surface_id.clone();
    let surface_id_down = config.surface_id.clone();
    let capture_dir_down = config.capture_dir.clone();

    let mut rt_move = runtime.clone();
    let mut rt_down = runtime.clone();
    let mut rt_submit = runtime.clone();
    let mut rt_cancel = runtime.clone();
    let mut rt_input = runtime.clone();
    let mut rt_toggle = runtime.clone();

    let win_move = maybe_window.clone();
    let win_down = maybe_window.clone();

    let host_handle_mount = host_handle.clone();
    let last_viewport_mount = last_viewport.clone();
    let overlay_handle_mount = overlay_root_handle.clone();

    let online_label = if hub_online {
        "Hub".to_string()
    } else if queued_count > 0 {
        format!("Offline ({queued_count})")
    } else {
        "Offline".to_string()
    };
    let online_dot_color = if hub_online { "#10b981" } else { "#9ca3af" };

    rsx! {
        div {
            style: "display: contents;",
            onmounted: move |evt: Event<MountedData>| {
                if let Some(handle) = evt.downcast::<dioxus_native::NodeHandle>() {
                    if let Some(doc) = handle.try_doc() {
                        let vp = doc.viewport().logical_size();
                        if vp.0.is_finite() && vp.1.is_finite() && vp.0 > 0.0 && vp.1 > 0.0 {
                            last_viewport_mount.set(vp);
                        }
                    }
                    *host_handle_mount.borrow_mut() = Some(handle.clone());
                }
            },

            if has_native_window {
                LensNativeWindowBridge { runtime: runtime.clone() }
            }

            {children}

            div {
                "data-lens-overlay": LENS_OVERLAY_ROOT_VALUE,
                style: "{overlay_root_style}",
                onmounted: move |evt: Event<MountedData>| {
                    if let Some(handle) = evt.downcast::<dioxus_native::NodeHandle>() {
                        *overlay_handle_mount.borrow_mut() = Some(handle.clone());
                    }
                },

                // Layer 1: Picker shield (mounted only when picker_active)
                if picker_active {
                    div {
                        "data-lens-overlay": "shield",
                        style: "position: absolute; inset: 0; z-index: 1; pointer-events: auto; background: transparent; cursor: crosshair;",
                        onpointermove: move |evt: Event<PointerData>| {
                            let coords = evt.client_coordinates();
                            let x = coords.x as f32;
                            let y = coords.y as f32;
                            let overlay_id = rt_move
                                .overlay_root_handle
                                .borrow()
                                .as_ref()
                                .map(|h| h.node_id());
                            let doc_rc = rt_move
                                .host_handle
                                .borrow()
                                .as_ref()
                                .map(|h| h.base_document());
                            if let Some(doc_rc) = doc_rc
                                && let Ok(mut doc) = doc_rc.try_borrow_mut()
                            {
                                let vp = doc.viewport().logical_size();
                                if vp.0.is_finite() && vp.1.is_finite() && vp.0 > 0.0 && vp.1 > 0.0 {
                                    rt_move.last_viewport.set(vp);
                                }
                                let needs_redraw =
                                    rt_move.controller.borrow_mut().on_hover_point_with_inlays(
                                        &mut doc,
                                        overlay_id,
                                        &surface_id_move,
                                        x,
                                        y,
                                        Some(&rt_move.inlay_registry),
                                    );
                                rt_move.bump_rev();
                                if needs_redraw && let Some(win) = win_move.as_ref() {
                                    win.request_redraw();
                                }
                            }
                        },
                        onpointerdown: move |evt: Event<PointerData>| {
                            evt.stop_propagation();
                            evt.prevent_default();
                            if let Some(btn) = evt.trigger_button()
                                && btn != dioxus::html::input_data::MouseButton::Primary
                            {
                                return;
                            }
                            let coords = evt.client_coordinates();
                            let x = coords.x as f32;
                            let y = coords.y as f32;
                            let overlay_id = rt_down
                                .overlay_root_handle
                                .borrow()
                                .as_ref()
                                .map(|h| h.node_id());
                            let doc_rc = rt_down
                                .host_handle
                                .borrow()
                                .as_ref()
                                .map(|h| h.base_document());
                            if let Some(doc_rc) = doc_rc
                                && let Ok(mut doc) = doc_rc.try_borrow_mut()
                            {
                                let vp = doc.viewport().logical_size();
                                if vp.0.is_finite() && vp.1.is_finite() && vp.0 > 0.0 && vp.1 > 0.0 {
                                    rt_down.last_viewport.set(vp);
                                }
                                let selected =
                                    rt_down.controller.borrow_mut().on_click_point_with_inlays(
                                        &mut doc,
                                        overlay_id,
                                        &surface_id_down,
                                        capture_dir_down.as_deref(),
                                        x,
                                        y,
                                        Some(&rt_down.inlay_registry),
                                    );
                                if let Some(desc) = selected {
                                    #[cfg(feature = "hub-client")]
                                    rt_down.send_hub(HubCommand::PublishSelection(Some(desc)));
                                    #[cfg(not(feature = "hub-client"))]
                                    let _ = desc;
                                    rt_down.bump_rev();
                                    if let Some(win) = win_down.as_ref() {
                                        win.request_redraw();
                                    }
                                }
                            }
                        },
                    }
                }

                // Layer 2: Persistent highlight box
                div {
                    "data-lens-overlay": "highlight",
                    style: "{highlight_style}",
                    if bounds_state.visible && let Some(ref badge) = hover_badge {
                        div {
                            "data-lens-overlay": "highlight-badge",
                            style: "position: absolute; left: 0px; top: -22px; pointer-events: none; \
                                    padding: 2px 6px; border-radius: 4px; background: #1d4ed8; \
                                    color: #ffffff; font-size: 11px; font-family: monospace; white-space: nowrap;",
                            "{badge}"
                        }
                    }
                }

                // Layer 3: Numbered pin badges
                for (idx, pin) in pins_snapshot.iter().enumerate() {
                    {
                        let pin_num = idx + 1;
                        let pin_id = pin.annotation.id.clone();
                        let bg = pin_status_color(pin.annotation.status);
                        let border_style = if pin.orphaned {
                            "2px dashed #ffffff"
                        } else {
                            "2px solid #ffffff"
                        };
                        let raw_px = pin.rect.x + pin.rect.width * pin.annotation.pin_offset[0] - 12.0;
                        let raw_py = pin.rect.y + pin.rect.height * pin.annotation.pin_offset[1] - 12.0;
                        let px = raw_px.clamp(0.0, (viewport.0 - 24.0).max(0.0));
                        let py = raw_py.clamp(0.0, (viewport.1 - 24.0).max(0.0));
                        let reply_count = pin.annotation.thread.len();
                        let status_sym = pin_status_symbol(pin.annotation.status);
                        let label = if reply_count > 0 {
                            format!("{pin_num}{status_sym}·{reply_count}")
                        } else if !status_sym.is_empty() {
                            format!("{pin_num}{status_sym}")
                        } else {
                            format!("{pin_num}")
                        };
                        let pin_style = format!(
                            "position: absolute; left: {px:.2}px; top: {py:.2}px; min-width: 24px; height: 24px; \
                             padding: 0 5px; border-radius: 999px; background: {bg}; color: #ffffff; \
                             border: {border_style}; box-sizing: border-box; z-index: 3; pointer-events: auto; \
                             font-size: 11px; font-weight: 600; display: flex; align-items: center; \
                             justify-content: center; cursor: pointer;"
                        );
                        let is_active = active_pin_id.as_deref() == Some(pin_id.as_str());
                        let mut rt_pin = runtime.clone();
                        rsx! {
                            button {
                                key: "{pin_id}",
                                "data-lens-overlay": "pin",
                                "data-lens-pin-id": "{pin_id}",
                                "data-lens-orphaned": if pin.orphaned { "true" } else { "false" },
                                style: "{pin_style}",
                                onclick: move |evt| {
                                    evt.stop_propagation();
                                    {
                                        let mut ctrl = rt_pin.controller.borrow_mut();
                                        if ctrl.active_pin_id.as_deref() == Some(pin_id.as_str()) {
                                            ctrl.active_pin_id = None;
                                        } else {
                                            ctrl.active_pin_id = Some(pin_id.clone());
                                        }
                                    }
                                    rt_pin.bump_rev();
                                },
                                "{label}"
                            }
                            if is_active {
                                {
                                    let card = compute_popover_position(
                                        pin.rect,
                                        (260.0, 120.0),
                                        viewport,
                                        POPOVER_DEFAULT_MARGIN_PX,
                                    );
                                    let card_style = format!(
                                        "position: absolute; left: {:.2}px; top: {:.2}px; width: {:.2}px; \
                                         max-height: {:.2}px; z-index: 3; pointer-events: auto; \
                                         box-sizing: border-box; padding: 8px 10px; border-radius: 8px; \
                                         background: #111827; color: #f9fafb; border: 1px solid #374151; \
                                         font-size: 12px; overflow: auto;",
                                        card.x, card.y, card.width, card.height
                                    );
                                    let status_text = pin.annotation.status.as_str();
                                    let comment_text = pin.annotation.comment.clone();
                                    let latest_reply = pin.annotation.thread.last().map(|m| m.content.clone());
                                    rsx! {
                                        div {
                                            "data-lens-overlay": "pin-detail",
                                            style: "{card_style}",
                                            div {
                                                style: "font-weight: 600; margin-bottom: 4px;",
                                                "#{pin_num} [{status_text}]"
                                            }
                                            div { "{comment_text}" }
                                            if let Some(reply) = latest_reply {
                                                div {
                                                    style: "margin-top: 6px; padding-top: 4px; border-top: 1px solid #374151; color: #93c5fd;",
                                                    "{reply}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Layer 4: Viewport-clamped inline annotation popover
                if let (Some(target), Some(placement)) = (selected_target.as_ref(), popover_placement) {
                    {
                        let summary = format_target_badge(target);
                        let dims = format!(
                            "{}×{}",
                            target.bounds.width.round() as i32,
                            target.bounds.height.round() as i32
                        );
                        let popover_style = format!(
                            "position: absolute; left: {:.2}px; top: {:.2}px; width: {:.2}px; height: {:.2}px; \
                             z-index: 4; pointer-events: auto; box-sizing: border-box; overflow: hidden; \
                             padding: 10px; border-radius: 8px; background: #111827; color: #f9fafb; \
                             border: 1px solid #374151; display: flex; flex-direction: column; gap: 8px; \
                             font-family: sans-serif; font-size: 12px;",
                            placement.x, placement.y, placement.width, placement.height
                        );

                        let intents = [
                            (AnnotationIntent::Fix, "Fix"),
                            (AnnotationIntent::Change, "Change"),
                            (AnnotationIntent::Question, "Question"),
                            (AnnotationIntent::Approve, "Approve"),
                        ];

                        rsx! {
                            div {
                                "data-lens-overlay": "popover",
                                style: "{popover_style}",
                                div {
                                    style: "display: flex; justify-content: space-between; align-items: center; gap: 6px;",
                                    span {
                                        style: "font-family: monospace; font-weight: 600; color: #93c5fd; overflow: hidden;",
                                        "{summary}"
                                    }
                                    span {
                                        style: "color: #9ca3af; font-size: 11px;",
                                        "{dims}"
                                    }
                                }
                                div {
                                    style: "display: flex; gap: 4px; flex-wrap: wrap;",
                                    for (intent, label) in intents {
                                        {
                                            let selected = draft_intent == intent;
                                            let pill_style = if selected {
                                                "padding: 2px 7px; border-radius: 999px; border: 1px solid #60a5fa; \
                                                 background: #2563eb; color: #ffffff; font-size: 11px; cursor: pointer;"
                                            } else {
                                                "padding: 2px 7px; border-radius: 999px; border: 1px solid #4b5563; \
                                                 background: #1f2937; color: #d1d5db; font-size: 11px; cursor: pointer;"
                                            };
                                            let mut rt_intent = runtime.clone();
                                            rsx! {
                                                button {
                                                    "data-lens-overlay": "intent-pill",
                                                    style: "{pill_style}",
                                                    onclick: move |evt| {
                                                        evt.stop_propagation();
                                                        rt_intent.controller.borrow_mut().draft_intent = intent;
                                                        rt_intent.bump_rev();
                                                    },
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }
                                }
                                input {
                                    "data-lens-overlay": "comment-input",
                                    r#type: "text",
                                    placeholder: "Add note for agent...",
                                    value: "{draft_comment}",
                                    style: "width: 100%; box-sizing: border-box; padding: 6px 8px; border-radius: 6px; \
                                            border: 1px solid #4b5563; background: #1f2937; color: #f9fafb; font-size: 12px;",
                                    oninput: move |evt| {
                                        rt_input.controller.borrow_mut().draft_comment = evt.value();
                                        rt_input.bump_rev();
                                    },
                                }
                                div {
                                    style: "display: flex; justify-content: flex-end; gap: 6px;",
                                    button {
                                        "data-lens-overlay": "popover-cancel",
                                        style: "padding: 4px 10px; border-radius: 6px; border: 1px solid #4b5563; \
                                                background: transparent; color: #d1d5db; font-size: 12px; cursor: pointer;",
                                        onclick: move |evt| {
                                            evt.stop_propagation();
                                            rt_cancel.controller.borrow_mut().handle_escape();
                                            rt_cancel.bump_rev();
                                        },
                                        "Cancel"
                                    }
                                    button {
                                        "data-lens-overlay": "popover-submit",
                                        style: "padding: 4px 10px; border-radius: 6px; border: 0; \
                                                background: #2563eb; color: #ffffff; font-size: 12px; font-weight: 600; cursor: pointer;",
                                        onclick: move |evt| {
                                            evt.stop_propagation();
                                            let submitted = rt_submit
                                                .controller
                                                .borrow_mut()
                                                .submit_draft(current_time_ms());
                                            if let Ok(ann) = submitted {
                                                #[cfg(feature = "hub-client")]
                                                rt_submit.send_hub(HubCommand::CreateAnnotation(ann));
                                                #[cfg(not(feature = "hub-client"))]
                                                let _ = ann;
                                                rt_submit.bump_rev();
                                            }
                                        },
                                        "Submit"
                                    }
                                }
                            }
                        }
                    }
                }

                // Layer 5: Compact bottom-right floating toolbar pill
                div {
                    "data-lens-overlay": "toolbar",
                    style: "position: absolute; bottom: 16px; right: 16px; z-index: 5; pointer-events: auto; \
                            display: flex; align-items: center; gap: 8px; padding: 6px 10px; border-radius: 999px; \
                            background: #111827; color: #f9fafb; border: 1px solid #374151; font-size: 12px; \
                            font-family: sans-serif;",
                    button {
                        "data-lens-overlay": "picker-toggle",
                        style: if picker_active {
                            "padding: 3px 9px; border-radius: 999px; border: 0; background: #2563eb; color: #ffffff; font-size: 12px; cursor: pointer;"
                        } else {
                            "padding: 3px 9px; border-radius: 999px; border: 1px solid #4b5563; background: #1f2937; color: #f9fafb; font-size: 12px; cursor: pointer;"
                        },
                        onclick: move |evt| {
                            evt.stop_propagation();
                            let _active_now = {
                                let mut ctrl = rt_toggle.controller.borrow_mut();
                                ctrl.toggle_picker();
                                ctrl.picker_active
                            };
                            #[cfg(feature = "hub-client")]
                            rt_toggle.send_hub(HubCommand::SetPickerMode(_active_now));
                            rt_toggle.bump_rev();
                        },
                        if picker_active { "Picking" } else { "Inspect" }
                    }
                    span {
                        "data-lens-overlay": "pending-badge",
                        style: "padding: 2px 6px; border-radius: 999px; background: #1f2937; color: #fbbf24; font-size: 11px; font-weight: 600;",
                        "{pending_count}"
                    }
                    span {
                        "data-lens-overlay": "hub-status",
                        style: "display: flex; align-items: center; gap: 4px; font-size: 11px; color: #d1d5db;",
                        span {
                            style: "width: 7px; height: 7px; border-radius: 999px; background: {online_dot_color}; display: inline-block;",
                        }
                        "{online_label}"
                    }
                }
            }
        }
    }
}
