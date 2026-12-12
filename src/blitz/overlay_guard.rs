use blitz_dom::traversal::TreeTraverser;
use blitz_dom::{BaseDocument, NodeId, taffy};

/// HTML attribute name marking the Lens overlay root and its descendant overlay elements.
pub const LENS_OVERLAY_ATTR: &str = "data-lens-overlay";

/// Attribute value identifying the single Lens overlay root element (`data-lens-overlay="root"`).
pub const LENS_OVERLAY_ROOT_VALUE: &str = "root";

/// Stacking z-index reserved for the Lens overlay root container.
pub const LENS_OVERLAY_Z_INDEX: i32 = 2_147_483_640;

const OFF_SCREEN_COORD: f32 = -1_000_000.0;

/// Returns `true` if `node_id` is `overlay_root_id`, carries `data-lens-overlay`,
/// or has an ancestor matching either condition.
pub fn is_in_overlay_subtree(
    doc: &BaseDocument,
    node_id: NodeId,
    overlay_root_id: Option<NodeId>,
) -> bool {
    let mut current = Some(node_id);
    while let Some(id) = current {
        if Some(id) == overlay_root_id {
            return true;
        }
        let Some(node) = doc.get_node(id) else {
            break;
        };
        if node
            .attrs()
            .is_some_and(|attrs| attrs.iter().any(|attr| &*attr.name.local == LENS_OVERLAY_ATTR))
        {
            return true;
        }
        current = node.parent;
    }
    false
}

/// Locates the first element in `doc` carrying `data-lens-overlay="root"`.
pub fn find_overlay_root(doc: &BaseDocument) -> Option<NodeId> {
    TreeTraverser::new(doc).find(|&node_id| {
        doc.get_node(node_id).is_some_and(|node| {
            node.is_element()
                && node.attrs().is_some_and(|attrs| {
                    attrs.iter().any(|attr| {
                        &*attr.name.local == LENS_OVERLAY_ATTR
                            && attr.value == LENS_OVERLAY_ROOT_VALUE
                    })
                })
        })
    })
}

/// RAII guard that temporarily moves the Lens overlay root's `final_layout` off-screen
/// with zero size, without dirtying Stylo styles or triggering relayout.
///
/// Dropping the guard restores the exact saved `taffy::Layout` unconditionally,
/// including during panic unwinding.
pub struct OverlayHitGuard<'a> {
    doc: &'a mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    saved_layout: Option<taffy::Layout>,
}

impl<'a> OverlayHitGuard<'a> {
    /// Creates a guard hiding `overlay_root_id` (falling back to [`find_overlay_root`] when `None`).
    pub fn new(doc: &'a mut BaseDocument, overlay_root_id: Option<NodeId>) -> Self {
        let resolved_root = overlay_root_id.or_else(|| find_overlay_root(doc));
        let saved_layout = resolved_root.and_then(|root_id| {
            let node = doc.get_node_mut(root_id)?;
            node.try_layout_data()?;
            let saved = *node.final_layout();
            let layout = node.final_layout_mut();
            layout.location = taffy::Point {
                x: OFF_SCREEN_COORD,
                y: OFF_SCREEN_COORD,
            };
            layout.size = taffy::Size {
                width: 0.0,
                height: 0.0,
            };
            Some(saved)
        });

        Self {
            doc,
            overlay_root_id: resolved_root,
            saved_layout,
        }
    }

    /// Borrows the underlying [`BaseDocument`] while the overlay is hidden.
    pub fn doc(&self) -> &BaseDocument {
        self.doc
    }

    /// Mutably borrows the underlying [`BaseDocument`] while the overlay is hidden.
    pub fn doc_mut(&mut self) -> &mut BaseDocument {
        self.doc
    }

    /// Returns the resolved overlay root [`NodeId`], if one was found.
    pub fn overlay_root_id(&self) -> Option<NodeId> {
        self.overlay_root_id
    }
}

impl Drop for OverlayHitGuard<'_> {
    fn drop(&mut self) {
        if let (Some(root_id), Some(saved)) = (self.overlay_root_id, self.saved_layout)
            && let Some(node) = self.doc.get_node_mut(root_id)
            && node.try_layout_data().is_some()
        {
            *node.final_layout_mut() = saved;
        }
    }
}

/// Runs `f` with the Lens overlay root temporarily hidden via [`OverlayHitGuard`],
/// guaranteeing exact layout restoration on normal return or panic unwind.
pub fn with_overlay_hidden<R>(
    doc: &mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    f: impl FnOnce(&mut BaseDocument) -> R,
) -> R {
    let mut guard = OverlayHitGuard::new(doc, overlay_root_id);
    f(guard.doc_mut())
}

/// Performs unmodified Blitz `element_from_point(x, y)` hit-testing while ignoring
/// the Lens overlay subtree, then applies a defense-in-depth subtree check on the result.
pub fn hit_ignoring_overlay(
    doc: &mut BaseDocument,
    overlay_root_id: Option<NodeId>,
    x: f32,
    y: f32,
) -> Option<NodeId> {
    let (resolved_root, candidate) = {
        let guard = OverlayHitGuard::new(doc, overlay_root_id);
        let root = guard.overlay_root_id();
        let hit = guard.doc().element_from_point(x, y);
        (root, hit)
    };

    let hit_id = candidate?;
    if is_in_overlay_subtree(doc, hit_id, resolved_root) {
        None
    } else {
        Some(hit_id)
    }
}
