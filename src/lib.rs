pub use lenscore;

#[cfg(feature = "blitz-native")]
pub mod blitz;
pub mod controller;
#[cfg(feature = "blitz-native")]
pub mod host;
#[cfg(feature = "hub-client")]
pub mod hub_sync;
pub mod inlay;

#[cfg(feature = "blitz-native")]
pub use blitz::*;
pub use controller::{
    LensController, POPOVER_DEFAULT_HEIGHT_PX, POPOVER_DEFAULT_MARGIN_PX, POPOVER_DEFAULT_WIDTH_PX,
    POPOVER_TARGET_GAP_PX, PinView, PopoverPlacement, compute_popover_position, current_time_ms,
};
#[cfg(feature = "blitz-native")]
pub use host::{LensHost, LensHostConfig};
#[cfg(feature = "hub-client")]
pub use hub_sync::{HubCommand, HubInboundEvent, HubSyncConfig, HubSyncWorker};
pub use inlay::{
    LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayGuard, LensInlayRegistry,
    ResolvedInlayTarget, use_lens_inlay_registry,
};

pub mod prelude {
    pub use crate::controller::{
        LensController, PinView, PopoverPlacement, compute_popover_position,
    };
    #[cfg(feature = "blitz-native")]
    pub use crate::host::{LensHost, LensHostConfig};
    #[cfg(feature = "hub-client")]
    pub use crate::hub_sync::{HubCommand, HubInboundEvent, HubSyncConfig, HubSyncWorker};
    pub use crate::inlay::{
        LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayGuard, LensInlayRegistry,
        ResolvedInlayTarget, use_lens_inlay_registry,
    };
    pub use lenscore::{
        Annotation, AnnotationIntent, AnnotationSeverity, AnnotationStatus, BorderRadii,
        LensError, LensEvent, LensEventEnvelope, MessageRole, Rect, SurfaceKind, TargetDescriptor,
        ThreadMessage,
    };
}
