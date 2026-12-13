use std::collections::BTreeMap;

use blitz_dom::{BaseDocument, BoundingRect, CopyStyleGetters, Node, NodeData, NodeId, local_name};
use lenscore::{BorderRadii, Rect, SourceLocation, SurfaceKind, TargetDescriptor};

use crate::source_location::{
    DX_COMPONENT_ATTR, DX_SOURCE_ATTR, LENS_COMPONENT_ATTR, LENS_SOURCE_ATTR, NodeSourceAttrs,
    build_source_location_from_chain,
};

const MAX_TEXT_PREVIEW_CHARS: usize = 120;
const MAX_SELECTOR_CLASSES: usize = 2;

#[inline]
fn bounding_rect_to_lens_rect(rect: BoundingRect) -> Rect {
    Rect::new(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    )
}

#[inline]
fn is_display_contents(node: &Node) -> bool {
    node.primary_styles()
        .is_some_and(|styles| styles.clone_display().is_contents())
}

/// Resolves the viewport-space axis-aligned bounding rectangle of `node_id`.
///
/// - For `display: contents` elements, recursively unions element children's resolved rects
///   via [`lenscore::Rect::union_rects`].
/// - Otherwise queries `doc.bounding_client_rect(node_id)` (accounting for 2D transforms,
///   scroll offsets, and `position: fixed`).
/// - Falls back to the union of `doc.inline_fragment_rects(node_id)` when `bounding_client_rect`
///   returns `None` or a zero-area/invalid rectangle for non-atomic inline elements.
pub fn resolve_node_viewport_rect(doc: &BaseDocument, node_id: NodeId) -> Option<Rect> {
    let node = doc.get_node(node_id)?;

    if is_display_contents(node) {
        let child_rects = node
            .children
            .iter()
            .copied()
            .filter(|child_id| doc.get_node(*child_id).is_some_and(|c| c.is_element()))
            .filter_map(|child_id| resolve_node_viewport_rect(doc, child_id));
        return Rect::union_rects(child_rects);
    }

    if let Some(raw) = doc.bounding_client_rect(node_id) {
        let rect = bounding_rect_to_lens_rect(raw);
        if rect.is_valid() {
            return Some(rect);
        }
    }

    if let Some(fragments) = doc.inline_fragment_rects(node_id) {
        let rects = fragments.map(bounding_rect_to_lens_rect);
        if let Some(unioned) = Rect::union_rects(rects) {
            return Some(unioned);
        }
    }

    None
}

fn parse_resolved_radius_token(token: &str, basis: f32) -> Option<f32> {
    let trimmed = token.trim();
    if let Some(px) = trimmed.strip_suffix("px") {
        px.parse::<f32>().ok()
    } else if let Some(pct) = trimmed.strip_suffix('%') {
        pct.parse::<f32>().ok().map(|v| (v / 100.0) * basis)
    } else if trimmed == "0" {
        Some(0.0)
    } else {
        None
    }
}

fn fallback_resolved_corner_radius(
    doc: &BaseDocument,
    node_id: NodeId,
    property: &str,
    bounds: Rect,
) -> f32 {
    let raw = doc.resolved_style_value(node_id, property);
    let mut parts = raw.split_ascii_whitespace();
    let Some(first) = parts.next() else {
        return 0.0;
    };
    let rx = parse_resolved_radius_token(first, bounds.width).unwrap_or(0.0);
    let ry = match parts.next() {
        Some(second) => parse_resolved_radius_token(second, bounds.height).unwrap_or(rx),
        None => parse_resolved_radius_token(first, bounds.height).unwrap_or(rx),
    };
    rx.min(ry)
}

/// Extracts computed per-corner border radii for `node_id` from `primary_styles()`
/// and clamps them to `bounds` via [`BorderRadii::clamped_for`].
pub fn extract_border_radii(doc: &BaseDocument, node_id: NodeId, bounds: Rect) -> BorderRadii {
    if !bounds.is_valid() {
        return BorderRadii::ZERO;
    }
    let Some(node) = doc.get_node(node_id) else {
        return BorderRadii::ZERO;
    };
    let Some(styles) = node.primary_styles() else {
        return BorderRadii::ZERO;
    };

    let border = styles.get_border();
    let resolve_axis = |len: Option<f32>, pct: Option<f32>, basis: f32| -> Option<f32> {
        if let Some(px) = len {
            Some(px)
        } else {
            pct.map(|p| p * basis)
        }
    };

    macro_rules! resolve_corner {
        ($field:ident, $prop:literal) => {{
            let corner = &border.$field.0;
            let rx = resolve_axis(
                corner.width.0.to_length().map(|l| l.px()),
                corner.width.0.to_percentage().map(|p| p.0),
                bounds.width,
            );
            let ry = resolve_axis(
                corner.height.0.to_length().map(|l| l.px()),
                corner.height.0.to_percentage().map(|p| p.0),
                bounds.height,
            );
            match (rx, ry) {
                (Some(x), Some(y)) => x.min(y),
                _ => fallback_resolved_corner_radius(doc, node_id, $prop, bounds),
            }
        }};
    }

    let raw = BorderRadii::new(
        resolve_corner!(border_top_left_radius, "border-top-left-radius"),
        resolve_corner!(border_top_right_radius, "border-top-right-radius"),
        resolve_corner!(border_bottom_right_radius, "border-bottom-right-radius"),
        resolve_corner!(border_bottom_left_radius, "border-bottom-left-radius"),
    );

    raw.clamped_for(bounds)
}

fn truncate_whitespace_collapsed(input: &str, max_chars: usize) -> Option<String> {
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

fn collect_descendant_text(doc: &BaseDocument, node_id: NodeId, out: &mut String, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Some(node) = doc.get_node(node_id) else {
        return;
    };
    match &node.data {
        NodeData::Text(text) => {
            if !text.content.is_empty() {
                if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                    out.push(' ');
                }
                out.push_str(&text.content);
            }
        }
        NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
            for &child_id in &node.children {
                collect_descendant_text(doc, child_id, out, limit);
                if out.len() >= limit {
                    break;
                }
            }
        }
        _ => {}
    }
}

fn extract_text_preview(doc: &BaseDocument, node: &Node) -> Option<String> {
    if let Some(el) = node.element_data()
        && let Some(input_data) = el.text_input_data()
    {
        let raw = input_data.editor.raw_text();
        if let Some(preview) = truncate_whitespace_collapsed(raw, MAX_TEXT_PREVIEW_CHARS) {
            return Some(preview);
        }
    }

    let mut raw = String::new();
    // Collect a generous raw buffer (whitespace may collapse) before normalizing to 120 chars.
    collect_descendant_text(doc, node.id, &mut raw, MAX_TEXT_PREVIEW_CHARS * 4);
    truncate_whitespace_collapsed(&raw, MAX_TEXT_PREVIEW_CHARS)
}

fn nth_of_type_index(doc: &BaseDocument, node_id: NodeId, tag: &str) -> (usize, usize) {
    let Some(parent_id) = doc.get_node(node_id).and_then(|n| n.parent) else {
        return (1, 1);
    };
    let Some(parent) = doc.get_node(parent_id) else {
        return (1, 1);
    };
    let mut index = 0usize;
    let mut total = 0usize;
    for &sibling_id in &parent.children {
        if let Some(sibling) = doc.get_node(sibling_id)
            && let Some(el) = sibling.element_data()
            && &*el.name.local == tag
        {
            total += 1;
            if sibling_id == node_id {
                index = total;
            }
        }
    }
    (index.max(1), total.max(1))
}

fn build_selector_segment(doc: &BaseDocument, node_id: NodeId) -> Option<(String, bool)> {
    let node = doc.get_node(node_id)?;
    let el = node.element_data()?;
    if let Some(dom_id) = el.id.as_ref().map(|a| a.to_string()).filter(|s| !s.is_empty()) {
        return Some((format!("#{dom_id}"), true));
    }

    let tag: &str = &el.name.local;
    let mut segment = String::from(tag);
    for class in el
        .classes
        .iter()
        .map(|c| c.to_string())
        .filter(|c| !c.is_empty())
        .take(MAX_SELECTOR_CLASSES)
    {
        segment.push('.');
        segment.push_str(&class);
    }

    let (idx, total) = nth_of_type_index(doc, node_id, tag);
    if total > 1 {
        use std::fmt::Write;
        let _ = write!(segment, ":nth-of-type({idx})");
    }

    Some((segment, false))
}

fn build_selector(doc: &BaseDocument, node_id: NodeId) -> Option<String> {
    let node = doc.get_node(node_id)?;
    let el = node.element_data()?;
    if let Some(dom_id) = el.id.as_ref().map(|a| a.to_string()).filter(|s| !s.is_empty()) {
        return Some(format!("#{dom_id}"));
    }

    let mut segments = Vec::new();
    let mut current = Some(node_id);
    while let Some(id) = current {
        let Some(n) = doc.get_node(id) else {
            break;
        };
        if n.is_element() {
            let Some((segment, is_id_anchor)) = build_selector_segment(doc, id) else {
                break;
            };
            segments.push(segment);
            if is_id_anchor {
                break;
            }
        }
        current = n.parent;
    }

    if segments.is_empty() {
        return None;
    }
    segments.reverse();
    Some(segments.join(" > "))
}

fn build_ancestor_path(doc: &BaseDocument, node_id: NodeId) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = doc.get_node(node_id).and_then(|n| n.parent);
    while let Some(id) = current {
        let Some(node) = doc.get_node(id) else {
            break;
        };
        if let Some(el) = node.element_data() {
            let mut label = el.name.local.to_string();
            if let Some(dom_id) = el.id.as_ref().map(|a| a.to_string()).filter(|s| !s.is_empty()) {
                label.push('#');
                label.push_str(&dom_id);
            } else if let Some(first_class) = el
                .classes
                .iter()
                .map(|c| c.to_string())
                .find(|c| !c.is_empty())
            {
                label.push('.');
                label.push_str(&first_class);
            }
            path.push(label);
        }
        current = node.parent;
    }
    path.reverse();
    path
}

fn attr_value<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attrs()?
        .iter()
        .find(|attr| &*attr.name.local == name)
        .map(|attr| attr.value.as_str())
}

fn extract_source_location(doc: &BaseDocument, node_id: NodeId) -> Option<SourceLocation> {
    let mut chain = Vec::new();
    let mut current = Some(node_id);
    while let Some(id) = current {
        let Some(node) = doc.get_node(id) else {
            break;
        };
        if node.is_element() {
            chain.push(NodeSourceAttrs {
                dx_source: attr_value(node, DX_SOURCE_ATTR),
                lens_source: attr_value(node, LENS_SOURCE_ATTR),
                dx_component: attr_value(node, DX_COMPONENT_ATTR),
                lens_component: attr_value(node, LENS_COMPONENT_ATTR),
            });
        }
        current = node.parent;
    }
    build_source_location_from_chain(chain)
}

/// Extracts a canonical [`TargetDescriptor`] for an element `node_id` in a Blitz [`BaseDocument`].
///
/// Returns `None` if `node_id` does not exist, is not an element, or has no valid viewport bounds.
pub fn extract_target_descriptor(
    doc: &BaseDocument,
    surface_id: &str,
    node_id: NodeId,
) -> Option<TargetDescriptor> {
    let node = doc.get_node(node_id)?;
    let el = node.element_data()?;
    let bounds = resolve_node_viewport_rect(doc, node_id)?;

    let dom_id = el
        .id
        .as_ref()
        .map(|a| a.to_string())
        .filter(|s| !s.is_empty());
    let tag = el.name.local.to_string();
    let role = el
        .attr(local_name!("role"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let classes: Vec<String> = el
        .classes
        .iter()
        .map(|c| c.to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let text_preview = extract_text_preview(doc, node);
    let selector = build_selector(doc, node_id);
    let ancestor_path = build_ancestor_path(doc, node_id);
    let border_radii = extract_border_radii(doc, node_id, bounds);
    let source_location = extract_source_location(doc, node_id);

    Some(TargetDescriptor {
        surface_id: surface_id.to_string(),
        surface_kind: SurfaceKind::BlitzDom,
        node_id: node_id.as_u64(),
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
