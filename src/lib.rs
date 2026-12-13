pub use lenscore;

#[cfg(feature = "blitz-native")]
pub mod blitz;
pub mod controller;
#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
pub mod host;
pub mod host_overlay;
#[cfg(feature = "hub-client")]
pub mod hub_sync;
pub mod inlay;
pub mod source_location;
#[cfg(any(feature = "web-dom", test))]
pub mod web;

#[cfg(feature = "blitz-native")]
pub use blitz::*;
pub use controller::{
    LensController, POPOVER_DEFAULT_HEIGHT_PX, POPOVER_DEFAULT_MARGIN_PX, POPOVER_DEFAULT_WIDTH_PX,
    POPOVER_TARGET_GAP_PX, PinView, PopoverPlacement, TargetResolution, compute_popover_position,
    current_time_ms, monotonic_now_ms,
};
#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
pub use host::LensHost;
#[cfg(all(feature = "blitz-native", not(target_arch = "wasm32")))]
pub use host::NativeEscapeDedup;
pub use host_overlay::{
    LENS_OVERLAY_ATTR, LENS_OVERLAY_ROOT_VALUE, LENS_OVERLAY_Z_INDEX, LensHostConfig,
    OverlaySnapshot, format_target_badge, highlight_box_style, overlay_root_style,
    pin_color_for_status, pin_status_symbol,
};
#[cfg(any(feature = "blitz-native", feature = "web-dom"))]
pub use host_overlay::LensOverlayLayers;
#[cfg(feature = "hub-client")]
pub use hub_sync::{HubCommand, HubInboundEvent, HubSyncConfig, HubSyncWorker};
pub use inlay::{
    LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayGuard, LensInlayRegistry,
    ResolvedInlayTarget, use_lens_inlay_registry,
};
pub use source_location::{
    DX_COMPONENT_ATTR, DX_SOURCE_ATTR, LENS_COMPONENT_ATTR, LENS_SOURCE_ATTR, NodeSourceAttrs,
    build_source_location_from_chain, normalize_component_name, parse_source_location,
};
#[cfg(feature = "web-dom")]
pub use web::{reset_web_raf_tick_count, web_raf_tick_count};
#[cfg(all(feature = "web-dom", target_arch = "wasm32"))]
pub use web::{
    WebElementRegistry, WebHubSyncClient, WebLensHost, extract_web_target_descriptor,
    find_web_inlay_slot, hit_test_web_element, probe_web_target_descriptor,
};

pub mod prelude {
    pub use crate::controller::{
        LensController, PinView, PopoverPlacement, TargetResolution, compute_popover_position,
        current_time_ms, monotonic_now_ms,
    };
    #[cfg(any(feature = "blitz-native", feature = "web-dom"))]
    pub use crate::host::LensHost;
    pub use crate::host_overlay::{
        LENS_OVERLAY_ATTR, LENS_OVERLAY_ROOT_VALUE, LENS_OVERLAY_Z_INDEX, LensHostConfig,
    };
    #[cfg(feature = "hub-client")]
    pub use crate::hub_sync::{HubCommand, HubInboundEvent, HubSyncConfig, HubSyncWorker};
    pub use crate::inlay::{
        LENS_INLAY_SLOT_ATTR, LensInlayDelegate, LensInlayGuard, LensInlayRegistry,
        ResolvedInlayTarget, use_lens_inlay_registry,
    };
    pub use crate::source_location::{
        DX_COMPONENT_ATTR, DX_SOURCE_ATTR, LENS_COMPONENT_ATTR, LENS_SOURCE_ATTR, NodeSourceAttrs,
        build_source_location_from_chain, normalize_component_name, parse_source_location,
    };
    pub use lenscore::{
        Annotation, AnnotationIntent, AnnotationSeverity, AnnotationStatus, BorderRadii,
        LensError, LensEvent, LensEventEnvelope, MessageRole, Rect, SourceLocation, SurfaceKind,
        TargetDescriptor, ThreadMessage,
    };
}
