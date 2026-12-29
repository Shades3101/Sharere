//! Sharere core: LAN discovery, pairing and file transfer over iroh QUIC.
//! UI-agnostic — used by both the CLI and the Tauri desktop app.

pub mod bench;
mod direct;
pub mod events;
mod gate;
mod hashmemo;
pub mod hello;
pub mod identity;
pub mod invite;
pub mod netpath;
pub mod node;
pub mod pairing;
pub mod proto;
mod quarantine;
pub mod sanitize;
pub mod settings;
mod shared;
pub mod slow;
pub mod store;
pub mod transfer;
pub mod wire;

pub use events::{Direction, Event, TransferInfo};
pub use iroh::EndpointId;
pub use netpath::PathKind;
pub use node::{
    default_data_dir, default_device_name, default_download_dir, AcceptMode, Device, DeviceMap, Internet, Node,
    NodeConfig,
};
pub use settings::Settings;
pub use store::PairedDevice;
pub use transfer::TransferError;
