use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use dioxus::prelude::*;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use lenscore::{AnnotationIntent, Rect};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen::JsCast;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen::closure::Closure;

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::controller::{LensController, TargetResolution, current_time_ms, monotonic_now_ms};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::host_overlay::{
    LENS_OVERLAY_ROOT_VALUE, LensHostConfig, LensOverlayLayers, OverlaySnapshot, overlay_root_style,
};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::inlay::LensInlayRegistry;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::web::descriptor::{
    WebElementRegistry, is_event_target_in_overlay, is_node_in_overlay,
    resolve_web_hit_target_descriptor, resolve_web_inlay_target_in_viewport,
};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::web::hub_sync::{WebHubInboundEvent, WebHubSyncClient};

static WEB_RAF_TICK_COUNT: AtomicU64 = AtomicU64::new(0);

/// Returns the cumulative number of browser `requestAnimationFrame` ticks executed by
/// `<LensHost>` (used for `FM-W3.10` quiescence verification).
pub fn web_raf_tick_count() -> u64 {
    WEB_RAF_TICK_COUNT.load(Ordering::Relaxed)
}

/// Resets the browser `requestAnimationFrame` tick counter to `0`.
pub fn reset_web_raf_tick_count() {
    WEB_RAF_TICK_COUNT.store(0, Ordering::Relaxed);
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn read_window_viewport() -> (f32, f32) {
    if let Some(win) = web_sys::window() {
        let w = win
            .inner_width()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32;
        let h = win
            .inner_height()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32;
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            return (w, h);
        }
    }
    (800.0, 600.0)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[inline]
fn bump_rev_if_alive(mut rev: Signal<u64>, disposed: &Cell<bool>) {
    if disposed.get() {
        return;
    }
    let next = rev.peek().wrapping_add(1);
    rev.set(next);
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct RafInner {
    scheduled_handle: Option<i32>,
    pending_refresh: bool,
    last_frame_ms: Option<f64>,
    disposed: bool,
    callback: Option<Closure<dyn FnMut(f64)>>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[derive(Clone)]
struct WebRafDriver {
    inner: Rc<RefCell<RafInner>>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl WebRafDriver {
    fn new(
        controller: Rc<RefCell<LensController>>,
        element_registry: Rc<RefCell<WebElementRegistry>>,
        inlay_registry: LensInlayRegistry,
        last_viewport: Rc<Cell<(f32, f32)>>,
        disposed_flag: Rc<Cell<bool>>,
        rev: Signal<u64>,
    ) -> Self {
        let inner = Rc::new(RefCell::new(RafInner {
            scheduled_handle: None,
            pending_refresh: false,
            last_frame_ms: None,
            disposed: false,
            callback: None,
        }));

        let inner_weak = Rc::downgrade(&inner);
        let cb = Closure::wrap(Box::new(move |_ts: f64| {
            let Some(inner_rc) = inner_weak.upgrade() else {
                return;
            };

            let dt_ms = {
                let mut state = inner_rc.borrow_mut();
                state.scheduled_handle = None;
                if state.disposed || disposed_flag.get() {
                    state.last_frame_ms = None;
                    return;
                }
                state.pending_refresh = false;
                let now = monotonic_now_ms();
                state
                    .last_frame_ms
                    .replace(now)
                    .map(|prev| (now - prev).clamp(0.0, 100.0))
                    .unwrap_or(16.666_666)
            };

            WEB_RAF_TICK_COUNT.fetch_add(1, Ordering::Relaxed);

            let mut dirty = false;
            let new_vp = read_window_viewport();
            if new_vp != last_viewport.get() {
                last_viewport.set(new_vp);
                dirty = true;
            }

            let mut still_animating = false;
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                let mut ctrl = controller.borrow_mut();
                let before_bounds = ctrl.hover_bounds.state();
                let before_hover_key = ctrl
                    .hover_target
                    .as_ref()
                    .map(|t| (t.node_id, t.inlay_slot_id.clone()));
                let before_popover = ctrl.popover_open;
                let before_selected_bounds = ctrl.selected_target.as_ref().map(|t| t.bounds);
                let before_pins: Vec<(Rect, bool)> =
                    ctrl.pins.iter().map(|p| (p.rect, p.orphaned)).collect();

                still_animating = ctrl.tick_frame_with_resolver(dt_ms, |target| {
                    if target.inlay_slot_id.is_some() {
                        if let Some(resolved) =
                            resolve_web_inlay_target_in_viewport(&doc, target, &inlay_registry)
                        {
                            TargetResolution::Resolved {
                                bounds: resolved.bounds,
                                border_radii: Some(resolved.border_radii),
                                rematched_node_id: resolved.rematched_node_id,
                            }
                        } else {
                            TargetResolution::Detached
                        }
                    } else {
                        element_registry.borrow_mut().resolve_target(&doc, target)
                    }
                });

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
                bump_rev_if_alive(rev, &disposed_flag);
            }

            let mut state = inner_rc.borrow_mut();
            if state.disposed || disposed_flag.get() {
                state.last_frame_ms = None;
                return;
            }
            if still_animating || state.pending_refresh {
                if state.scheduled_handle.is_none()
                    && let Some(cb_ref) = state.callback.as_ref()
                    && let Some(win) = web_sys::window()
                    && let Ok(handle) =
                        win.request_animation_frame(cb_ref.as_ref().unchecked_ref())
                {
                    state.scheduled_handle = Some(handle);
                }
            } else {
                // Idle: clear `last_frame_ms` so the next animation burst starts cleanly
                // with a normal frame delta instead of jumping across idle time.
                state.last_frame_ms = None;
            }
        }) as Box<dyn FnMut(f64)>);

        inner.borrow_mut().callback = Some(cb);
        Self { inner }
    }

    fn request_frame(&self) {
        let mut state = self.inner.borrow_mut();
        if state.disposed {
            return;
        }
        state.pending_refresh = true;
        if state.scheduled_handle.is_some() {
            return;
        }
        if let Some(cb_ref) = state.callback.as_ref()
            && let Some(win) = web_sys::window()
            && let Ok(handle) = win.request_animation_frame(cb_ref.as_ref().unchecked_ref())
        {
            state.scheduled_handle = Some(handle);
        }
    }

    fn dispose(&self) {
        let mut state = self.inner.borrow_mut();
        state.disposed = true;
        state.pending_refresh = false;
        state.last_frame_ms = None;
        if let Some(handle) = state.scheduled_handle.take()
            && let Some(win) = web_sys::window()
        {
            let _ = win.cancel_animation_frame(handle);
        }
        state.callback = None;
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct RegisteredWindowListener {
    event_name: &'static str,
    capture: bool,
    closure: Closure<dyn FnMut(web_sys::Event)>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
type MutationObserverCallback = Closure<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>;

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct ActiveMutationObserver {
    observer: web_sys::MutationObserver,
    _callback: MutationObserverCallback,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct WebWindowListenersGuard {
    listeners: Vec<RegisteredWindowListener>,
    mutation_observer: Option<ActiveMutationObserver>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl WebWindowListenersGuard {
    fn add_listener<F>(
        &mut self,
        win: &web_sys::Window,
        event_name: &'static str,
        capture: bool,
        passive: bool,
        handler: F,
    ) where
        F: FnMut(web_sys::Event) + 'static,
    {
        let closure = Closure::wrap(Box::new(handler) as Box<dyn FnMut(web_sys::Event)>);
        let options = web_sys::AddEventListenerOptions::new();
        options.set_capture(capture);
        options.set_passive(passive);
        if win
            .add_event_listener_with_callback_and_add_event_listener_options(
                event_name,
                closure.as_ref().unchecked_ref(),
                &options,
            )
            .is_ok()
        {
            self.listeners.push(RegisteredWindowListener {
                event_name,
                capture,
                closure,
            });
        }
    }

    fn detach_all(&mut self) {
        if let Some(win) = web_sys::window() {
            for listener in self.listeners.drain(..) {
                let _ = win.remove_event_listener_with_callback_and_bool(
                    listener.event_name,
                    listener.closure.as_ref().unchecked_ref(),
                    listener.capture,
                );
            }
        } else {
            self.listeners.clear();
        }
        if let Some(active) = self.mutation_observer.take() {
            active.observer.disconnect();
        }
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl Drop for WebWindowListenersGuard {
    fn drop(&mut self) {
        self.detach_all();
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn mutation_records_affect_app_elements(records: &js_sys::Array) -> bool {
    let len = records.length();
    for i in 0..len {
        let Ok(record) = records.get(i).dyn_into::<web_sys::MutationRecord>() else {
            continue;
        };
        if let Some(target) = record.target()
            && is_node_in_overlay(&target)
        {
            continue;
        }
        let added = record.added_nodes();
        for j in 0..added.length() {
            if let Some(node) = added.item(j)
                && node.node_type() == web_sys::Node::ELEMENT_NODE
                && !is_node_in_overlay(&node)
            {
                return true;
            }
        }
        let removed = record.removed_nodes();
        for j in 0..removed.length() {
            if let Some(node) = removed.item(j)
                && node.node_type() == web_sys::Node::ELEMENT_NODE
                && !is_node_in_overlay(&node)
            {
                return true;
            }
        }
    }
    false
}

/// Interactive browser Web DOM Lens host component (`wasm32` + `web-dom`).
///
/// Provides [`LensInlayRegistry`] context so descendant WebGL2 `<UiCanvas>` surfaces
/// automatically enter Dual-Lane Inlay mode, installs capture-phase `window` listeners
/// with RAII cleanup, drives an on-demand `requestAnimationFrame` loop (`0 rAF/sec` idle),
/// syncs over `WebHubSyncClient` HTTP+SSE, and renders shared [`LensOverlayLayers`].
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[component]
pub fn WebLensHost(children: Element, #[props(default)] config: LensHostConfig) -> Element {
    let rev = use_signal(|| 0u64);
    let disposed = use_hook(|| Rc::new(Cell::new(false)));

    let controller = use_hook(|| {
        let mut ctrl = LensController::new(config.reduced_motion);
        ctrl.set_picker_active(config.initial_picker_active);
        Rc::new(RefCell::new(ctrl))
    });

    let inlay_registry = use_hook(LensInlayRegistry::default);
    use_hook(|| {
        provide_context(inlay_registry.clone());
    });

    let element_registry = use_hook(|| Rc::new(RefCell::new(WebElementRegistry::new())));
    let last_viewport = use_hook(|| Rc::new(Cell::new(read_window_viewport())));

    let raf_driver = use_hook(|| {
        WebRafDriver::new(
            Rc::clone(&controller),
            Rc::clone(&element_registry),
            inlay_registry.clone(),
            Rc::clone(&last_viewport),
            Rc::clone(&disposed),
            rev,
        )
    });

    let hub_client = use_hook(|| {
        if !config.enable_hub_sync {
            return Rc::new(RefCell::new(None::<WebHubSyncClient>));
        }
        let ctrl_cb = Rc::clone(&controller);
        let disposed_cb = Rc::clone(&disposed);
        let on_inbound: Rc<dyn Fn(WebHubInboundEvent)> = Rc::new(move |evt| {
            if disposed_cb.get() {
                return;
            }
            {
                let mut ctrl = ctrl_cb.borrow_mut();
                match evt {
                    WebHubInboundEvent::ConnectionState {
                        online,
                        session_id,
                        queued_count,
                    } => {
                        ctrl.hub_online = online;
                        if let Some(sid) = session_id {
                            ctrl.session_id = Some(sid);
                        }
                        ctrl.queued_outbound_count = queued_count;
                    }
                    WebHubInboundEvent::AnnotationIdRebound {
                        local_id,
                        server_id,
                    } => {
                        ctrl.rebind_annotation_id(&local_id, &server_id);
                    }
                    WebHubInboundEvent::RemoteEvent(envelope) => {
                        ctrl.apply_hub_event(&envelope.event);
                    }
                }
            }
            bump_rev_if_alive(rev, &disposed_cb);
        });

        let client = WebHubSyncClient::start(
            config.hub_url.clone(),
            config.hub_token.clone(),
            config.surface_id.clone(),
            on_inbound,
        );
        Rc::new(RefCell::new(Some(client)))
    });

    let listeners_guard = use_hook(|| {
        let mut guard = WebWindowListenersGuard {
            listeners: Vec::new(),
            mutation_observer: None,
        };

        if let Some(win) = web_sys::window() {
            // 1. Capture-phase `pointermove`: live hover hit-test + on-demand rAF glide.
            {
                let ctrl_rc = Rc::clone(&controller);
                let elem_reg = Rc::clone(&element_registry);
                let inlays = inlay_registry.clone();
                let raf = raf_driver.clone();
                let disposed_rc = Rc::clone(&disposed);
                let surface_id = config.surface_id.clone();
                guard.add_listener(&win, "pointermove", true, true, move |evt| {
                    if disposed_rc.get() || !ctrl_rc.borrow().picker_active {
                        return;
                    }
                    if is_event_target_in_overlay(&evt) {
                        return;
                    }
                    let Ok(pe) = evt.dyn_into::<web_sys::PointerEvent>() else {
                        return;
                    };
                    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
                        return;
                    };
                    let x = pe.client_x() as f32;
                    let y = pe.client_y() as f32;
                    let desc = {
                        let mut reg = elem_reg.borrow_mut();
                        resolve_web_hit_target_descriptor(&doc, &surface_id, x, y, &mut reg, &inlays)
                    };
                    let (changed, animating) = {
                        let mut ctrl = ctrl_rc.borrow_mut();
                        let changed = ctrl.on_hover_target(desc);
                        (changed, ctrl.hover_bounds.state().animating)
                    };
                    if changed {
                        bump_rev_if_alive(rev, &disposed_rc);
                    }
                    if animating {
                        raf.request_frame();
                    }
                });
            }

            // 2. Capture-phase `pointerdown`: intercept + select target + open popover (0 click leak).
            {
                let ctrl_rc = Rc::clone(&controller);
                let elem_reg = Rc::clone(&element_registry);
                let inlays = inlay_registry.clone();
                let hub_rc = Rc::clone(&hub_client);
                let raf = raf_driver.clone();
                let disposed_rc = Rc::clone(&disposed);
                let surface_id = config.surface_id.clone();
                guard.add_listener(&win, "pointerdown", true, false, move |evt| {
                    if disposed_rc.get() || !ctrl_rc.borrow().picker_active {
                        return;
                    }
                    if is_event_target_in_overlay(&evt) {
                        return;
                    }
                    evt.prevent_default();
                    evt.stop_propagation();
                    evt.stop_immediate_propagation();

                    let Ok(pe) = evt.dyn_into::<web_sys::PointerEvent>() else {
                        return;
                    };
                    if pe.button() != 0 {
                        return;
                    }
                    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
                        return;
                    };
                    let x = pe.client_x() as f32;
                    let y = pe.client_y() as f32;
                    let desc = {
                        let mut reg = elem_reg.borrow_mut();
                        resolve_web_hit_target_descriptor(&doc, &surface_id, x, y, &mut reg, &inlays)
                    };
                    if let Some(target) = desc {
                        let (accepted, animating) = {
                            let mut ctrl = ctrl_rc.borrow_mut();
                            let accepted = ctrl.on_click_target(
                                target.clone(),
                                x,
                                y,
                                None,
                                current_time_ms(),
                            );
                            (accepted, ctrl.hover_bounds.state().animating)
                        };
                        if accepted {
                            if let Some(client) = hub_rc.borrow().as_ref() {
                                client.publish_selection(Some(target));
                            }
                            bump_rev_if_alive(rev, &disposed_rc);
                            if animating {
                                raf.request_frame();
                            }
                        }
                    }
                });
            }

            // 3. Capture-phase `pointerup`: block completion leak while picking.
            {
                let ctrl_rc = Rc::clone(&controller);
                let disposed_rc = Rc::clone(&disposed);
                guard.add_listener(&win, "pointerup", true, false, move |evt| {
                    if disposed_rc.get() || !ctrl_rc.borrow().picker_active {
                        return;
                    }
                    if is_event_target_in_overlay(&evt) {
                        return;
                    }
                    evt.prevent_default();
                    evt.stop_propagation();
                    evt.stop_immediate_propagation();
                });
            }

            // 4. Capture-phase `click`: block button/link/canvas click leak while picking.
            {
                let ctrl_rc = Rc::clone(&controller);
                let disposed_rc = Rc::clone(&disposed);
                guard.add_listener(&win, "click", true, false, move |evt| {
                    if disposed_rc.get() || !ctrl_rc.borrow().picker_active {
                        return;
                    }
                    if is_event_target_in_overlay(&evt) {
                        return;
                    }
                    evt.prevent_default();
                    evt.stop_propagation();
                    evt.stop_immediate_propagation();
                });
            }

            // 5. Capture-phase `keydown`: Escape and Cmd/Ctrl+Shift+L work EVEN inside comment input.
            {
                let ctrl_rc = Rc::clone(&controller);
                let hub_rc = Rc::clone(&hub_client);
                let disposed_rc = Rc::clone(&disposed);
                guard.add_listener(&win, "keydown", true, false, move |evt| {
                    if disposed_rc.get() {
                        return;
                    }
                    let Ok(ke) = evt.dyn_into::<web_sys::KeyboardEvent>() else {
                        return;
                    };
                    if ke.repeat() {
                        return;
                    }
                    let key = ke.key();
                    let code = ke.code();
                    let toggle_chord = (ke.meta_key() || ke.ctrl_key())
                        && ke.shift_key()
                        && !ke.alt_key()
                        && (code == "KeyL" || key.eq_ignore_ascii_case("l"));
                    let is_escape = key == "Escape" || code == "Escape";

                    if toggle_chord {
                        ke.prevent_default();
                        ke.stop_propagation();
                        let active_now = {
                            let mut ctrl = ctrl_rc.borrow_mut();
                            ctrl.toggle_picker();
                            ctrl.picker_active
                        };
                        if let Some(client) = hub_rc.borrow().as_ref() {
                            client.set_picker_mode(active_now);
                        }
                        bump_rev_if_alive(rev, &disposed_rc);
                    } else if is_escape {
                        let (handled, picker_after, picker_changed) = {
                            let mut ctrl = ctrl_rc.borrow_mut();
                            let was_picking = ctrl.picker_active;
                            let handled = ctrl.handle_escape();
                            (handled, ctrl.picker_active, was_picking != ctrl.picker_active)
                        };
                        if handled {
                            ke.prevent_default();
                            ke.stop_propagation();
                            if picker_changed && let Some(client) = hub_rc.borrow().as_ref() {
                                client.set_picker_mode(picker_after);
                            }
                            bump_rev_if_alive(rev, &disposed_rc);
                        }
                    }
                });
            }

            // 6. Passive capture `scroll`: refresh tracked bounds without ever blocking wheel/scroll.
            {
                let ctrl_rc = Rc::clone(&controller);
                let raf = raf_driver.clone();
                let disposed_rc = Rc::clone(&disposed);
                guard.add_listener(&win, "scroll", true, true, move |_evt| {
                    if disposed_rc.get() {
                        return;
                    }
                    let has_tracked = {
                        let ctrl = ctrl_rc.borrow();
                        ctrl.hover_target.is_some()
                            || ctrl.selected_target.is_some()
                            || !ctrl.pins.is_empty()
                    };
                    if has_tracked {
                        raf.request_frame();
                    }
                });
            }

            // 7. Passive `resize`: refresh viewport & tracked bounds on demand.
            {
                let ctrl_rc = Rc::clone(&controller);
                let raf = raf_driver.clone();
                let disposed_rc = Rc::clone(&disposed);
                guard.add_listener(&win, "resize", false, true, move |_evt| {
                    if disposed_rc.get() {
                        return;
                    }
                    let has_tracked = {
                        let ctrl = ctrl_rc.borrow();
                        ctrl.hover_target.is_some()
                            || ctrl.selected_target.is_some()
                            || !ctrl.pins.is_empty()
                    };
                    if has_tracked {
                        raf.request_frame();
                    }
                });
            }

            // 8. Child-list MutationObserver (ignoring `[data-lens-overlay]` and text-only updates):
            // refreshes pin/target orphan & rematch state on DOM mount/unmount with 0 idle rAF.
            if let Some(root_el) = win.document().and_then(|d| d.document_element()) {
                let ctrl_rc = Rc::clone(&controller);
                let raf = raf_driver.clone();
                let disposed_rc = Rc::clone(&disposed);
                let obs_cb = Closure::wrap(Box::new(
                    move |records: js_sys::Array, _observer: web_sys::MutationObserver| {
                        if disposed_rc.get() {
                            return;
                        }
                        let has_tracked = {
                            let ctrl = ctrl_rc.borrow();
                            ctrl.hover_target.is_some()
                                || ctrl.selected_target.is_some()
                                || !ctrl.pins.is_empty()
                        };
                        if has_tracked && mutation_records_affect_app_elements(&records) {
                            raf.request_frame();
                        }
                    },
                )
                    as Box<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>);

                if let Ok(observer) =
                    web_sys::MutationObserver::new(obs_cb.as_ref().unchecked_ref())
                {
                    let init = web_sys::MutationObserverInit::new();
                    init.set_child_list(true);
                    init.set_subtree(true);
                    if observer.observe_with_options(&root_el, &init).is_ok() {
                        guard.mutation_observer = Some(ActiveMutationObserver {
                            observer,
                            _callback: obs_cb,
                        });
                    }
                }
            }
        }

        Rc::new(RefCell::new(Some(guard)))
    });

    {
        let disposed_drop = Rc::clone(&disposed);
        let raf_drop = raf_driver.clone();
        let listeners_drop = Rc::clone(&listeners_guard);
        let hub_drop = Rc::clone(&hub_client);
        use_drop(move || {
            disposed_drop.set(true);
            raf_drop.dispose();
            if let Some(mut guard) = listeners_drop.borrow_mut().take() {
                guard.detach_all();
            }
            if let Some(client) = hub_drop.borrow_mut().take() {
                client.shutdown();
            }
        });
    }

    // Subscribe component rendering to controller revision changes.
    let _current_rev = rev();

    let snapshot = {
        let ctrl = controller.borrow();
        OverlaySnapshot::from_controller(&ctrl)
    };

    let viewport = read_window_viewport();
    last_viewport.set(viewport);
    let root_style = overlay_root_style();

    let ctrl_pin = Rc::clone(&controller);
    let ctrl_intent = Rc::clone(&controller);
    let ctrl_input = Rc::clone(&controller);
    let ctrl_cancel = Rc::clone(&controller);
    let ctrl_submit = Rc::clone(&controller);
    let ctrl_toggle = Rc::clone(&controller);

    let hub_submit = Rc::clone(&hub_client);
    let hub_toggle = Rc::clone(&hub_client);

    let disposed_pin = Rc::clone(&disposed);
    let disposed_intent = Rc::clone(&disposed);
    let disposed_input = Rc::clone(&disposed);
    let disposed_cancel = Rc::clone(&disposed);
    let disposed_submit = Rc::clone(&disposed);
    let disposed_toggle = Rc::clone(&disposed);

    rsx! {
        div {
            style: "display: contents;",

            {children}

            div {
                "data-lens-overlay": LENS_OVERLAY_ROOT_VALUE,
                style: "{root_style}",

                LensOverlayLayers {
                    snapshot,
                    viewport,
                    on_toggle_pin: move |pin_id: String| {
                        {
                            let mut ctrl = ctrl_pin.borrow_mut();
                            if ctrl.active_pin_id.as_deref() == Some(pin_id.as_str()) {
                                ctrl.active_pin_id = None;
                            } else {
                                ctrl.active_pin_id = Some(pin_id);
                            }
                        }
                        bump_rev_if_alive(rev, &disposed_pin);
                    },
                    on_select_intent: move |intent: AnnotationIntent| {
                        ctrl_intent.borrow_mut().draft_intent = intent;
                        bump_rev_if_alive(rev, &disposed_intent);
                    },
                    on_comment_input: move |value: String| {
                        ctrl_input.borrow_mut().draft_comment = value;
                        bump_rev_if_alive(rev, &disposed_input);
                    },
                    on_popover_cancel: move |_| {
                        ctrl_cancel.borrow_mut().handle_escape();
                        bump_rev_if_alive(rev, &disposed_cancel);
                    },
                    on_popover_submit: move |_| {
                        let submitted = ctrl_submit
                            .borrow_mut()
                            .submit_draft(current_time_ms());
                        if let Ok(ann) = submitted {
                            if let Some(client) = hub_submit.borrow().as_ref() {
                                client.enqueue_annotation(ann);
                            }
                            bump_rev_if_alive(rev, &disposed_submit);
                        }
                    },
                    on_toggle_picker: move |_| {
                        let active_now = {
                            let mut ctrl = ctrl_toggle.borrow_mut();
                            ctrl.toggle_picker();
                            ctrl.picker_active
                        };
                        if let Some(client) = hub_toggle.borrow().as_ref() {
                            client.set_picker_mode(active_now);
                        }
                        bump_rev_if_alive(rev, &disposed_toggle);
                    },
                }
            }
        }
    }
}
