use lenscore::{BorderRadii, Rect};

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::collections::{BTreeMap, HashMap};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use lenscore::{SourceLocation, SurfaceKind, TargetDescriptor};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use wasm_bindgen::{JsCast, JsValue};

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::controller::TargetResolution;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::host_overlay::LENS_OVERLAY_ATTR;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::inlay::{
    LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayRegistry, ResolvedInlayTarget,
};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
use crate::source_location::{
    DX_COMPONENT_ATTR, DX_SOURCE_ATTR, LENS_COMPONENT_ATTR, LENS_SOURCE_ATTR, NodeSourceAttrs,
    build_source_location_from_chain,
};

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
const MAX_TEXT_PREVIEW_CHARS: usize = 120;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
const MAX_SELECTOR_CLASSES: usize = 2;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
const MAX_SHADOW_DEPTH: usize = 16;
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
const MAX_ANCESTOR_DEPTH: usize = 128;

#[inline]
fn sanitize_positive_f32(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

fn parse_radius_token(token: &str, basis: f32) -> Option<f32> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved = if let Some(px) = trimmed.strip_suffix("px") {
        px.trim().parse::<f32>().ok()?
    } else if let Some(pct) = trimmed.strip_suffix('%') {
        let pct_val = pct.trim().parse::<f32>().ok()?;
        (pct_val / 100.0) * sanitize_positive_f32(basis)
    } else if trimmed == "0" {
        0.0
    } else {
        return None;
    };

    if resolved.is_finite() && resolved >= 0.0 {
        Some(resolved)
    } else {
        None
    }
}

/// Parses a CSS computed single-corner `border-*-radius` value (such as `"12px"`, `"50%"`,
/// `"8px 4px"`, `"0px"`, or `"0"`) into a single non-negative pixel radius for a box of size
/// `(width, height)`.
///
/// For elliptical two-axis values (`"rx ry"`) and percentage values (`"50%"`), resolves both
/// axes against `width` and `height` and returns `rx.min(ry)`.
pub fn parse_css_border_radius_px(raw: &str, width: f32, height: f32) -> f32 {
    let mut parts = raw.split_ascii_whitespace();
    let Some(first) = parts.next() else {
        return 0.0;
    };
    let rx = parse_radius_token(first, width).unwrap_or(0.0);
    let ry = match parts.next() {
        Some(second) => parse_radius_token(second, height).unwrap_or(rx),
        None => parse_radius_token(first, height).unwrap_or(rx),
    };
    let result = rx.min(ry);
    if result.is_finite() && result > 0.0 {
        result
    } else {
        0.0
    }
}

/// Parses the 4 CSS computed corner radius strings (`border-top-left-radius` ..
/// `border-bottom-left-radius`) and clamps the resulting [`BorderRadii`] to `bounds` via
/// [`BorderRadii::clamped_for`].
pub fn parse_computed_border_radii(
    top_left: &str,
    top_right: &str,
    bottom_right: &str,
    bottom_left: &str,
    bounds: Rect,
) -> BorderRadii {
    if !bounds.is_valid() {
        return BorderRadii::ZERO;
    }
    let raw = BorderRadii::new(
        parse_css_border_radius_px(top_left, bounds.width, bounds.height),
        parse_css_border_radius_px(top_right, bounds.width, bounds.height),
        parse_css_border_radius_px(bottom_right, bounds.width, bounds.height),
        parse_css_border_radius_px(bottom_left, bounds.width, bounds.height),
    );
    raw.clamped_for(bounds)
}

/// Collapses internal whitespace and truncates `input` to at most `max_chars` Unicode scalar
/// values (UTF-8 safe). Returns `None` if no non-whitespace characters exist.
pub fn truncate_whitespace_collapsed(input: &str, max_chars: usize) -> Option<String> {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;

    for ch in input.chars() {
        if ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
    }

    if out.is_empty() { None } else { Some(out) }
}

// ============================================================================
// Browser Web DOM Runtime (`wasm32` + `web-dom`)
// ============================================================================

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[inline]
fn dom_rect_to_lens_rect(rect: &web_sys::DomRect) -> Rect {
    Rect::new(
        rect.x() as f32,
        rect.y() as f32,
        rect.width() as f32,
        rect.height() as f32,
    )
}

/// Stable `Element <-> u64` identity registry for browser DOM inspection.
///
/// Uses a `js_sys::WeakMap` (`Element -> node_id`) so detached DOM nodes are never retained
/// by reverse identity mapping, paired with a connected-pruned `HashMap<u64, Element>` lookup
/// that evicts any entry where `!el.is_connected()` and falls back to `dom_id` then `selector`
/// rematching.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub struct WebElementRegistry {
    next_id: u64,
    element_to_id: js_sys::WeakMap,
    id_to_element: HashMap<u64, web_sys::Element>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl Default for WebElementRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
impl WebElementRegistry {
    /// Creates an empty [`WebElementRegistry`].
    pub fn new() -> Self {
        Self {
            next_id: 1,
            element_to_id: js_sys::WeakMap::new(),
            id_to_element: HashMap::new(),
        }
    }

    /// Returns the stable `node_id` for `el`, allocating a new monotonic ID if unseen.
    pub fn get_or_assign_id(&mut self, el: &web_sys::Element) -> u64 {
        let existing = self.element_to_id.get(el.as_ref());
        if let Some(id_f64) = existing.as_f64()
            && id_f64.is_finite()
            && id_f64 >= 1.0
        {
            let id = id_f64 as u64;
            if el.is_connected() {
                self.id_to_element.insert(id, el.clone());
            }
            return id;
        }

        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.element_to_id
            .set(el.as_ref(), &JsValue::from_f64(id as f64));
        if el.is_connected() {
            self.id_to_element.insert(id, el.clone());
        }
        id
    }

    /// Evicts every tracked element where `!el.is_connected()`.
    pub fn prune_disconnected(&mut self) {
        self.id_to_element.retain(|_, el| el.is_connected());
    }

    /// Resolves live viewport bounds and border radii for a tracked [`TargetDescriptor`].
    ///
    /// - If the stored `Element` for `target.node_id` is still connected, computes its live
    ///   viewport rect and border radii.
    /// - If `!el.is_connected()`, immediately prunes it from `id_to_element` and attempts to
    ///   rematch via `document.get_element_by_id(dom_id)` then `document.query_selector(selector)`,
    ///   returning `TargetResolution::Resolved { ..., rematched_node_id: Some(new_id) }`.
    /// - Returns `TargetResolution::Detached` when unmounted or no valid box exists.
    pub fn resolve_target(
        &mut self,
        doc: &web_sys::Document,
        target: &TargetDescriptor,
    ) -> TargetResolution {
        if let Some(el) = self.id_to_element.get(&target.node_id).cloned() {
            if el.is_connected() {
                return if let Some(bounds) = resolve_web_element_viewport_rect(&el) {
                    let radii = extract_web_border_radii(&el, bounds);
                    TargetResolution::Resolved {
                        bounds,
                        border_radii: Some(radii),
                        rematched_node_id: None,
                    }
                } else {
                    TargetResolution::Detached
                };
            }
            self.id_to_element.remove(&target.node_id);
        }

        // Rematch Tier 1: `dom_id` via `document.get_element_by_id`.
        if let Some(dom_id) = target.dom_id.as_deref()
            && !dom_id.is_empty()
            && let Some(el) = doc.get_element_by_id(dom_id)
            && el.is_connected()
            && !is_element_in_overlay(&el)
            && let Some(bounds) = resolve_web_element_viewport_rect(&el)
        {
            let new_id = self.get_or_assign_id(&el);
            let radii = extract_web_border_radii(&el, bounds);
            return TargetResolution::Resolved {
                bounds,
                border_radii: Some(radii),
                rematched_node_id: Some(new_id),
            };
        }

        // Rematch Tier 2: CSS `selector` via `document.query_selector`.
        if let Some(selector) = target.selector.as_deref()
            && !selector.is_empty()
            && let Ok(Some(el)) = doc.query_selector(selector)
            && el.is_connected()
            && !is_element_in_overlay(&el)
            && el.tag_name().eq_ignore_ascii_case(&target.tag)
            && let Some(bounds) = resolve_web_element_viewport_rect(&el)
        {
            let new_id = self.get_or_assign_id(&el);
            let radii = extract_web_border_radii(&el, bounds);
            return TargetResolution::Resolved {
                bounds,
                border_radii: Some(radii),
                rematched_node_id: Some(new_id),
            };
        }

        TargetResolution::Detached
    }
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn parent_element_composed(el: &web_sys::Element) -> Option<web_sys::Element> {
    if let Some(parent) = el.parent_element() {
        return Some(parent);
    }
    let parent_node = el.parent_node()?;
    if let Some(shadow_root) = parent_node.dyn_ref::<web_sys::ShadowRoot>() {
        return Some(shadow_root.host());
    }
    None
}

/// Returns `true` if `el` or any of its composed (shadow-crossing) ancestors carries
/// `[data-lens-overlay]`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn is_element_in_overlay(el: &web_sys::Element) -> bool {
    let mut current = Some(el.clone());
    let mut depth = 0usize;
    while let Some(elem) = current {
        if depth >= MAX_SHADOW_DEPTH * 2 {
            break;
        }
        depth += 1;
        if elem.has_attribute(LENS_OVERLAY_ATTR) {
            return true;
        }
        if let Ok(Some(_)) = elem.closest("[data-lens-overlay]") {
            return true;
        }
        let root = elem.get_root_node();
        if let Some(sr) = root.dyn_ref::<web_sys::ShadowRoot>() {
            current = Some(sr.host());
        } else {
            break;
        }
    }
    false
}

/// Returns `true` if `node` (an element or descendant text/shadow node) lives inside
/// `[data-lens-overlay]`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn is_node_in_overlay(node: &web_sys::Node) -> bool {
    if let Some(el) = node.dyn_ref::<web_sys::Element>() {
        return is_element_in_overlay(el);
    }
    if let Some(parent_el) = node.parent_element() {
        return is_element_in_overlay(&parent_el);
    }
    if let Some(sr) = node.dyn_ref::<web_sys::ShadowRoot>() {
        return is_element_in_overlay(&sr.host());
    }
    false
}

/// Returns `true` if a DOM [`web_sys::Event`] originated inside `[data-lens-overlay]`
/// by inspecting `composedPath()` and falling back to `event.target()`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn is_event_target_in_overlay(evt: &web_sys::Event) -> bool {
    let path = evt.composed_path();
    let len = path.length();
    for i in 0..len {
        let item = path.get(i);
        if let Some(el) = item.dyn_ref::<web_sys::Element>()
            && el.has_attribute(LENS_OVERLAY_ATTR)
        {
            return true;
        }
    }

    if let Some(target) = evt.target() {
        if let Some(el) = target.dyn_ref::<web_sys::Element>() {
            return is_element_in_overlay(el);
        }
        if let Some(node) = target.dyn_ref::<web_sys::Node>() {
            return is_node_in_overlay(node);
        }
    }

    false
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn shadow_root_elements_from_point(
    sr: &web_sys::ShadowRoot,
    client_x: f32,
    client_y: f32,
) -> Option<js_sys::Array> {
    let fn_val = js_sys::Reflect::get(sr.as_ref(), &JsValue::from_str("elementsFromPoint")).ok()?;
    let func = fn_val.dyn_into::<js_sys::Function>().ok()?;
    let args = js_sys::Array::new();
    args.push(&JsValue::from_f64(f64::from(client_x)));
    args.push(&JsValue::from_f64(f64::from(client_y)));
    let res = func.apply(sr.as_ref(), &args).ok()?;
    res.dyn_into::<js_sys::Array>().ok()
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn pierce_open_shadow_roots(
    el: web_sys::Element,
    client_x: f32,
    client_y: f32,
    depth: usize,
) -> web_sys::Element {
    if depth >= MAX_SHADOW_DEPTH {
        return el;
    }
    let Some(sr) = el.shadow_root() else {
        return el;
    };
    let Some(items) = shadow_root_elements_from_point(&sr, client_x, client_y) else {
        return el;
    };

    let len = items.length();
    for i in 0..len {
        let Ok(candidate) = items.get(i).dyn_into::<web_sys::Element>() else {
            continue;
        };
        if candidate.is_same_node(Some(el.as_ref())) {
            continue;
        }
        if is_element_in_overlay(&candidate) {
            continue;
        }
        return pierce_open_shadow_roots(candidate, client_x, client_y, depth + 1);
    }

    el
}

/// Performs overlay-excluding hit-testing at viewport coordinates `(client_x, client_y)`,
/// recursing into open `shadowRoot` trees via `js_sys::Reflect::get(..., "elementsFromPoint")`
/// (requiring zero `web_sys_unstable_apis`).
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn hit_test_web_element(
    doc: &web_sys::Document,
    client_x: f32,
    client_y: f32,
) -> Option<web_sys::Element> {
    if !client_x.is_finite() || !client_y.is_finite() {
        return None;
    }
    let elements = doc.elements_from_point(client_x, client_y);
    let len = elements.length();
    let mut fallback: Option<web_sys::Element> = None;

    for i in 0..len {
        let Ok(el) = elements.get(i).dyn_into::<web_sys::Element>() else {
            continue;
        };
        if is_element_in_overlay(&el) {
            continue;
        }
        let pierced = pierce_open_shadow_roots(el, client_x, client_y, 0);
        if resolve_web_element_viewport_rect(&pierced).is_some() {
            return Some(pierced);
        }
        if fallback.is_none() {
            fallback = Some(pierced);
        }
    }

    fallback
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn union_child_element_rects(el: &web_sys::Element, depth: usize) -> Option<Rect> {
    if depth >= MAX_SHADOW_DEPTH {
        return None;
    }
    let mut rects = Vec::new();
    let mut child = el.first_element_child();
    while let Some(c) = child {
        if let Some(rect) = resolve_web_element_viewport_rect_inner(&c, depth + 1) {
            rects.push(rect);
        }
        child = c.next_element_sibling();
    }
    Rect::union_rects(rects)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn resolve_web_element_viewport_rect_inner(el: &web_sys::Element, depth: usize) -> Option<Rect> {
    if !el.is_connected() {
        return None;
    }

    let computed_display = web_sys::window()
        .and_then(|w| w.get_computed_style(el).ok().flatten())
        .and_then(|style| style.get_property_value("display").ok());

    if let Some(ref display) = computed_display {
        let trimmed = display.trim();
        if trimmed == "none" {
            return None;
        }
        if trimmed == "contents" {
            return union_child_element_rects(el, depth);
        }
    }

    let dom_rect = el.get_bounding_client_rect();
    let rect = dom_rect_to_lens_rect(&dom_rect);
    if rect.is_valid() {
        return Some(rect);
    }

    let client_rects = el.get_client_rects();
    let mut fragments = Vec::new();
    let len = client_rects.length();
    for i in 0..len {
        if let Some(r) = client_rects.item(i) {
            fragments.push(dom_rect_to_lens_rect(&r));
        }
    }
    if let Some(unioned) = Rect::union_rects(fragments) {
        return Some(unioned);
    }

    if el.first_element_child().is_some() {
        return union_child_element_rects(el, depth);
    }

    None
}

/// Resolves the viewport-space bounding box for `el`.
///
/// Handles `display: contents` and zero-area containers with rendered descendants by
/// unioning descendant rects via [`Rect::union_rects`].
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn resolve_web_element_viewport_rect(el: &web_sys::Element) -> Option<Rect> {
    resolve_web_element_viewport_rect_inner(el, 0)
}

/// Extracts and clamps computed per-corner [`BorderRadii`] for `el` against `bounds`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn extract_web_border_radii(el: &web_sys::Element, bounds: Rect) -> BorderRadii {
    if !bounds.is_valid() {
        return BorderRadii::ZERO;
    }
    let Some(style) = web_sys::window().and_then(|w| w.get_computed_style(el).ok().flatten())
    else {
        return BorderRadii::ZERO;
    };

    let tl = style
        .get_property_value("border-top-left-radius")
        .unwrap_or_default();
    let tr = style
        .get_property_value("border-top-right-radius")
        .unwrap_or_default();
    let br = style
        .get_property_value("border-bottom-right-radius")
        .unwrap_or_default();
    let bl = style
        .get_property_value("border-bottom-left-radius")
        .unwrap_or_default();

    parse_computed_border_radii(&tl, &tr, &br, &bl, bounds)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn extract_web_classes(el: &web_sys::Element) -> Vec<String> {
    el.get_attribute("class")
        .map(|raw| {
            raw.split_ascii_whitespace()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn extract_web_text_preview(el: &web_sys::Element) -> Option<String> {
    let tag = el.tag_name();
    if tag.eq_ignore_ascii_case("input") || tag.eq_ignore_ascii_case("textarea") {
        if let Ok(val) = js_sys::Reflect::get(el.as_ref(), &JsValue::from_str("value"))
            && let Some(raw) = val.as_string()
            && let Some(preview) = truncate_whitespace_collapsed(&raw, MAX_TEXT_PREVIEW_CHARS)
        {
            return Some(preview);
        }
        if let Some(attr) = el.get_attribute("value")
            && let Some(preview) = truncate_whitespace_collapsed(&attr, MAX_TEXT_PREVIEW_CHARS)
        {
            return Some(preview);
        }
    }

    el.text_content()
        .and_then(|raw| truncate_whitespace_collapsed(&raw, MAX_TEXT_PREVIEW_CHARS))
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn nth_of_type_index(el: &web_sys::Element, tag_lower: &str) -> (usize, usize) {
    let mut index = 1usize;
    let mut prev = el.previous_element_sibling();
    while let Some(sib) = prev {
        if sib.tag_name().eq_ignore_ascii_case(tag_lower) {
            index += 1;
        }
        prev = sib.previous_element_sibling();
    }

    let mut total = index;
    let mut next = el.next_element_sibling();
    while let Some(sib) = next {
        if sib.tag_name().eq_ignore_ascii_case(tag_lower) {
            total += 1;
        }
        next = sib.next_element_sibling();
    }

    (index, total)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn build_web_selector_segment(el: &web_sys::Element) -> (String, bool) {
    let dom_id = el.id();
    let trimmed_id = dom_id.trim();
    if !trimmed_id.is_empty() {
        return (format!("#{trimmed_id}"), true);
    }

    let tag = el.tag_name().to_ascii_lowercase();
    let mut segment = tag.clone();
    for class in extract_web_classes(el).into_iter().take(MAX_SELECTOR_CLASSES) {
        segment.push('.');
        segment.push_str(&class);
    }

    let (idx, total) = nth_of_type_index(el, &tag);
    if total > 1 {
        use std::fmt::Write;
        let _ = write!(segment, ":nth-of-type({idx})");
    }

    (segment, false)
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn build_web_selector(el: &web_sys::Element) -> Option<String> {
    let dom_id = el.id();
    let trimmed_id = dom_id.trim();
    if !trimmed_id.is_empty() {
        return Some(format!("#{trimmed_id}"));
    }

    let mut segments = Vec::new();
    let mut current = Some(el.clone());
    let mut depth = 0usize;
    while let Some(elem) = current {
        if depth >= MAX_ANCESTOR_DEPTH {
            break;
        }
        depth += 1;
        let (segment, is_id_anchor) = build_web_selector_segment(&elem);
        segments.push(segment);
        if is_id_anchor {
            break;
        }
        // Stay within the current tree scope (stop at ShadowRoot boundary) so the CSS
        // selector remains valid for `querySelector` within its root.
        current = elem.parent_element();
    }

    if segments.is_empty() {
        return None;
    }
    segments.reverse();
    Some(segments.join(" > "))
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn build_web_ancestor_path(el: &web_sys::Element) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = parent_element_composed(el);
    let mut depth = 0usize;
    while let Some(elem) = current {
        if depth >= MAX_ANCESTOR_DEPTH {
            break;
        }
        depth += 1;
        let mut label = elem.tag_name().to_ascii_lowercase();
        let dom_id = elem.id();
        let trimmed_id = dom_id.trim();
        if !trimmed_id.is_empty() {
            label.push('#');
            label.push_str(trimmed_id);
        } else if let Some(first_class) = extract_web_classes(&elem).into_iter().next() {
            label.push('.');
            label.push_str(&first_class);
        }
        path.push(label);
        current = parent_element_composed(&elem);
    }
    path.reverse();
    path
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
struct OwnedSourceAttrs {
    dx_source: Option<String>,
    lens_source: Option<String>,
    dx_component: Option<String>,
    lens_component: Option<String>,
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
fn extract_web_source_location(el: &web_sys::Element) -> Option<SourceLocation> {
    let mut owned_chain: Vec<OwnedSourceAttrs> = Vec::new();

    let mut current = Some(el.clone());
    let mut depth = 0usize;
    while let Some(elem) = current {
        if depth >= MAX_ANCESTOR_DEPTH {
            break;
        }
        depth += 1;
        owned_chain.push(OwnedSourceAttrs {
            dx_source: elem.get_attribute(DX_SOURCE_ATTR),
            lens_source: elem.get_attribute(LENS_SOURCE_ATTR),
            dx_component: elem.get_attribute(DX_COMPONENT_ATTR),
            lens_component: elem.get_attribute(LENS_COMPONENT_ATTR),
        });
        current = parent_element_composed(&elem);
    }

    let borrowed = owned_chain.iter().map(|entry| NodeSourceAttrs {
        dx_source: entry.dx_source.as_deref(),
        lens_source: entry.lens_source.as_deref(),
        dx_component: entry.dx_component.as_deref(),
        lens_component: entry.lens_component.as_deref(),
    });

    build_source_location_from_chain(borrowed)
}

/// Extracts a canonical [`TargetDescriptor`] for a connected browser DOM [`web_sys::Element`].
///
/// Computes viewport bounds (handling `display: contents` child union), clamped computed
/// border radii, selector, composed ancestor path, and `data-dx-*`/`data-lens-*`
/// `SourceLocation` (walking across open `ShadowRoot::host()` boundaries).
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn extract_web_target_descriptor(
    el: &web_sys::Element,
    surface_id: &str,
    registry: &mut WebElementRegistry,
) -> Option<TargetDescriptor> {
    if !el.is_connected() {
        return None;
    }
    let bounds = resolve_web_element_viewport_rect(el)?;
    let node_id = registry.get_or_assign_id(el);

    let raw_id = el.id();
    let trimmed_id = raw_id.trim();
    let dom_id = if trimmed_id.is_empty() {
        None
    } else {
        Some(trimmed_id.to_string())
    };
    let tag = el.tag_name().to_ascii_lowercase();
    let role = el
        .get_attribute("role")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let classes = extract_web_classes(el);
    let text_preview = extract_web_text_preview(el);
    let selector = build_web_selector(el);
    let ancestor_path = build_web_ancestor_path(el);
    let border_radii = extract_web_border_radii(el, bounds);
    let source_location = extract_web_source_location(el);

    Some(TargetDescriptor {
        surface_id: surface_id.to_string(),
        surface_kind: SurfaceKind::WebDom,
        node_id,
        dom_id,
        tag,
        role,
        classes,
        text_preview,
        selector,
        ancestor_path,
        bounds,
        border_radii,
        inlay_slot_id: None,
        source_location,
        metadata: BTreeMap::new(),
    })
}

/// Convenience wrapper over [`extract_web_target_descriptor`] using an ephemeral
/// [`WebElementRegistry`], intended for programmatic probes (e.g. `display: contents`
/// wrappers that do not appear in `document.elementsFromPoint`).
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn probe_web_target_descriptor(
    el: &web_sys::Element,
    surface_id: &str,
) -> Option<TargetDescriptor> {
    let mut registry = WebElementRegistry::new();
    extract_web_target_descriptor(el, surface_id, &mut registry)
}

/// Checks whether `el` or a composed ancestor matches a registered inlay slot in `inlays`
/// (preferring `[data-lens-inlay-slot]` and falling back to `el.id()`).
///
/// Returns `(slot_id, slot_viewport_rect, delegate)` when matched.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn find_web_inlay_slot(
    el: &web_sys::Element,
    inlays: &LensInlayRegistry,
) -> Option<(String, Rect, Rc<dyn LensInlayDelegate>)> {
    if inlays.is_empty() {
        return None;
    }

    let mut current = Some(el.clone());
    let mut depth = 0usize;
    while let Some(elem) = current {
        if depth >= MAX_ANCESTOR_DEPTH {
            break;
        }
        depth += 1;

        if let Some(attr_val) = elem.get_attribute(LENS_INLAY_SLOT_ATTR) {
            let slot_id = attr_val.trim();
            if !slot_id.is_empty()
                && let Some(delegate) = inlays.get(slot_id)
                && let Some(slot_rect) = resolve_web_element_viewport_rect(&elem)
            {
                return Some((slot_id.to_string(), slot_rect, delegate));
            }
        }

        let dom_id = elem.id();
        let trimmed_id = dom_id.trim();
        if !trimmed_id.is_empty()
            && let Some(delegate) = inlays.get(trimmed_id)
            && let Some(slot_rect) = resolve_web_element_viewport_rect(&elem)
        {
            return Some((trimmed_id.to_string(), slot_rect, delegate));
        }

        current = parent_element_composed(&elem);
    }

    None
}

/// Locates the viewport [`Rect`] of the live DOM element hosting `slot_id`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn find_web_inlay_slot_rect(doc: &web_sys::Document, slot_id: &str) -> Option<Rect> {
    if slot_id.is_empty() {
        return None;
    }
    let escaped = slot_id.replace('\\', "\\\\").replace('"', "\\\"");
    let selector = format!("[{LENS_INLAY_SLOT_ATTR}=\"{escaped}\"]");
    if let Ok(Some(el)) = doc.query_selector(&selector)
        && el.is_connected()
        && let Some(rect) = resolve_web_element_viewport_rect(&el)
    {
        return Some(rect);
    }

    if let Some(el) = doc.get_element_by_id(slot_id)
        && el.is_connected()
    {
        return resolve_web_element_viewport_rect(&el);
    }

    None
}

#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
#[inline]
fn offset_rect(rect: Rect, dx: f32, dy: f32) -> Rect {
    Rect::new(rect.x + dx, rect.y + dy, rect.width, rect.height)
}

/// Hit-tests `(client_x, client_y)` against the browser DOM, automatically delegating hits
/// inside registered [`LensInlayRegistry`] slots and translating inlay bounds back into
/// viewport coordinates.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn resolve_web_hit_target_descriptor(
    doc: &web_sys::Document,
    surface_id: &str,
    client_x: f32,
    client_y: f32,
    registry: &mut WebElementRegistry,
    inlays: &LensInlayRegistry,
) -> Option<TargetDescriptor> {
    let hit_el = hit_test_web_element(doc, client_x, client_y)?;

    if let Some((slot_id, slot_rect, delegate)) = find_web_inlay_slot(&hit_el, inlays) {
        let local_x = client_x - slot_rect.x;
        let local_y = client_y - slot_rect.y;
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

    extract_web_target_descriptor(&hit_el, surface_id, registry)
}

/// Refreshes viewport-space bounds for an embedded inlay target inside `doc`.
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub fn resolve_web_inlay_target_in_viewport(
    doc: &web_sys::Document,
    target: &TargetDescriptor,
    inlays: &LensInlayRegistry,
) -> Option<ResolvedInlayTarget> {
    let slot_id = target.inlay_slot_id.as_deref()?;
    let delegate = inlays.get(slot_id)?;
    let slot_rect = find_web_inlay_slot_rect(doc, slot_id)?;
    let mut resolved = delegate.resolve_inlay_target(target)?;
    resolved.bounds = offset_rect(resolved.bounds, slot_rect.x, slot_rect.y);
    if !resolved.bounds.is_valid() {
        return None;
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fm_w3_7_parse_css_border_radius_px_handles_percent_elliptical_px_zero_and_invalid() {
        // 50% on 120x32 pill resolves rx=60, ry=16 -> min(60, 16) = 16.0
        assert_eq!(parse_css_border_radius_px("50%", 120.0, 32.0), 16.0);

        // Elliptical syntax "8px 4px" resolves min(8, 4) = 4.0
        assert_eq!(parse_css_border_radius_px("8px 4px", 120.0, 32.0), 4.0);

        // Uniform pixel value
        assert_eq!(parse_css_border_radius_px("12px", 120.0, 32.0), 12.0);
        assert_eq!(parse_css_border_radius_px("12.5px", 120.0, 32.0), 12.5);

        // Zero and invalid inputs
        assert_eq!(parse_css_border_radius_px("0px", 120.0, 32.0), 0.0);
        assert_eq!(parse_css_border_radius_px("0", 120.0, 32.0), 0.0);
        assert_eq!(parse_css_border_radius_px("", 120.0, 32.0), 0.0);
        assert_eq!(parse_css_border_radius_px("-8px", 120.0, 32.0), 0.0);
        assert_eq!(parse_css_border_radius_px("auto", 120.0, 32.0), 0.0);
        assert_eq!(parse_css_border_radius_px("NaNpx", 120.0, 32.0), 0.0);
    }

    #[test]
    fn fm_w3_7_parse_computed_border_radii_clamps_to_bounds() {
        let pill_bounds = Rect::new(10.0, 20.0, 120.0, 32.0);
        let max_half = pill_bounds.width.min(pill_bounds.height) / 2.0;

        // 50% pill clamped cleanly to <= min(w, h) / 2
        let pill = parse_computed_border_radii("50%", "50%", "50%", "50%", pill_bounds);
        assert_eq!(pill, BorderRadii::uniform(16.0));
        assert!(pill.top_left <= max_half);
        assert!(pill.bottom_right <= max_half);

        // Oversized pixel radii (e.g. 999px) clamped cleanly to <= min(w, h) / 2
        let huge = parse_computed_border_radii("999px", "999px", "999px", "999px", pill_bounds);
        assert_eq!(huge, BorderRadii::uniform(16.0));

        // Mixed elliptical + pixel + zero
        let mixed = parse_computed_border_radii("8px 4px", "12px", "0px", "50%", pill_bounds);
        assert_eq!(mixed, BorderRadii::new(4.0, 12.0, 0.0, 16.0));

        // Invalid / zero-area bounds return BorderRadii::ZERO
        let invalid = parse_computed_border_radii(
            "12px",
            "12px",
            "12px",
            "12px",
            Rect::new(0.0, 0.0, 0.0, 20.0),
        );
        assert_eq!(invalid, BorderRadii::ZERO);
    }

    #[test]
    fn truncate_whitespace_collapsed_is_utf8_safe_and_caps_at_limit() {
        let input = "  Hello   한글   World  ";
        assert_eq!(
            truncate_whitespace_collapsed(input, 120).as_deref(),
            Some("Hello 한글 World")
        );
        assert_eq!(
            truncate_whitespace_collapsed(input, 8).as_deref(),
            Some("Hello 한글")
        );
        assert_eq!(truncate_whitespace_collapsed("   \n\t  ", 120), None);
    }
}
