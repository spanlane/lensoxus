use std::path::Path;

use anyrender::{AntiAliasing, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{BaseDocument, NodeId};
use peniko::Fill;
use peniko::kurbo::Rect as KurboRect;

use super::descriptor::resolve_node_viewport_rect;
use super::overlay_guard::with_overlay_hidden;

/// Metadata for a PNG screenshot written to disk by [`capture_target_png_to_file`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureArtifact {
    pub file_path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub node_id: Option<u64>,
}

/// Renders `doc` into an RGBA8 pixel buffer via `VelloCpuImageRenderer` while hiding
/// the Lens overlay subtree with [`OverlayHitGuard`](super::OverlayHitGuard), and
/// optionally crops to `target_node_id`'s viewport rectangle.
///
/// Returns `(width, height, rgba_bytes)` in physical pixel dimensions.
pub fn capture_target_rgba(
    doc: &mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    target_node_id: Option<NodeId>,
) -> Result<(u32, u32, Vec<u8>), String> {
    let (width, height) = doc.viewport().window_size;
    if width == 0 || height == 0 {
        return Err(format!(
            "Document viewport has zero dimensions ({width}x{height})"
        ));
    }
    let scale = doc.viewport().scale_f64();

    let crop_rect = if let Some(target_id) = target_node_id {
        let bounds = resolve_node_viewport_rect(doc, target_id).ok_or_else(|| {
            format!(
                "Target node #{} has no valid viewport bounds",
                target_id.as_u64()
            )
        })?;

        let crop_x = (bounds.x as f64 * scale).round() as i32;
        let crop_y = (bounds.y as f64 * scale).round() as i32;
        let crop_w = (bounds.width as f64 * scale).round() as i32;
        let crop_h = (bounds.height as f64 * scale).round() as i32;

        let left = crop_x.clamp(0, width as i32) as u32;
        let top = crop_y.clamp(0, height as i32) as u32;
        let right = (crop_x + crop_w).clamp(0, width as i32) as u32;
        let bottom = (crop_y + crop_h).clamp(0, height as i32) as u32;

        let final_w = right.saturating_sub(left);
        let final_h = bottom.saturating_sub(top);
        if final_w == 0 || final_h == 0 {
            return Err(format!(
                "Target node #{} has no visible pixels inside viewport {}x{} (bounds: {:?}, scale: {})",
                target_id.as_u64(),
                width,
                height,
                bounds,
                scale
            ));
        }

        Some((left, top, final_w, final_h))
    } else {
        None
    };

    let full_buffer = with_overlay_hidden(doc, overlay_root_id, |doc| {
        anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| {
                scene.fill(
                    Fill::NonZero,
                    Default::default(),
                    blitz_dom::util::Color::WHITE,
                    Default::default(),
                    &KurboRect::new(0.0, 0.0, width as f64, height as f64),
                    AntiAliasing::default(),
                );
                blitz_paint::paint_scene(scene, doc, scale, width, height, 0, 0);
            },
            width,
            height,
        )
    });

    if let Some((left, top, crop_w, crop_h)) = crop_rect {
        let mut cropped = Vec::with_capacity((crop_w * crop_h * 4) as usize);
        let bottom = top + crop_h;
        for y in top..bottom {
            let row_start = ((y * width + left) * 4) as usize;
            let row_end = row_start + (crop_w * 4) as usize;
            cropped.extend_from_slice(&full_buffer[row_start..row_end]);
        }
        Ok((crop_w, crop_h, cropped))
    } else {
        Ok((width, height, full_buffer))
    }
}

/// Captures an overlay-free PNG screenshot of `doc` (optionally cropped to `target_node_id`).
///
/// Returns `(width, height, png_bytes)`.
pub fn capture_target_png_bytes(
    doc: &mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    target_node_id: Option<NodeId>,
) -> Result<(u32, u32, Vec<u8>), String> {
    let (width, height, rgba) = capture_target_rgba(doc, overlay_root_id, target_node_id)?;

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Failed to initialize PNG header: {e}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| format!("Failed to encode PNG image data: {e}"))?;
    }

    Ok((width, height, png_bytes))
}

/// Captures an overlay-free PNG screenshot of `doc` and writes it to `output_path`.
pub fn capture_target_png_to_file(
    doc: &mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    target_node_id: Option<NodeId>,
    output_path: impl AsRef<Path>,
) -> Result<CaptureArtifact, String> {
    let (width, height, png_bytes) =
        capture_target_png_bytes(doc, overlay_root_id, target_node_id)?;
    let path = output_path.as_ref();

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create output directory {}: {e}", parent.display()))?;
    }

    std::fs::write(path, &png_bytes)
        .map_err(|e| format!("Failed to write PNG file {}: {e}", path.display()))?;

    Ok(CaptureArtifact {
        file_path: path.to_string_lossy().into_owned(),
        width,
        height,
        bytes: png_bytes.len(),
        node_id: target_node_id.map(|id| id.as_u64()),
    })
}
