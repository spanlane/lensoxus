use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::{Rc, Weak};

use lenscore::{BorderRadii, Rect, TargetDescriptor};

/// HTML attribute name identifying an embedded canvas inlay slot inside `<LensHost>`.
pub const LENS_INLAY_SLOT_ATTR: &str = "data-lens-inlay-slot";

/// Refreshed slot-local geometry returned by [`LensInlayDelegate::resolve_inlay_target`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedInlayTarget {
    /// Target bounding box in slot-local logical CSS pixels.
    pub bounds: Rect,
    /// Target border radii in logical CSS pixels.
    pub border_radii: BorderRadii,
    /// If the original `node_id` unmounted and was re-matched via `dom_id`, carries the new `node_id`.
    pub rematched_node_id: Option<u64>,
}

/// Renderer-neutral delegate implemented by embedded canvas surfaces (e.g., `<UiCanvas>`)
/// so an enclosing `<LensHost>` can inspect, highlight, and pin targets inside the canvas slot.
///
/// Implementations MUST use non-panicking `try_borrow()` on internal host cells and MUST NOT
/// mutably borrow the outer Blitz `BaseDocument`.
pub trait LensInlayDelegate {
    /// Unique non-empty slot identifier matching the outer element's `data-lens-inlay-slot` or `id`.
    fn slot_id(&self) -> &str;

    /// Hit-tests `(local_x, local_y)` (CSS logical pixels relative to slot top-left) and returns a
    /// [`TargetDescriptor`] with slot-local `bounds`.
    fn hit_test_inlay(&self, local_x: f32, local_y: f32) -> Option<TargetDescriptor>;

    /// Refreshes slot-local bounds for a previously hovered, selected, or pinned inlay target
    /// (accepting the full `&TargetDescriptor` so custom entities can delegate via `metadata`
    /// and widgets can re-match via `dom_id` after remount).
    fn resolve_inlay_target(&self, target: &TargetDescriptor) -> Option<ResolvedInlayTarget>;
}

type InlaySlotMap = BTreeMap<String, Rc<dyn LensInlayDelegate>>;

/// Context-provided registry mapping embedded inlay slot IDs to their [`LensInlayDelegate`].
#[derive(Clone, Default)]
pub struct LensInlayRegistry {
    slots: Rc<RefCell<InlaySlotMap>>,
}

impl fmt::Debug for LensInlayRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.slots.try_borrow().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("LensInlayRegistry")
            .field("slot_count", &count)
            .finish()
    }
}

impl PartialEq for LensInlayRegistry {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.slots, &other.slots)
    }
}

impl LensInlayRegistry {
    /// Creates an empty [`LensInlayRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `delegate` under `delegate.slot_id()` and returns an RAII [`LensInlayGuard`]
    /// that unregisters the slot on drop (only if this exact `Rc` registration is still active).
    pub fn register(&self, delegate: Rc<dyn LensInlayDelegate>) -> LensInlayGuard {
        let slot_id = delegate.slot_id().trim().to_string();
        if slot_id.is_empty() {
            return LensInlayGuard {
                slots: Rc::downgrade(&self.slots),
                slot_id,
                delegate: None,
            };
        }

        self.slots
            .borrow_mut()
            .insert(slot_id.clone(), Rc::clone(&delegate));

        LensInlayGuard {
            slots: Rc::downgrade(&self.slots),
            slot_id,
            delegate: Some(delegate),
        }
    }

    /// Looks up a registered delegate by `slot_id`, releasing the internal `RefCell` borrow
    /// before returning the cloned `Rc`.
    pub fn get(&self, slot_id: &str) -> Option<Rc<dyn LensInlayDelegate>> {
        if slot_id.is_empty() {
            return None;
        }
        self.slots.borrow().get(slot_id).cloned()
    }

    /// Returns the number of currently registered inlay slots.
    pub fn len(&self) -> usize {
        self.slots.borrow().len()
    }

    /// Returns `true` if no inlay slots are registered.
    pub fn is_empty(&self) -> bool {
        self.slots.borrow().is_empty()
    }
}

/// RAII registration guard returned by [`LensInlayRegistry::register`].
///
/// Dropping this guard removes the slot entry only if the currently stored delegate
/// is pointer-identical (`Rc::ptr_eq`) to the registration owned by this guard.
pub struct LensInlayGuard {
    slots: Weak<RefCell<InlaySlotMap>>,
    slot_id: String,
    delegate: Option<Rc<dyn LensInlayDelegate>>,
}

impl LensInlayGuard {
    /// Returns the slot identifier associated with this registration guard.
    pub fn slot_id(&self) -> &str {
        &self.slot_id
    }
}

impl fmt::Debug for LensInlayGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LensInlayGuard")
            .field("slot_id", &self.slot_id)
            .field("active", &self.delegate.is_some())
            .finish()
    }
}

impl Drop for LensInlayGuard {
    fn drop(&mut self) {
        let Some(delegate) = self.delegate.take() else {
            return;
        };
        let Some(slots) = self.slots.upgrade() else {
            return;
        };
        if let Ok(mut map) = slots.try_borrow_mut() {
            let matches = map
                .get(&self.slot_id)
                .is_some_and(|current| Rc::ptr_eq(current, &delegate));
            if matches {
                map.remove(&self.slot_id);
            }
        }
    }
}

/// Consumes the enclosing [`LensInlayRegistry`] provided by `<LensHost>`, if present.
pub fn use_lens_inlay_registry() -> Option<LensInlayRegistry> {
    dioxus::prelude::try_consume_context::<LensInlayRegistry>()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyDelegate {
        id: &'static str,
    }

    impl LensInlayDelegate for DummyDelegate {
        fn slot_id(&self) -> &str {
            self.id
        }

        fn hit_test_inlay(&self, _local_x: f32, _local_y: f32) -> Option<TargetDescriptor> {
            None
        }

        fn resolve_inlay_target(&self, _target: &TargetDescriptor) -> Option<ResolvedInlayTarget> {
            None
        }
    }

    #[test]
    fn guard_drop_only_removes_matching_rc_registration() {
        let registry = LensInlayRegistry::default();
        assert!(registry.is_empty());

        let first: Rc<dyn LensInlayDelegate> = Rc::new(DummyDelegate { id: "slot-a" });
        let second: Rc<dyn LensInlayDelegate> = Rc::new(DummyDelegate { id: "slot-a" });

        let guard_first = registry.register(Rc::clone(&first));
        assert_eq!(registry.len(), 1);
        assert!(Rc::ptr_eq(&registry.get("slot-a").unwrap(), &first));

        // Replacing the slot with a newer registration.
        let guard_second = registry.register(Rc::clone(&second));
        assert_eq!(registry.len(), 1);
        assert!(Rc::ptr_eq(&registry.get("slot-a").unwrap(), &second));

        // Dropping the older guard MUST NOT remove the newer registration.
        drop(guard_first);
        assert_eq!(registry.len(), 1);
        assert!(Rc::ptr_eq(&registry.get("slot-a").unwrap(), &second));

        // Dropping the active guard removes the slot cleanly.
        drop(guard_second);
        assert!(registry.is_empty());
        assert!(registry.get("slot-a").is_none());
    }

    #[test]
    fn get_releases_refcell_borrow_before_returning() {
        let registry = LensInlayRegistry::default();
        let delegate: Rc<dyn LensInlayDelegate> = Rc::new(DummyDelegate { id: "slot-b" });
        let _guard = registry.register(delegate);

        // Holding the returned Rc must not block subsequent mutable registrations.
        let fetched = registry.get("slot-b").expect("slot-b registered");
        let other: Rc<dyn LensInlayDelegate> = Rc::new(DummyDelegate { id: "slot-c" });
        let _guard_c = registry.register(other);
        assert_eq!(registry.len(), 2);
        assert_eq!(fetched.slot_id(), "slot-b");
    }
}
