pub use lenscore;

pub mod discovery;
pub mod error;
pub mod mcp;
pub mod types;

#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "server")]
pub mod server;
#[cfg(feature = "server")]
pub mod store;

pub use discovery::{
    DEFAULT_HUB_PORT, ENV_HUB_DIR, HUB_DESCRIPTOR_FILE, HubDescriptor, STORE_FILE, discover_hub,
    resolve_hub_dir,
};
pub use error::HubError;
pub use types::*;

#[cfg(feature = "client")]
pub use client::HubClient;

#[cfg(feature = "server")]
pub use server::{HubConfig, HubServer};
#[cfg(feature = "server")]
pub use store::HubStore;
