//! Sharere core: LAN discovery, pairing and file transfer over iroh QUIC.
//! UI-agnostic — used by both the CLI and the Tauri desktop app.

pub mod bench;
pub mod hello;
pub mod identity;
pub mod node;
pub mod wire;

pub use iroh::EndpointId;
pub use node::{default_data_dir, default_device_name, Device, DeviceMap, Node, NodeConfig};
