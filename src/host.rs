use dioxus::prelude::*;

pub use crate::host_overlay::LensHostConfig;

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use std::cell::{Cell, RefCell};
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use std::rc::Rc;
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use std::sync::Arc;
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use std::time::{Duration, Instant};

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use dioxus_native::winit::event::{ElementState, WindowEvent};
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use dioxus_native::winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use dioxus_native::winit::window::Window;
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use lenscore::{AnnotationIntent, Rect};

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use crate::controller::{LensController, current_time_ms};
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use crate::host_overlay::{
    LENS_OVERLAY_ROOT_VALUE, LensOverlayLayers, OverlaySnapshot, overlay_root_style,
};
#[cfg(all(feature = "blitz-native", feature = "hub-client", not(target_arch = "wasm32")))]
use crate::hub_sync::{HubCommand, HubSyncConfig, HubSyncWorker};
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
use crate::inlay::LensInlayRegistry;

#[cfg(all(target_os = "macos", feature = "blitz-native", feature = "hub-client", not(target_arch = "wasm32")))]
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

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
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

/// Window within which a DOM `keydown(Escape)` event following a physical winit
/// `WindowEvent::KeyboardInput(Escape)` is treated as the paired synthetic reflection
/// of the same key press and suppressed to prevent double-closing two overlay levels.
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
const WINIT_DOM_ESCAPE_DEDUP_WINDOW: Duration = Duration::from_millis(50);

/// Coordinates `Escape` handling between physical winit `WindowEvent::KeyboardInput`
/// and DOM `onkeydown` (such as synthetic `blitz-host key Escape` events) so both
/// close one overlay level cleanly without double-closing on physical presses.
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
#[derive(Debug, Default)]
pub struct NativeEscapeDedup {
    last_winit_escape: Cell<Option<Instant>>,
}

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
impl NativeEscapeDedup {
    pub const fn new() -> Self {
        Self {
            last_winit_escape: Cell::new(None),
        }
    }

    /// Handles a physical winit `Escape` press, recording a short dedup stamp so the
    /// immediately following Blitz DOM `keydown` reflection does not close a second level.
    pub fn handle_winit_escape(
        &self,
        controller: &mut LensController,
        now: Instant,
    ) -> (bool, bool, bool) {
        let was_picking = controller.picker_active;
        let handled = controller.handle_escape();
        if handled {
            self.last_winit_escape.set(Some(now));
        }
        (
            handled,
            controller.picker_active,
            was_picking != controller.picker_active,
        )
    }

    /// Handles a DOM `keydown(Escape)` event, suppressing it once if it falls within
    /// [`WINIT_DOM_ESCAPE_DEDUP_WINDOW`] of a physical winit `Escape` that was just handled.
    pub fn handle_dom_escape(
        &self,
        controller: &mut LensController,
        now: Instant,
    ) -> (bool, bool, bool) {
        if let Some(prev) = self.last_winit_escape.take()
            && now.saturating_duration_since(prev) < WINIT_DOM_ESCAPE_DEDUP_WINDOW
        {
            return (false, controller.picker_active, false);
        }
        let was_picking = controller.picker_active;
        let handled = controller.handle_escape();
        (
            handled,
            controller.picker_active,
            was_picking != controller.picker_active,
        )
    }
}

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
#[derive(Clone)]
struct SharedHostRuntime {
    controller: Rc<RefCell<LensController>>,
    inlay_registry: LensInlayRegistry,
    host_handle: Rc<RefCell<Option<dioxus_native::NodeHandle>>>,
    overlay_root_handle: Rc<RefCell<Option<dioxus_native::NodeHandle>>>,
    last_viewport: Rc<Cell<(f32, f32)>>,
    escape_dedup: Rc<NativeEscapeDedup>,
    #[cfg(feature = "hub-client")]
    hub_worker: Rc<RefCell<Option<HubSyncWorker>>>,
    rev: Signal<u64>,
}

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
impl PartialEq for SharedHostRuntime {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.controller, &other.controller)
    }
}

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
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

#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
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
                    rt_for_event
                        .escape_dedup
                        .handle_winit_escape(&mut ctrl, Instant::now())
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

/// Interactive Lens overlay host component for Dioxus applications.
///
/// Dispatches via 3 mutually exclusive target/feature implementations:
/// - `all(feature = "web-dom", target_arch = "wasm32")` -> Browser Web DOM runtime
/// - `all(feature = "blitz-native", not(target_arch = "wasm32"))` -> Blitz Native runtime
/// - `all(feature = "web-dom", not(feature = "blitz-native"), not(target_arch = "wasm32"))` ->
///   non-wasm host passthrough fallback
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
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

    let escape_dedup = use_hook(|| Rc::new(NativeEscapeDedup::new()));

    let runtime = SharedHostRuntime {
        controller: controller.clone(),
        inlay_registry: inlay_registry.clone(),
        host_handle: host_handle.clone(),
        overlay_root_handle: overlay_root_handle.clone(),
        last_viewport: last_viewport.clone(),
        escape_dedup,
        #[cfg(feature = "hub-client")]
        hub_worker: hub_worker.clone(),
        rev,
    };

    // Subscribe component rendering to controller revision changes.
    let _current_rev = rev();

    // Snapshot view state cleanly before building RSX so RefCell is never held across renders.
    let snapshot = {
        let ctrl = controller.borrow();
        OverlaySnapshot::from_controller(&ctrl)
    };
    let picker_active = snapshot.picker_active;

    let viewport = read_viewport_size(&host_handle, last_viewport.get());
    last_viewport.set(viewport);

    let root_style = overlay_root_style();

    let surface_id_move = config.surface_id.clone();
    let surface_id_down = config.surface_id.clone();
    let capture_dir_down = config.capture_dir.clone();

    let mut rt_keydown = runtime.clone();
    let mut rt_move = runtime.clone();
    let mut rt_down = runtime.clone();
    let mut rt_pin = runtime.clone();
    let mut rt_intent = runtime.clone();
    let mut rt_submit = runtime.clone();
    let mut rt_cancel = runtime.clone();
    let mut rt_input = runtime.clone();
    let mut rt_toggle = runtime.clone();

    let win_keydown = maybe_window.clone();
    let win_move = maybe_window.clone();
    let win_down = maybe_window.clone();

    let host_handle_mount = host_handle.clone();
    let last_viewport_mount = last_viewport.clone();
    let overlay_handle_mount = overlay_root_handle.clone();

    rsx! {
        div {
            style: "display: contents;",
            onkeydown: move |evt: Event<KeyboardData>| {
                if evt.key()
                    == dioxus::html::input_data::keyboard_types::Key::Named(
                        dioxus::html::input_data::keyboard_types::NamedKey::Escape,
                    )
                    && !evt.is_auto_repeating()
                {
                    let (handled, _picker_after, _picker_changed) = {
                        let mut ctrl = rt_keydown.controller.borrow_mut();
                        rt_keydown
                            .escape_dedup
                            .handle_dom_escape(&mut ctrl, Instant::now())
                    };
                    if handled {
                        evt.stop_propagation();
                        evt.prevent_default();
                        #[cfg(feature = "hub-client")]
                        if _picker_changed {
                            rt_keydown.send_hub(HubCommand::SetPickerMode(_picker_after));
                        }
                        rt_keydown.bump_rev();
                        if let Some(win) = win_keydown.as_ref() {
                            win.request_redraw();
                        }
                    }
                }
            },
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
                style: "{root_style}",
                onmounted: move |evt: Event<MountedData>| {
                    if let Some(handle) = evt.downcast::<dioxus_native::NodeHandle>() {
                        *overlay_handle_mount.borrow_mut() = Some(handle.clone());
                    }
                },

                // Layer 1: Picker shield (mounted only when picker_active)
                if picker_active {
                    div {
                        "data-lens-overlay": "shield",
                        tabindex: -1,
                        style: "position: absolute; inset: 0; z-index: 1; pointer-events: auto; background: transparent; cursor: crosshair; outline: none;",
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

                // Layers 2-5: Shared highlight box, pins, popover, and floating toolbar pill
                LensOverlayLayers {
                    snapshot,
                    viewport,
                    on_toggle_pin: move |pin_id: String| {
                        {
                            let mut ctrl = rt_pin.controller.borrow_mut();
                            if ctrl.active_pin_id.as_deref() == Some(pin_id.as_str()) {
                                ctrl.active_pin_id = None;
                            } else {
                                ctrl.active_pin_id = Some(pin_id);
                            }
                        }
                        rt_pin.bump_rev();
                    },
                    on_select_intent: move |intent: AnnotationIntent| {
                        rt_intent.controller.borrow_mut().draft_intent = intent;
                        rt_intent.bump_rev();
                    },
                    on_comment_input: move |value: String| {
                        rt_input.controller.borrow_mut().draft_comment = value;
                        rt_input.bump_rev();
                    },
                    on_popover_cancel: move |_| {
                        rt_cancel.controller.borrow_mut().handle_escape();
                        rt_cancel.bump_rev();
                    },
                    on_popover_submit: move |_| {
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
                    on_toggle_picker: move |_| {
                        let _active_now = {
                            let mut ctrl = rt_toggle.controller.borrow_mut();
                            ctrl.toggle_picker();
                            ctrl.picker_active
                        };
                        #[cfg(feature = "hub-client")]
                        rt_toggle.send_hub(HubCommand::SetPickerMode(_active_now));
                        rt_toggle.bump_rev();
                    },
                }
            }
        }
    }
}

/// Interactive Lens overlay host component for browser Web DOM (`dioxus-web`) applications.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[component]
pub fn LensHost(children: Element, #[props(default)] config: LensHostConfig) -> Element {
    rsx! {
        crate::web::host::WebLensHost {
            config,
            {children}
        }
    }
}

/// Non-wasm host passthrough fallback when compiled with `web-dom` without `blitz-native`.
#[cfg(all(
    feature = "web-dom",
    not(feature = "blitz-native"),
    not(target_arch = "wasm32")
))]
#[component]
pub fn LensHost(children: Element, #[props(default)] config: LensHostConfig) -> Element {
    let _ = config;
    rsx! { {children} }
}
