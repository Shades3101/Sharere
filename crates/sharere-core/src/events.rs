//! Events the node emits for the UI (CLI or desktop app).

use std::path::PathBuf;

use iroh::EndpointId;
use serde::Serialize;

pub use crate::proto::SlowReason;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferInfo {
    /// Hex transfer id.
    pub id: String,
    pub direction: Direction,
    pub peer: EndpointId,
    pub peer_name: String,
    pub files: u64,
    pub folders: u64,
    pub total_bytes: u64,
    /// Top-level item names (first few), for display.
    pub names: Vec<String>,
    pub has_text: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// An incoming offer is waiting for [`crate::Node::respond`].
    Incoming {
        transfer: TransferInfo,
    },
    Started {
        transfer: TransferInfo,
    },
    Progress {
        id: String,
        done: u64,
        total: u64,
    },
    Completed {
        id: String,
        saved_to: Vec<PathBuf>,
    },
    TextReceived {
        id: String,
        from: EndpointId,
        from_name: String,
        text: String,
    },
    Declined {
        id: String,
        reason: String,
    },
    Cancelled {
        id: String,
    },
    Failed {
        id: String,
        error: String,
    },
    /// Sending side: the connection dropped and the send is reconnecting to
    /// resume (it keeps trying for a while; then `Failed`).
    Reconnecting {
        id: String,
    },
    /// Why the transfer is slow: `here` as this device sees its own side,
    /// `there` as the other device reported it (sending side only). Both
    /// `None`: not slow any more. Sent when it changes.
    Slow {
        id: String,
        here: Option<SlowReason>,
        there: Option<SlowReason>,
    },
    /// How the transfer's connection goes: same network, direct over the
    /// internet, or through a relay (slower). Sent at the start of each
    /// attempt and when it changes.
    Path {
        id: String,
        path: crate::netpath::PathKind,
    },
    /// Receiving side: the connection dropped mid-transfer. What arrived is
    /// kept, and the transfer resumes (with a new `Started`) if the sender
    /// reconnects.
    Interrupted {
        id: String,
        reason: String,
    },
    /// Show this code and ask the user to confirm via
    /// [`crate::Node::confirm_pair`].
    PairCode {
        pair_id: String,
        peer: EndpointId,
        peer_name: String,
        code: String,
        /// Pairing by invite: the people compare the code from a distance.
        remote: bool,
    },
    PairFinished {
        pair_id: String,
        peer: EndpointId,
        success: bool,
        error: Option<String>,
    },
    /// The list of paired devices changed.
    PairedChanged,
    /// Someone used this device's invite: pairing with them starts now
    /// ([`Event::PairCode`] follows).
    InviteUsed {
        peer: EndpointId,
    },
}
