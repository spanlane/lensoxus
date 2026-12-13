use std::path::PathBuf;

#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
use dioxus::prelude::*;
use lenscore::{
    AnnotationIntent, AnnotationStatus, OUTSET_PADDING_PX, StepOutcome, TargetDescriptor,
};

use crate::controller::{LensController, PinView};
#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
use crate::controller::{
    POPOVER_DEFAULT_HEIGHT_PX, POPOVER_DEFAULT_MARGIN_PX, POPOVER_DEFAULT_WIDTH_PX,
    compute_popover_position,
};

/// HTML attribute name marking the Lens overlay root and its descendant overlay elements.
pub const LENS_OVERLAY_ATTR: &str = "data-lens-overlay";

/// Attribute value identifying the single Lens overlay root element (`data-lens-overlay="root"`).
pub const LENS_OVERLAY_ROOT_VALUE: &str = "root";

/// Stacking z-index reserved for the Lens overlay root container.
pub const LENS_OVERLAY_Z_INDEX: i32 = 2_147_483_640;

/// Configuration for the `<LensHost>` interactive inspection wrapper component.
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
        #[cfg(target_arch = "wasm32")]
        let default_surface_id = "web-main".to_string();
        #[cfg(not(target_arch = "wasm32"))]
        let default_surface_id = "native-main".to_string();

        Self {
            surface_id: default_surface_id,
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

/// Immutable view snapshot of [`LensController`] state passed into shared overlay Layers 2–5.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySnapshot {
    pub picker_active: bool,
    pub bounds_state: StepOutcome,
    pub hover_badge: Option<String>,
    pub pins: Vec<PinView>,
    pub active_pin_id: Option<String>,
    pub popover_open: bool,
    pub selected_target: Option<TargetDescriptor>,
    pub draft_comment: String,
    pub draft_intent: AnnotationIntent,
    pub pending_count: usize,
    pub hub_online: bool,
    pub queued_count: usize,
}

impl OverlaySnapshot {
    /// Captures a render-ready snapshot from `ctrl` so `RefCell` borrows are never held across RSX.
    pub fn from_controller(ctrl: &LensController) -> Self {
        Self {
            picker_active: ctrl.picker_active,
            bounds_state: ctrl.hover_bounds.state(),
            hover_badge: ctrl.hover_target.as_ref().map(format_target_badge),
            pins: ctrl.pins.clone(),
            active_pin_id: ctrl.active_pin_id.clone(),
            popover_open: ctrl.popover_open,
            selected_target: ctrl.selected_target.clone(),
            draft_comment: ctrl.draft_comment.clone(),
            draft_intent: ctrl.draft_intent,
            pending_count: ctrl.pending_count(),
            hub_online: ctrl.hub_online,
            queued_count: ctrl.queued_outbound_count,
        }
    }
}

/// Formats a concise identifier badge (`tag#id`, `tag.class`, or `tag`) for `target`.
pub fn format_target_badge(target: &TargetDescriptor) -> String {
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

/// Returns the hex color string used for an annotation pin badge of the given `status`.
pub fn pin_color_for_status(status: AnnotationStatus) -> &'static str {
    match status {
        AnnotationStatus::Pending => "#3b82f6",
        AnnotationStatus::Acknowledged => "#f59e0b",
        AnnotationStatus::Resolved => "#10b981",
        AnnotationStatus::Dismissed => "#6b7280",
    }
}

/// Returns the status glyph suffix displayed on a pin badge.
pub fn pin_status_symbol(status: AnnotationStatus) -> &'static str {
    match status {
        AnnotationStatus::Pending => "",
        AnnotationStatus::Acknowledged => "•",
        AnnotationStatus::Resolved => "✓",
        AnnotationStatus::Dismissed => "×",
    }
}

/// Returns the inline CSS style for the single `data-lens-overlay="root"` fixed container.
pub fn overlay_root_style() -> String {
    format!(
        "position: fixed; inset: 0; z-index: {LENS_OVERLAY_Z_INDEX}; pointer-events: none; overflow: hidden;"
    )
}

/// Returns the inline CSS style for the Layer 2 animated highlight box.
pub fn highlight_box_style(bounds_state: &StepOutcome) -> String {
    if bounds_state.visible && bounds_state.current.is_valid() {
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
    }
}

/// Shared pure-RSX overlay Layers 2–5 rendered inside `div[data-lens-overlay="root"]`
/// by both Blitz Native and Web DOM `<LensHost>` implementations:
///
/// - Layer 2: Persistent animated highlight box + target badge
/// - Layer 3: Numbered pin badges + active pin detail card
/// - Layer 4: Viewport-clamped inline annotation popover
/// - Layer 5: Compact bottom-right floating toolbar pill
#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
#[component]
pub fn LensOverlayLayers(
    snapshot: OverlaySnapshot,
    viewport: (f32, f32),
    on_toggle_pin: EventHandler<String>,
    on_select_intent: EventHandler<AnnotationIntent>,
    on_comment_input: EventHandler<String>,
    on_popover_cancel: EventHandler<()>,
    on_popover_submit: EventHandler<()>,
    on_toggle_picker: EventHandler<()>,
) -> Element {

    let highlight_style = highlight_box_style(&snapshot.bounds_state);

    let popover_placement = if snapshot.popover_open {
        snapshot.selected_target.as_ref().map(|target| {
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

    let online_label = if snapshot.hub_online {
        "Hub".to_string()
    } else if snapshot.queued_count > 0 {
        format!("Offline ({})", snapshot.queued_count)
    } else {
        "Offline".to_string()
    };
    let online_dot_color = if snapshot.hub_online {
        "#10b981"
    } else {
        "#9ca3af"
    };

    rsx! {
        // Layer 2: Persistent highlight box
        div {
            "data-lens-overlay": "highlight",
            style: "{highlight_style}",
            if snapshot.bounds_state.visible && let Some(ref badge) = snapshot.hover_badge {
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
        for (idx, pin) in snapshot.pins.iter().enumerate() {
            {
                let pin_num = idx + 1;
                let pin_id = pin.annotation.id.clone();
                let bg = pin_color_for_status(pin.annotation.status);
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
                let is_active = snapshot.active_pin_id.as_deref() == Some(pin_id.as_str());
                let pin_id_click = pin_id.clone();
                rsx! {
                    button {
                        key: "{pin_id}",
                        "data-lens-overlay": "pin",
                        "data-lens-pin-id": "{pin_id}",
                        "data-lens-orphaned": if pin.orphaned { "true" } else { "false" },
                        style: "{pin_style}",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            on_toggle_pin.call(pin_id_click.clone());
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
        if let (Some(target), Some(placement)) = (snapshot.selected_target.as_ref(), popover_placement) {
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
                                    let selected = snapshot.draft_intent == intent;
                                    let pill_style = if selected {
                                        "padding: 2px 7px; border-radius: 999px; border: 1px solid #60a5fa; \
                                         background: #2563eb; color: #ffffff; font-size: 11px; cursor: pointer;"
                                    } else {
                                        "padding: 2px 7px; border-radius: 999px; border: 1px solid #4b5563; \
                                         background: #1f2937; color: #d1d5db; font-size: 11px; cursor: pointer;"
                                    };
                                    rsx! {
                                        button {
                                            "data-lens-overlay": "intent-pill",
                                            style: "{pill_style}",
                                            onclick: move |evt| {
                                                evt.stop_propagation();
                                                on_select_intent.call(intent);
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
                            value: "{snapshot.draft_comment}",
                            style: "width: 100%; box-sizing: border-box; padding: 6px 8px; border-radius: 6px; \
                                    border: 1px solid #4b5563; background: #1f2937; color: #f9fafb; font-size: 12px;",
                            oninput: move |evt| {
                                on_comment_input.call(evt.value());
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
                                    on_popover_cancel.call(());
                                },
                                "Cancel"
                            }
                            button {
                                "data-lens-overlay": "popover-submit",
                                style: "padding: 4px 10px; border-radius: 6px; border: 0; \
                                        background: #2563eb; color: #ffffff; font-size: 12px; font-weight: 600; cursor: pointer;",
                                onclick: move |evt| {
                                    evt.stop_propagation();
                                    on_popover_submit.call(());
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
                style: if snapshot.picker_active {
                    "padding: 3px 9px; border-radius: 999px; border: 0; background: #2563eb; color: #ffffff; font-size: 12px; cursor: pointer;"
                } else {
                    "padding: 3px 9px; border-radius: 999px; border: 1px solid #4b5563; background: #1f2937; color: #f9fafb; font-size: 12px; cursor: pointer;"
                },
                onclick: move |evt| {
                    evt.stop_propagation();
                    on_toggle_picker.call(());
                },
                if snapshot.picker_active { "Picking" } else { "Inspect" }
            }
            span {
                "data-lens-overlay": "pending-badge",
                style: "padding: 2px 6px; border-radius: 999px; background: #1f2937; color: #fbbf24; font-size: 11px; font-weight: 600;",
                "{snapshot.pending_count}"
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lenscore::{BorderRadii, Rect, SurfaceKind};

    use super::*;

    fn sample_target(dom_id: Option<&str>, classes: &[&str]) -> TargetDescriptor {
        TargetDescriptor {
            surface_id: "test".to_string(),
            surface_kind: SurfaceKind::WebDom,
            node_id: 1,
            dom_id: dom_id.map(ToString::to_string),
            tag: "button".to_string(),
            role: None,
            classes: classes.iter().map(|c| (*c).to_string()).collect(),
            text_preview: None,
            selector: None,
            ancestor_path: Vec::new(),
            bounds: Rect::new(10.0, 20.0, 100.0, 40.0),
            border_radii: BorderRadii::ZERO,
            inlay_slot_id: None,
            source_location: None,
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn format_target_badge_prefers_id_then_class_then_tag() {
        assert_eq!(
            format_target_badge(&sample_target(Some("submit-btn"), &["primary"])),
            "button#submit-btn"
        );
        assert_eq!(
            format_target_badge(&sample_target(None, &["primary", "lg"])),
            "button.primary"
        );
        assert_eq!(format_target_badge(&sample_target(None, &[])), "button");
    }

    #[test]
    fn pin_status_helpers_cover_all_statuses() {
        assert_eq!(pin_color_for_status(AnnotationStatus::Pending), "#3b82f6");
        assert_eq!(
            pin_color_for_status(AnnotationStatus::Acknowledged),
            "#f59e0b"
        );
        assert_eq!(pin_color_for_status(AnnotationStatus::Resolved), "#10b981");
        assert_eq!(pin_color_for_status(AnnotationStatus::Dismissed), "#6b7280");

        assert_eq!(pin_status_symbol(AnnotationStatus::Pending), "");
        assert_eq!(pin_status_symbol(AnnotationStatus::Acknowledged), "•");
        assert_eq!(pin_status_symbol(AnnotationStatus::Resolved), "✓");
        assert_eq!(pin_status_symbol(AnnotationStatus::Dismissed), "×");
    }
}
