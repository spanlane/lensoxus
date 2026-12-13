#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(feature = "blitz-native")]
use std::path::Path;
#[cfg(feature = "blitz-native")]
use std::rc::Rc;

#[cfg(feature = "blitz-native")]
use blitz_dom::traversal::TreeTraverser;
#[cfg(feature = "blitz-native")]
use blitz_dom::{BaseDocument, NodeId};
use lenscore::{
    AnimatedBounds, AnimatedBoundsConfig, Annotation, AnnotationIntent, AnnotationSeverity,
    AnnotationStatus, BorderRadii, LensError, LensEvent, Rect, TargetDescriptor,
};
#[cfg(feature = "blitz-native")]
use lenscore::SurfaceKind;

#[cfg(feature = "blitz-native")]
use crate::blitz::{extract_target_descriptor, hit_ignoring_overlay, resolve_node_viewport_rect};
#[cfg(feature = "hub-client")]
use crate::hub_sync::HubInboundEvent;
#[cfg(feature = "blitz-native")]
use crate::inlay::{
    LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayRegistry, ResolvedInlayTarget,
};

/// Default vertical gap between the target element and the inline popover.
pub const POPOVER_TARGET_GAP_PX: f32 = 8.0;

/// Default viewport edge margin for the inline popover.
pub const POPOVER_DEFAULT_MARGIN_PX: f32 = 12.0;

/// Default width for the concise inline annotation popover.
pub const POPOVER_DEFAULT_WIDTH_PX: f32 = 300.0;

/// Default height for the concise inline annotation popover.
pub const POPOVER_DEFAULT_HEIGHT_PX: f32 = 196.0;

static LOCAL_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Computed viewport-space placement for an inline Lens popover.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoverPlacement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PopoverPlacement {
    /// Converts this placement into a [`lenscore::Rect`].
    pub const fn as_rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }

    /// Right edge (`x + width`).
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

#[inline]
fn sanitize_non_negative(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Computes a strictly viewport-clamped placement for a popover anchored to `target`.
///
/// - Prefers placing below `target` with an 8px gap.
/// - Flips above `target` if placing below would overflow the bottom edge.
/// - Clamps `x` and `y` strictly so `[x .. x + width]` stays within `[0 .. viewport_w]`
///   and `[y .. y + height]` stays within `[0 .. viewport_h]`, shrinking `width`/`height`
///   only when the viewport itself is smaller than `popover_size`.
pub fn compute_popover_position(
    target: Rect,
    popover_size: (f32, f32),
    viewport: (f32, f32),
    margin: f32,
) -> PopoverPlacement {
    let vw = sanitize_non_negative(viewport.0);
    let vh = sanitize_non_negative(viewport.1);
    let req_w = sanitize_non_negative(popover_size.0);
    let req_h = sanitize_non_negative(popover_size.1);
    let m = sanitize_non_negative(margin);

    let width = req_w.min(vw);
    let height = req_h.min(vh);

    let eff_mx = m.min(((vw - width) * 0.5).max(0.0));
    let eff_my = m.min(((vh - height) * 0.5).max(0.0));

    let max_x = (vw - width - eff_mx).max(0.0);
    let min_x = eff_mx.min(max_x);
    let max_y = (vh - height - eff_my).max(0.0);
    let min_y = eff_my.min(max_y);

    let target_x = if target.x.is_finite() { target.x } else { min_x };
    let target_y = if target.y.is_finite() { target.y } else { min_y };
    let target_h = sanitize_non_negative(target.height);
    let target_bottom = target_y + target_h;

    let below_y = target_bottom + POPOVER_TARGET_GAP_PX;
    let above_y = target_y - POPOVER_TARGET_GAP_PX - height;

    let preferred_y = if below_y + height <= vh - eff_my {
        below_y
    } else if above_y >= eff_my {
        above_y
    } else {
        let space_above = target_y - eff_my;
        let space_below = (vh - eff_my) - target_bottom;
        if space_above > space_below {
            above_y
        } else {
            below_y
        }
    };

    let x = target_x
        .clamp(min_x, max_x)
        .clamp(0.0, (vw - width).max(0.0));
    let y = preferred_y
        .clamp(min_y, max_y)
        .clamp(0.0, (vh - height).max(0.0));

    PopoverPlacement {
        x,
        y,
        width,
        height,
    }
}

/// Live render state of a pinned annotation inside `<LensHost>`.
#[derive(Debug, Clone, PartialEq)]
pub struct PinView {
    pub annotation: Annotation,
    pub rect: Rect,
    pub orphaned: bool,
}

/// Result of re-resolving a tracked [`TargetDescriptor`] against a live UI surface
/// during [`LensController::tick_frame_with_resolver`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TargetResolution {
    /// Target is mounted with valid viewport-space `bounds`, optional refreshed
    /// `border_radii`, and optional `rematched_node_id` if re-linked after remount.
    Resolved {
        bounds: Rect,
        border_radii: Option<BorderRadii>,
        rematched_node_id: Option<u64>,
    },
    /// Target is detached, unmounted, or has no valid live layout box.
    Detached,
}

/// Deterministic interaction and annotation state controller for `<LensHost>`.
///
/// Designed to run identically in headless `DioxusDocument` tests and live `dioxus_native`
/// desktop windows without requiring a winit event loop.
#[derive(Debug, Clone)]
pub struct LensController {
    pub picker_active: bool,
    pub hover_target: Option<TargetDescriptor>,
    pub selected_target: Option<TargetDescriptor>,
    pub hover_bounds: AnimatedBounds,
    pub pins: Vec<PinView>,
    pub popover_open: bool,
    pub draft_comment: String,
    pub draft_intent: AnnotationIntent,
    pub draft_severity: AnnotationSeverity,
    pub hub_online: bool,
    pub queued_outbound_count: usize,
    pub active_pin_id: Option<String>,
    pub session_id: Option<String>,
    draft_screenshot_path: Option<String>,
    draft_pin_offset: [f32; 2],
}

impl Default for LensController {
    fn default() -> Self {
        Self::new(false)
    }
}

impl LensController {
    /// Creates a new [`LensController`] with the given `reduced_motion` preference.
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            picker_active: false,
            hover_target: None,
            selected_target: None,
            hover_bounds: AnimatedBounds::new(AnimatedBoundsConfig {
                reduced_motion,
                ..Default::default()
            }),
            pins: Vec::new(),
            popover_open: false,
            draft_comment: String::new(),
            draft_intent: AnnotationIntent::Fix,
            draft_severity: AnnotationSeverity::Important,
            hub_online: false,
            queued_outbound_count: 0,
            active_pin_id: None,
            session_id: None,
            draft_screenshot_path: None,
            draft_pin_offset: [0.5, 0.5],
        }
    }

    /// Toggles picker mode on/off, clearing hover state when disabled.
    pub fn toggle_picker(&mut self) {
        self.set_picker_active(!self.picker_active);
    }

    /// Explicitly enables or disables picker mode, clearing hover state when disabled.
    pub fn set_picker_active(&mut self, active: bool) {
        self.picker_active = active;
        if !active {
            self.hover_target = None;
            self.hover_bounds.clear();
        }
    }

    /// Updates hovered target state directly from a pre-resolved [`TargetDescriptor`]
    /// (renderer-agnostic, shared by Web DOM and Blitz Native hosts).
    ///
    /// Returns `true` if hover state or highlight animation state changed.
    pub fn on_hover_target(&mut self, target: Option<TargetDescriptor>) -> bool {
        let valid_target = target.filter(|desc| desc.bounds.is_valid());
        let Some(desc) = valid_target else {
            let prev_state = self.hover_bounds.state();
            let changed = self.hover_target.is_some() || prev_state.visible || prev_state.animating;
            self.hover_target = None;
            self.hover_bounds.clear();
            return changed;
        };

        let prev_state = self.hover_bounds.state();
        let same_target = self.hover_target.as_ref() == Some(&desc);
        self.hover_bounds.set_target(desc.bounds, desc.border_radii);
        self.hover_target = Some(desc);
        let next_state = self.hover_bounds.state();
        !same_target || next_state != prev_state || next_state.animating
    }

    /// Pins a pre-resolved clicked [`TargetDescriptor`] and opens the inline annotation
    /// popover (renderer-agnostic, shared by Web DOM and Blitz Native hosts).
    ///
    /// Returns `true` if the target was accepted (`target.bounds.is_valid()`).
    pub fn on_click_target(
        &mut self,
        target: TargetDescriptor,
        click_x: f32,
        click_y: f32,
        screenshot_path: Option<String>,
        now_ms: u64,
    ) -> bool {
        let _ = now_ms;
        if !target.bounds.is_valid() {
            return false;
        }

        let rel_x = if target.bounds.width > 0.0 && click_x.is_finite() {
            ((click_x - target.bounds.x) / target.bounds.width).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let rel_y = if target.bounds.height > 0.0 && click_y.is_finite() {
            ((click_y - target.bounds.y) / target.bounds.height).clamp(0.0, 1.0)
        } else {
            0.5
        };

        self.draft_screenshot_path = screenshot_path;
        self.draft_pin_offset = [rel_x, rel_y];
        self.hover_bounds.set_target(target.bounds, target.border_radii);
        self.hover_target = Some(target.clone());
        self.selected_target = Some(target);
        self.popover_open = true;
        self.active_pin_id = None;
        true
    }

    /// Advances one frame (`dt_ms` milliseconds) across all 3 tracked target buckets
    /// (`hover_target`, `selected_target`, and `pins`) using a renderer-agnostic
    /// `resolve_target` callback, then steps `hover_bounds`.
    ///
    /// - `hover_target`: refreshes bounds/radii/node_id or clears hover if `Detached`.
    /// - `selected_target`: refreshes bounds/radii/node_id or closes popover if `Detached`.
    /// - `pins`: refreshes bounds/radii/node_id (`orphaned = false`) or marks `orphaned = true`
    ///   while retaining last known `rect` and `TargetDescriptor`.
    ///
    /// Returns `true` if `hover_bounds` is still animating and another frame is needed.
    pub fn tick_frame_with_resolver<F>(&mut self, dt_ms: f64, mut resolve_target: F) -> bool
    where
        F: FnMut(&TargetDescriptor) -> TargetResolution,
    {
        // 1. Re-validate hovered target.
        if let Some(target) = self.hover_target.as_mut() {
            match resolve_target(target) {
                TargetResolution::Resolved {
                    bounds,
                    border_radii,
                    rematched_node_id,
                } if bounds.is_valid() => {
                    if let Some(new_id) = rematched_node_id {
                        target.node_id = new_id;
                    }
                    let new_radii = border_radii.unwrap_or(target.border_radii);
                    if bounds != target.bounds || new_radii != target.border_radii {
                        target.bounds = bounds;
                        target.border_radii = new_radii;
                        self.hover_bounds.set_target(bounds, new_radii);
                    }
                }
                _ => {
                    self.hover_target = None;
                    self.hover_bounds.clear();
                }
            }
        }

        // 2. Re-validate selected target.
        if let Some(target) = self.selected_target.as_mut() {
            match resolve_target(target) {
                TargetResolution::Resolved {
                    bounds,
                    border_radii,
                    rematched_node_id,
                } if bounds.is_valid() => {
                    if let Some(new_id) = rematched_node_id {
                        target.node_id = new_id;
                    }
                    target.bounds = bounds;
                    if let Some(radii) = border_radii {
                        target.border_radii = radii;
                    }
                }
                _ => {
                    self.selected_target = None;
                    self.popover_open = false;
                    self.draft_screenshot_path = None;
                }
            }
        }

        // 3. Re-validate pinned annotations (never panicking on stale/unmounted nodes).
        for pin in &mut self.pins {
            let target = &mut pin.annotation.target;
            match resolve_target(target) {
                TargetResolution::Resolved {
                    bounds,
                    border_radii,
                    rematched_node_id,
                } if bounds.is_valid() => {
                    if let Some(new_id) = rematched_node_id {
                        target.node_id = new_id;
                    }
                    target.bounds = bounds;
                    if let Some(radii) = border_radii {
                        target.border_radii = radii;
                    }
                    pin.rect = bounds;
                    pin.orphaned = false;
                }
                _ => {
                    pin.orphaned = true;
                }
            }
        }

        // 4. Advance animated hover highlight bounds.
        let dt_f32 = if dt_ms.is_finite() && dt_ms > 0.0 {
            dt_ms as f32
        } else {
            0.0
        };
        let outcome = self.hover_bounds.step(dt_f32);
        outcome.animating
    }

    /// Handles pointer hover at logical viewport coordinates `(x, y)`.
    ///
    /// Performs overlay-free hit-testing via [`hit_ignoring_overlay`], extracts a
    /// [`TargetDescriptor`], and updates `hover_bounds`. Returns `true` if another
    /// animation frame redraw is needed.
    #[cfg(feature = "blitz-native")]
    pub fn on_hover_point(
        &mut self,
        doc: &mut BaseDocument,
        overlay_root_id: Option<NodeId>,
        surface_id: &str,
        x: f32,
        y: f32,
    ) -> bool {
        self.on_hover_point_with_inlays(doc, overlay_root_id, surface_id, x, y, None)
    }

    /// Handles pointer hover at logical viewport coordinates `(x, y)`, delegating hits
    /// inside registered inlay slots to their [`LensInlayDelegate`].
    ///
    /// Performs overlay-free hit-testing via [`hit_ignoring_overlay`], then uses an
    /// immutable `&BaseDocument` reference when resolving inlay delegates.
    #[cfg(feature = "blitz-native")]
    pub fn on_hover_point_with_inlays(
        &mut self,
        doc: &mut BaseDocument,
        overlay_root_id: Option<NodeId>,
        surface_id: &str,
        x: f32,
        y: f32,
        inlays: Option<&LensInlayRegistry>,
    ) -> bool {
        let desc = hit_ignoring_overlay(doc, overlay_root_id, x, y)
            .and_then(|hit_id| resolve_hit_target_descriptor(&*doc, surface_id, hit_id, x, y, inlays));

        let _ = self.on_hover_target(desc);
        self.hover_bounds.state().animating
    }

    /// Handles pointer click at logical viewport coordinates `(x, y)`.
    ///
    /// Resolves the underlying target via [`hit_ignoring_overlay`], optionally captures
    /// an overlay-free cropped PNG screenshot when `blitz-capture` is enabled and
    /// `capture_dir` is provided, pins `selected_target`, and opens the inline popover.
    #[cfg(feature = "blitz-native")]
    pub fn on_click_point(
        &mut self,
        doc: &mut BaseDocument,
        overlay_root_id: Option<NodeId>,
        surface_id: &str,
        capture_dir: Option<&Path>,
        x: f32,
        y: f32,
    ) -> Option<TargetDescriptor> {
        self.on_click_point_with_inlays(doc, overlay_root_id, surface_id, capture_dir, x, y, None)
    }

    /// Handles pointer click at logical viewport coordinates `(x, y)`, delegating hits
    /// inside registered inlay slots to their [`LensInlayDelegate`].
    #[cfg(feature = "blitz-native")]
    #[allow(clippy::too_many_arguments)]
    pub fn on_click_point_with_inlays(
        &mut self,
        doc: &mut BaseDocument,
        overlay_root_id: Option<NodeId>,
        surface_id: &str,
        capture_dir: Option<&Path>,
        x: f32,
        y: f32,
        inlays: Option<&LensInlayRegistry>,
    ) -> Option<TargetDescriptor> {
        let hit_id = hit_ignoring_overlay(doc, overlay_root_id, x, y)?;
        let desc = resolve_hit_target_descriptor(&*doc, surface_id, hit_id, x, y, inlays)?;

        #[cfg(feature = "blitz-capture")]
        let screenshot_path = capture_dir.and_then(|dir| {
            let seq = LOCAL_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
            let out_path = dir.join(format!("lens-target-{}-{seq}.png", hit_id.as_u64()));
            crate::blitz::capture_target_png_to_file(doc, overlay_root_id, Some(hit_id), out_path)
                .ok()
                .map(|artifact| artifact.file_path)
        });
        #[cfg(not(feature = "blitz-capture"))]
        let screenshot_path = {
            let _ = capture_dir;
            None
        };

        if self.on_click_target(desc.clone(), x, y, screenshot_path, current_time_ms()) {
            Some(desc)
        } else {
            None
        }
    }

    /// Advances one frame (`dt_ms` milliseconds):
    ///
    /// - Re-validates hovered, selected, and pinned nodes against the live [`BaseDocument`].
    /// - Clears hover cleanly if the hovered node unmounted.
    /// - Refreshes each pin's `rect` via [`resolve_node_viewport_rect`], attempting to
    ///   re-link by `dom_id` via `doc.get_element_by_id` if unmounted, or marking
    ///   `orphaned = true` while retaining the last `rect` and `TargetDescriptor`.
    /// - Steps `hover_bounds.step(dt_ms)` and returns `needs_redraw = step.animating`.
    #[cfg(feature = "blitz-native")]
    pub fn tick_frame(&mut self, doc: &BaseDocument, dt_ms: f32) -> bool {
        self.tick_frame_with_inlays(doc, dt_ms, None)
    }

    /// Advances one frame (`dt_ms` milliseconds), resolving inlay targets across
    /// `hover_target`, `selected_target`, and `pins` via [`LensInlayRegistry`].
    #[cfg(feature = "blitz-native")]
    pub fn tick_frame_with_inlays(
        &mut self,
        doc: &BaseDocument,
        dt_ms: f32,
        inlays: Option<&LensInlayRegistry>,
    ) -> bool {
        self.tick_frame_with_resolver(f64::from(dt_ms), |target| {
            if target.inlay_slot_id.is_some() {
                if let Some(resolved) = resolve_inlay_target_in_viewport(doc, target, inlays) {
                    TargetResolution::Resolved {
                        bounds: resolved.bounds,
                        border_radii: Some(resolved.border_radii),
                        rematched_node_id: resolved.rematched_node_id,
                    }
                } else {
                    TargetResolution::Detached
                }
            } else {
                let node_id = NodeId::from_u64(target.node_id);
                if node_matches_target(doc, node_id, target)
                    && let Some(live_rect) = resolve_node_viewport_rect(doc, node_id)
                {
                    TargetResolution::Resolved {
                        bounds: live_rect,
                        border_radii: None,
                        rematched_node_id: None,
                    }
                } else if let Some((rematched_id, live_rect)) =
                    rematch_target_by_dom_id(doc, target)
                {
                    TargetResolution::Resolved {
                        bounds: live_rect,
                        border_radii: None,
                        rematched_node_id: Some(rematched_id.as_u64()),
                    }
                } else {
                    TargetResolution::Detached
                }
            }
        })
    }

    /// Validates the active draft comment and selected target, creates a local
    /// [`Annotation`], appends it to `pins`, closes the popover, and clears draft state.
    pub fn submit_draft(&mut self, now_ms: u64) -> Result<Annotation, LensError> {
        let Some(target) = self.selected_target.clone() else {
            return Err(LensError::InvalidTargetBounds);
        };

        let comment = self.draft_comment.trim().to_string();
        if comment.is_empty() {
            return Err(LensError::EmptyComment);
        }

        let seq = LOCAL_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = format!("ann-{now_ms:x}-{seq:04x}");
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| "local-offline".to_string());

        let annotation = Annotation {
            id,
            session_id,
            target: target.clone(),
            pin_offset: self.draft_pin_offset,
            comment,
            intent: self.draft_intent,
            severity: self.draft_severity,
            status: AnnotationStatus::Pending,
            thread: Vec::new(),
            screenshot_path: self.draft_screenshot_path.clone(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            resolved_by: None,
        };
        annotation.validate()?;

        self.pins.push(PinView {
            annotation: annotation.clone(),
            rect: target.bounds,
            orphaned: false,
        });

        self.popover_open = false;
        self.draft_comment.clear();
        self.selected_target = None;
        self.draft_screenshot_path = None;
        self.draft_pin_offset = [0.5, 0.5];

        Ok(annotation)
    }

    /// Applies an inbound domain [`LensEvent`] from the Hub without duplicating local pins.
    pub fn apply_hub_event(&mut self, event: &LensEvent) {
        match event {
            LensEvent::SessionCreated(session) | LensEvent::SessionUpdated(session) => {
                self.session_id = Some(session.id.clone());
            }
            LensEvent::PickerModeChanged { enabled } => {
                self.set_picker_active(*enabled);
            }
            LensEvent::TargetSelected { target } => {
                self.selected_target = target.clone();
            }
            LensEvent::AnnotationCreated(ann) => {
                if let Some(existing) = self.pins.iter_mut().find(|p| p.annotation.id == ann.id) {
                    existing.annotation = ann.clone();
                    if !existing.rect.is_valid() && ann.target.bounds.is_valid() {
                        existing.rect = ann.target.bounds;
                    }
                } else {
                    self.pins.push(PinView {
                        annotation: ann.clone(),
                        rect: ann.target.bounds,
                        orphaned: false,
                    });
                }
            }
            LensEvent::AnnotationUpdated(ann) => {
                if let Some(existing) = self.pins.iter_mut().find(|p| p.annotation.id == ann.id) {
                    existing.annotation = ann.clone();
                    if !existing.rect.is_valid() && ann.target.bounds.is_valid() {
                        existing.rect = ann.target.bounds;
                    }
                } else {
                    self.pins.push(PinView {
                        annotation: ann.clone(),
                        rect: ann.target.bounds,
                        orphaned: false,
                    });
                }
            }
            LensEvent::AnnotationDeleted { annotation_id } => {
                self.pins.retain(|p| p.annotation.id != *annotation_id);
                if self.active_pin_id.as_deref() == Some(annotation_id.as_str()) {
                    self.active_pin_id = None;
                }
            }
            LensEvent::ThreadMessageAdded {
                annotation_id,
                message,
            } => {
                if let Some(pin) = self
                    .pins
                    .iter_mut()
                    .find(|p| p.annotation.id == *annotation_id)
                {
                    if !pin.annotation.thread.iter().any(|m| m.id == message.id) {
                        pin.annotation.thread.push(message.clone());
                    }
                    if message.timestamp_ms > pin.annotation.updated_at_ms {
                        pin.annotation.updated_at_ms = message.timestamp_ms;
                    }
                }
            }
        }
    }

    /// Applies an inbound [`HubInboundEvent`] from [`crate::hub_sync::HubSyncWorker`].
    #[cfg(feature = "hub-client")]
    pub fn apply_hub_inbound(&mut self, inbound: &HubInboundEvent) {
        match inbound {
            HubInboundEvent::ConnectionState {
                online,
                session_id,
                queued_count,
            } => {
                self.hub_online = *online;
                if let Some(sid) = session_id {
                    self.session_id = Some(sid.clone());
                }
                self.queued_outbound_count = *queued_count;
            }
            HubInboundEvent::RemoteEvent(envelope) => {
                self.apply_hub_event(&envelope.event);
            }
        }
    }

    /// Rebinds a local annotation ID to a server-assigned ID if the server reassigned it.
    pub fn rebind_annotation_id(&mut self, local_id: &str, server_id: &str) {
        if local_id == server_id {
            return;
        }
        if let Some(pin) = self.pins.iter_mut().find(|p| p.annotation.id == local_id) {
            pin.annotation.id = server_id.to_string();
        }
        if self.active_pin_id.as_deref() == Some(local_id) {
            self.active_pin_id = Some(server_id.to_string());
        }
    }

    /// Handles the Escape key:
    /// 1. Closes the inline popover if open.
    /// 2. Otherwise exits picker mode if active.
    /// 3. Otherwise clears an active inspected pin badge if selected.
    ///
    /// Returns `true` if Escape was handled.
    pub fn handle_escape(&mut self) -> bool {
        if self.popover_open {
            self.popover_open = false;
            self.selected_target = None;
            self.draft_screenshot_path = None;
            return true;
        }
        if self.picker_active {
            self.set_picker_active(false);
            return true;
        }
        if self.active_pin_id.is_some() {
            self.active_pin_id = None;
            return true;
        }
        false
    }

    /// Returns the number of open (`Pending` or `Acknowledged`) annotations.
    pub fn pending_count(&self) -> usize {
        self.pins
            .iter()
            .filter(|p| {
                matches!(
                    p.annotation.status,
                    AnnotationStatus::Pending | AnnotationStatus::Acknowledged
                )
            })
            .count()
    }
}

/// Returns current UTC timestamp in milliseconds.
///
/// Uses a 3-way target/feature dispatch so `wasm32-unknown-unknown` never panics
/// on `std::time::SystemTime::now()` and compiles cleanly even with `--no-default-features`.
#[cfg(not(target_arch = "wasm32"))]
pub fn current_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Returns current UTC timestamp in milliseconds via `js_sys::Date::now()`.
#[cfg(all(target_arch = "wasm32", feature = "web-dom"))]
pub fn current_time_ms() -> u64 {
    let now = js_sys::Date::now();
    if now.is_finite() && now > 0.0 {
        now as u64
    } else {
        0
    }
}

/// Returns `0` on `wasm32` when `web-dom` is disabled (no JS clock available).
#[cfg(all(target_arch = "wasm32", not(feature = "web-dom")))]
pub fn current_time_ms() -> u64 {
    0
}

/// Returns monotonic elapsed milliseconds for animation frame deltas (`dt_ms`).
#[cfg(not(target_arch = "wasm32"))]
pub fn monotonic_now_ms() -> f64 {
    static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();
    let start = MONOTONIC_EPOCH.get_or_init(Instant::now);
    start.elapsed().as_secs_f64() * 1000.0
}

/// Returns monotonic elapsed milliseconds via `window.performance().now()`.
#[cfg(all(target_arch = "wasm32", feature = "web-dom"))]
pub fn monotonic_now_ms() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0)
}

/// Returns `0.0` on `wasm32` when `web-dom` is disabled (no browser `Performance` clock).
#[cfg(all(target_arch = "wasm32", not(feature = "web-dom")))]
pub fn monotonic_now_ms() -> f64 {
    0.0
}

#[cfg(feature = "blitz-native")]
fn is_node_connected(doc: &BaseDocument, node_id: NodeId) -> bool {
    let root_id = doc.root_node().id;
    let mut cur = Some(node_id);
    while let Some(id) = cur {
        if id == root_id {
            return true;
        }
        let Some(node) = doc.get_node(id) else {
            return false;
        };
        cur = node.parent;
    }
    false
}

#[cfg(feature = "blitz-native")]
fn node_matches_target(doc: &BaseDocument, node_id: NodeId, target: &TargetDescriptor) -> bool {
    if !is_node_connected(doc, node_id) {
        return false;
    }
    let Some(node) = doc.get_node(node_id) else {
        return false;
    };
    let Some(el) = node.element_data() else {
        return false;
    };
    if &*el.name.local != target.tag.as_str() {
        return false;
    }
    if let Some(expected_dom_id) = target.dom_id.as_deref() {
        let actual_dom_id = el.id.as_deref();
        if actual_dom_id != Some(expected_dom_id) {
            return false;
        }
    }
    true
}

#[cfg(feature = "blitz-native")]
fn rematch_target_by_dom_id(
    doc: &BaseDocument,
    target: &TargetDescriptor,
) -> Option<(NodeId, Rect)> {
    let dom_id = target.dom_id.as_deref()?;
    let candidate = doc.get_element_by_id(dom_id)?;
    if !is_node_connected(doc, candidate) {
        return None;
    }
    let rect = resolve_node_viewport_rect(doc, candidate)?;
    Some((candidate, rect))
}

#[cfg(feature = "blitz-native")]
#[inline]
fn offset_rect(rect: Rect, dx: f32, dy: f32) -> Rect {
    Rect::new(rect.x + dx, rect.y + dy, rect.width, rect.height)
}

#[cfg(feature = "blitz-native")]
fn node_inlay_slot_attr(doc: &BaseDocument, node_id: NodeId) -> Option<&str> {
    let node = doc.get_node(node_id)?;
    let attrs = node.attrs()?;
    attrs
        .iter()
        .find(|attr| &*attr.name.local == LENS_INLAY_SLOT_ATTR)
        .map(|attr| attr.value.trim())
        .filter(|val| !val.is_empty())
}

#[cfg(feature = "blitz-native")]
fn node_dom_id(doc: &BaseDocument, node_id: NodeId) -> Option<&str> {
    let node = doc.get_node(node_id)?;
    let el = node.element_data()?;
    el.id.as_deref().map(str::trim).filter(|val| !val.is_empty())
}

#[cfg(feature = "blitz-native")]
fn find_inlay_delegate_for_node(
    doc: &BaseDocument,
    hit_id: NodeId,
    inlays: &LensInlayRegistry,
) -> Option<(NodeId, String, Rc<dyn LensInlayDelegate>)> {
    if inlays.is_empty() {
        return None;
    }

    let mut current = Some(hit_id);
    while let Some(node_id) = current {
        if let Some(slot_id) = node_inlay_slot_attr(doc, node_id)
            && let Some(delegate) = inlays.get(slot_id)
        {
            return Some((node_id, slot_id.to_string(), delegate));
        }
        if let Some(dom_id) = node_dom_id(doc, node_id)
            && let Some(delegate) = inlays.get(dom_id)
        {
            return Some((node_id, dom_id.to_string(), delegate));
        }
        current = doc.get_node(node_id).and_then(|node| node.parent);
    }

    None
}

#[cfg(feature = "blitz-native")]
fn resolve_hit_target_descriptor(
    doc: &BaseDocument,
    surface_id: &str,
    hit_id: NodeId,
    x: f32,
    y: f32,
    inlays: Option<&LensInlayRegistry>,
) -> Option<TargetDescriptor> {
    if let Some(registry) = inlays
        && let Some((slot_node_id, slot_id, delegate)) =
            find_inlay_delegate_for_node(doc, hit_id, registry)
    {
        if let Some(slot_rect) = resolve_node_viewport_rect(doc, slot_node_id) {
            let local_x = x - slot_rect.x;
            let local_y = y - slot_rect.y;
            if let Some(mut desc) = delegate.hit_test_inlay(local_x, local_y) {
                desc.bounds = offset_rect(desc.bounds, slot_rect.x, slot_rect.y);
                if desc.bounds.is_valid() {
                    if desc.surface_id.is_empty() {
                        desc.surface_id = surface_id.to_string();
                    }
                    desc.surface_kind = SurfaceKind::GraphicsUiInlay;
                    desc.inlay_slot_id = Some(slot_id);
                    return Some(desc);
                }
            }
        }
        return extract_target_descriptor(doc, surface_id, slot_node_id)
            .or_else(|| extract_target_descriptor(doc, surface_id, hit_id));
    }

    extract_target_descriptor(doc, surface_id, hit_id)
}

#[cfg(feature = "blitz-native")]
fn find_inlay_slot_node(doc: &BaseDocument, slot_id: &str) -> Option<NodeId> {
    if slot_id.is_empty() {
        return None;
    }

    // Fast path: check `id == slot_id` when it also carries matching `data-lens-inlay-slot`.
    let by_id_fallback = doc
        .get_element_by_id(slot_id)
        .filter(|&id| is_node_connected(doc, id));
    if let Some(id) = by_id_fallback
        && node_inlay_slot_attr(doc, id) == Some(slot_id)
    {
        return Some(id);
    }

    // Prefer an explicit `data-lens-inlay-slot == slot_id` attribute over `id` fallback.
    if let Some(id) =
        TreeTraverser::new(doc).find(|&id| node_inlay_slot_attr(doc, id) == Some(slot_id))
    {
        return Some(id);
    }

    by_id_fallback
}

#[cfg(feature = "blitz-native")]
fn resolve_inlay_target_in_viewport(
    doc: &BaseDocument,
    target: &TargetDescriptor,
    inlays: Option<&LensInlayRegistry>,
) -> Option<ResolvedInlayTarget> {
    let slot_id = target.inlay_slot_id.as_deref()?;
    let registry = inlays?;
    let delegate = registry.get(slot_id)?;
    let slot_node_id = find_inlay_slot_node(doc, slot_id)?;
    let slot_rect = resolve_node_viewport_rect(doc, slot_node_id)?;
    let mut resolved = delegate.resolve_inlay_target(target)?;
    resolved.bounds = offset_rect(resolved.bounds, slot_rect.x, slot_rect.y);
    if !resolved.bounds.is_valid() {
        return None;
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lenscore::SurfaceKind;

    use super::*;

    fn make_target(node_id: u64, dom_id: &str, bounds: Rect, radii: BorderRadii) -> TargetDescriptor {
        TargetDescriptor {
            surface_id: "web-main".to_string(),
            surface_kind: SurfaceKind::WebDom,
            node_id,
            dom_id: Some(dom_id.to_string()),
            tag: "button".to_string(),
            role: Some("button".to_string()),
            classes: vec!["btn".to_string()],
            text_preview: Some("Click".to_string()),
            selector: Some(format!("#{dom_id}")),
            ancestor_path: vec!["main".to_string()],
            bounds,
            border_radii: radii,
            inlay_slot_id: None,
            source_location: None,
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn fm_w3_1_host_clocks_return_valid_timestamps() {
        let wall_ms = current_time_ms();
        assert!(wall_ms > 0, "host current_time_ms must be > 0");

        let mono_1 = monotonic_now_ms();
        let mono_2 = monotonic_now_ms();
        assert!(mono_1.is_finite() && mono_1 >= 0.0);
        assert!(mono_2.is_finite() && mono_2 >= mono_1);
    }

    #[test]
    fn renderer_agnostic_hover_click_and_tick_resolver_cover_all_three_buckets() {
        let mut ctrl = LensController::new(false);
        let rect_a = Rect::new(10.0, 20.0, 100.0, 40.0);
        let rect_b = Rect::new(200.0, 120.0, 140.0, 48.0);
        let target_a = make_target(1, "btn-a", rect_a, BorderRadii::uniform(4.0));
        let target_b = make_target(2, "btn-b", rect_b, BorderRadii::uniform(8.0));

        // 1. Initial hover snaps immediately and reports state change.
        assert!(ctrl.on_hover_target(Some(target_a.clone())));
        assert_eq!(ctrl.hover_target.as_ref(), Some(&target_a));
        assert!(ctrl.hover_bounds.state().visible);
        assert!(!ctrl.hover_bounds.state().animating);

        // Hovering identical target again when not animating reports no change.
        assert!(!ctrl.on_hover_target(Some(target_a.clone())));

        // 2. Click target_a -> opens popover, sets pin offset, submits pin #0.
        assert!(ctrl.on_click_target(target_a.clone(), 60.0, 40.0, None, 1_000));
        assert!(ctrl.popover_open);
        assert_eq!(ctrl.selected_target.as_ref(), Some(&target_a));
        ctrl.draft_comment = "Fix spacing".to_string();
        let ann = ctrl.submit_draft(1_000).expect("submit draft");
        assert_eq!(ctrl.pins.len(), 1);
        assert_eq!(ctrl.pins[0].annotation.id, ann.id);
        assert!(!ctrl.popover_open);

        // 3. Hover target_b and select it too so all 3 buckets are populated simultaneously.
        assert!(ctrl.on_hover_target(Some(target_b.clone())));
        assert!(ctrl.hover_bounds.state().animating);
        assert!(ctrl.on_click_target(target_b.clone(), 270.0, 144.0, None, 1_100));

        // 4. Tick with updated geometry + rematched node IDs across all 3 buckets.
        let rect_a_moved = Rect::new(15.0, 25.0, 100.0, 40.0);
        let rect_b_moved = Rect::new(210.0, 130.0, 140.0, 48.0);
        let new_radii_b = BorderRadii::uniform(12.0);
        let _animating = ctrl.tick_frame_with_resolver(16.67, |t| match t.dom_id.as_deref() {
            Some("btn-a") => TargetResolution::Resolved {
                bounds: rect_a_moved,
                border_radii: None,
                rematched_node_id: Some(101),
            },
            Some("btn-b") => TargetResolution::Resolved {
                bounds: rect_b_moved,
                border_radii: Some(new_radii_b),
                rematched_node_id: Some(202),
            },
            _ => TargetResolution::Detached,
        });

        assert_eq!(ctrl.hover_target.as_ref().unwrap().node_id, 202);
        assert_eq!(ctrl.hover_target.as_ref().unwrap().bounds, rect_b_moved);
        assert_eq!(ctrl.hover_target.as_ref().unwrap().border_radii, new_radii_b);
        assert_eq!(ctrl.selected_target.as_ref().unwrap().node_id, 202);
        assert_eq!(ctrl.selected_target.as_ref().unwrap().bounds, rect_b_moved);
        assert_eq!(ctrl.pins[0].annotation.target.node_id, 101);
        assert_eq!(ctrl.pins[0].rect, rect_a_moved);
        assert!(!ctrl.pins[0].orphaned);

        // 5. Detach all targets -> hover clears, selected/popover close, pin degrades to orphaned retaining rect.
        let animating_after_detach =
            ctrl.tick_frame_with_resolver(16.67, |_| TargetResolution::Detached);
        assert!(!animating_after_detach);
        assert!(ctrl.hover_target.is_none());
        assert!(!ctrl.hover_bounds.state().visible);
        assert!(ctrl.selected_target.is_none());
        assert!(!ctrl.popover_open);
        assert!(ctrl.pins[0].orphaned);
        assert_eq!(ctrl.pins[0].rect, rect_a_moved);

        // 6. Remount btn-a -> pin recovers with orphaned == false and new node_id.
        let rect_a_remounted = Rect::new(30.0, 40.0, 100.0, 40.0);
        ctrl.tick_frame_with_resolver(16.67, |t| {
            if t.dom_id.as_deref() == Some("btn-a") {
                TargetResolution::Resolved {
                    bounds: rect_a_remounted,
                    border_radii: None,
                    rematched_node_id: Some(303),
                }
            } else {
                TargetResolution::Detached
            }
        });
        assert!(!ctrl.pins[0].orphaned);
        assert_eq!(ctrl.pins[0].annotation.target.node_id, 303);
        assert_eq!(ctrl.pins[0].rect, rect_a_remounted);

        // 7. Clearing hover when already empty returns false.
        assert!(!ctrl.on_hover_target(None));
    }
}
