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
    #[serde(deserialize_with = "bounded::deserialize")]
    pub entries: Vec<Entry>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// One offset per entry: bytes the receiver already has (0 for dirs).
    Accept {
        #[serde(deserialize_with = "bounded::deserialize")]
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

/// Decodes a list but refuses it as soon as its length says it has more
/// than [`MAX_ENTRIES`] items, before any memory is set aside for them. A
/// 16 MiB message of tiny items would otherwise cost hundreds of MB to
/// decode before the offer could be checked.
mod bounded {
    use std::{fmt, marker::PhantomData};

    use serde::{
        de::{Error, SeqAccess, Visitor},
        Deserialize, Deserializer,
    };

    use super::MAX_ENTRIES;

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
        struct Bounded<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Bounded<T> {
            type Value = Vec<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a list of at most {MAX_ENTRIES} items")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
                let announced = seq.size_hint().unwrap_or(0);
                if announced > MAX_ENTRIES {
                    return Err(A::Error::custom(format!("too many items ({announced})")));
                }
                let mut out = Vec::with_capacity(announced.min(4096));
                while let Some(item) = seq.next_element()? {
                    if out.len() == MAX_ENTRIES {
                        return Err(A::Error::custom("too many items"));
                    }
                    out.push(item);
                }
                Ok(out)
            }
        }
        d.deserialize_seq(Bounded(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(n: u32) -> Vec<u8> {
        postcard::to_allocvec(&n).unwrap()
    }

    /// Regression (first review, unverified list): a paired device could
    /// make the receiver decode millions of tiny entries before the count
    /// was checked.
    #[test]
    fn oversized_lists_are_refused_while_decoding() {
        // An offer that announces 4 million entries and sends none.
        let mut offer = vec![0u8; 16]; // transfer id
        offer.push(0); // empty sender name
        offer.extend(varint(4_000_000));
        let err = postcard::from_bytes::<Offer>(&offer).unwrap_err();
        assert!(err.to_string().len() < 200, "{err}");
        // The same for the receiver's answer.
        let mut reply = varint(0); // Reply::Accept
        reply.extend(varint(4_000_000));
        assert!(postcard::from_bytes::<Reply>(&reply).is_err());

        // The limit itself is still fine, one more is not.
        let dir = Entry { path: "a".into(), kind: EntryKind::Dir, mtime: None, executable: false };
        let mut o =
            Offer { transfer_id: [1; 16], sender_name: "x".into(), entries: vec![dir; MAX_ENTRIES], text: None };
        let ok = postcard::to_allocvec(&o).unwrap();
        assert_eq!(postcard::from_bytes::<Offer>(&ok).unwrap().entries.len(), MAX_ENTRIES);
        o.entries.push(o.entries[0].clone());
        assert!(postcard::from_bytes::<Offer>(&postcard::to_allocvec(&o).unwrap()).is_err());
        let r = Reply::Accept { offsets: vec![7; 3] };
        assert_eq!(postcard::from_bytes::<Reply>(&postcard::to_allocvec(&r).unwrap()).unwrap(), r);
    }
}
