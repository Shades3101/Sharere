//! `sharere/send/1` wire messages.
//!
//! Flow (sender = S, receiver = R), one QUIC connection per transfer:
//! 1. S opens a bi stream (control) and sends [`Offer`].
//! 2. R replies [`Reply::Accept`] with per-entry resume offsets, or
//!    [`Reply::Decline`].
//!    If R already finished this exact transfer (S retried after losing
//!    the final message) it replies [`Reply::Completed`] instead.
//! 3. S opens up to N uni streams. Each carries a sequence of files:
//!    a [`FileHeader`] frame, exactly `len` raw bytes, then the 32-byte
//!    blake3 hash of the *whole* file. Every file appears exactly once.
//! 4. S sends [`Done`] on the control stream once all streams are finished.
//! 5. R moves the verified files into place and replies [`Outcome`].

use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] = b"sharere/send/1";

/// Max size of an inline text/clipboard payload.
pub const MAX_TEXT: usize = 64 * 1024;
/// Max entries in one offer (the encoded offer must also fit in a frame).
pub const MAX_ENTRIES: usize = 500_000;
/// Latest plausible modification time we accept (year 9999), in seconds.
pub const MAX_MTIME: i64 = 253_402_300_799;
/// Parallel data streams per transfer.
pub const DATA_STREAMS: usize = 4;

/// QUIC application close codes.
pub mod close {
    pub const OK: u32 = 0;
    pub const CANCELLED: u32 = 1;
    pub const ERROR: u32 = 2;
    pub const NOT_PAIRED: u32 = 3;
}

pub type TransferId = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Dir,
    File { size: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// '/'-separated relative path, e.g. `Photos/img.jpg`.
    pub path: String,
    pub kind: EntryKind,
    /// Modification time, seconds since the Unix epoch.
    pub mtime: Option<i64>,
    /// Unix executable bit.
    pub executable: bool,
}

impl Entry {
    pub fn size(&self) -> u64 {
        match self.kind {
            EntryKind::File { size } => size,
            EntryKind::Dir => 0,
        }
    }
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Dir)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub transfer_id: TransferId,
    pub sender_name: String,
    pub entries: Vec<Entry>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// One offset per entry: bytes the receiver already has (0 for dirs).
    Accept {
        offsets: Vec<u64>,
    },
    Decline {
        reason: String,
    },
    /// This transfer was already received in full; nothing to send.
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHeader {
    pub index: u32,
    pub offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    /// Number of files sent (a sanity check).
    pub files: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Ok,
    Failed { reason: String },
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
