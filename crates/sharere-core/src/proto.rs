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
//!
//! While files flow, R may send [`Outcome::Hint`] frames (why the transfer
//! is slow on its side) if S listed [`features::HINTS`] in its offer.
//!
//! Compatibility: newer fields go at the end of a message. Older readers
//! ignore bytes they don't expect (postcard stops reading after the fields
//! it knows); newer readers accept the older, shorter layout
//! ([`Offer::decode`]). New [`Outcome`] variants are only ever sent to a
//! sender that announced the matching feature.

use anyhow::Result;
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

/// Optional abilities a sender announces in [`Offer::features`].
pub mod features {
    /// The sender reads [`super::Outcome::Hint`] frames during the transfer.
    pub const HINTS: u32 = 1;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub transfer_id: TransferId,
    pub sender_name: String,
    #[serde(deserialize_with = "bounded::deserialize")]
    pub entries: Vec<Entry>,
    pub text: Option<String>,
    /// [`features`] bits. Added in 0.3.0: older senders don't send it
    /// (read as 0) and older receivers ignore it.
    pub features: u32,
}

/// An offer as Sharere 0.1 and 0.2 send it.
#[derive(Deserialize)]
struct OfferV1 {
    transfer_id: TransferId,
    sender_name: String,
    #[serde(deserialize_with = "bounded::deserialize")]
    entries: Vec<Entry>,
    text: Option<String>,
}

impl Offer {
    /// Reads an offer in the current layout or the older, shorter one.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(o) = postcard::from_bytes::<Offer>(bytes) {
            return Ok(o);
        }
        let v1: OfferV1 = postcard::from_bytes(bytes)?;
        Ok(Self {
            transfer_id: v1.transfer_id,
            sender_name: v1.sender_name,
            entries: v1.entries,
            text: v1.text,
            features: 0,
        })
    }
}

/// Why a transfer is slow, as one device sees its own side (see
/// [`crate::slow`]). New reasons need a new [`features`] bit: an older
/// sender couldn't read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlowReason {
    /// Other apps on the device are using its network link heavily
    /// (their traffic, both directions, in KB/s).
    OtherTraffic { kb_per_s: u32 },
    /// The device's Wi-Fi link is slow: weak signal, or far from the router
    /// (link speed in Mbit/s).
    WeakWifi { link_mbps: u32 },
    /// Data takes long to get through: queues on the network are full
    /// (round-trip time in ms).
    Congested { delay_ms: u32 },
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
    Failed {
        reason: String,
    },
    /// Not an outcome: sent during the transfer, when the receiver's view
    /// of why it is slow changes (`None`: no longer slow). Only sent if the
    /// offer listed [`features::HINTS`]; followed later by `Ok` or `Failed`.
    Hint(Option<SlowReason>),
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
        let mut o = Offer {
            transfer_id: [1; 16],
            sender_name: "x".into(),
            entries: vec![dir; MAX_ENTRIES],
            text: None,
            features: 0,
        };
        let ok = postcard::to_allocvec(&o).unwrap();
        assert_eq!(postcard::from_bytes::<Offer>(&ok).unwrap().entries.len(), MAX_ENTRIES);
        o.entries.push(o.entries[0].clone());
        assert!(postcard::from_bytes::<Offer>(&postcard::to_allocvec(&o).unwrap()).is_err());
        let r = Reply::Accept { offsets: vec![7; 3] };
        assert_eq!(postcard::from_bytes::<Reply>(&postcard::to_allocvec(&r).unwrap()).unwrap(), r);
    }

    /// The offer as 0.1/0.2 write and read it.
    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct OldOffer {
        transfer_id: TransferId,
        sender_name: String,
        entries: Vec<Entry>,
        text: Option<String>,
    }

    #[test]
    fn offers_work_with_older_versions() {
        let file = Entry { path: "a.txt".into(), kind: EntryKind::File { size: 5 }, mtime: Some(1), executable: false };
        let new = Offer {
            transfer_id: [3; 16],
            sender_name: "Mac".into(),
            entries: vec![file.clone()],
            text: Some("hi".into()),
            features: features::HINTS,
        };
        // An older receiver reads a new offer and ignores the features.
        let seen_by_old: OldOffer = postcard::from_bytes(&postcard::to_allocvec(&new).unwrap()).unwrap();
        assert_eq!(seen_by_old.entries, vec![file.clone()]);
        assert_eq!(seen_by_old.text.as_deref(), Some("hi"));
        // A new receiver reads an older sender's offer: no features.
        let old = OldOffer { transfer_id: [3; 16], sender_name: "PC".into(), entries: vec![file], text: None };
        let o = Offer::decode(&postcard::to_allocvec(&old).unwrap()).unwrap();
        assert_eq!((o.sender_name.as_str(), o.features, o.entries.len()), ("PC", 0, 1));
        // And its own layout as is.
        assert_eq!(Offer::decode(&postcard::to_allocvec(&new).unwrap()).unwrap(), new);
        // Garbage is still refused.
        assert!(Offer::decode(&[1, 2, 3]).is_err());
    }

    #[test]
    fn hints_dont_change_the_older_outcomes() {
        // 0.1/0.2 senders read Ok and Failed by position; Hint comes after.
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        enum OldOutcome {
            Ok,
            Failed { reason: String },
        }
        for (new, old) in [
            (Outcome::Ok, OldOutcome::Ok),
            (Outcome::Failed { reason: "disk full".into() }, OldOutcome::Failed { reason: "disk full".into() }),
        ] {
            assert_eq!(postcard::from_bytes::<OldOutcome>(&postcard::to_allocvec(&new).unwrap()).unwrap(), old);
        }
        for h in [
            None,
            Some(SlowReason::WeakWifi { link_mbps: 54 }),
            Some(SlowReason::OtherTraffic { kb_per_s: 1300 }),
            Some(SlowReason::Congested { delay_ms: 650 }),
        ] {
            let bytes = postcard::to_allocvec(&Outcome::Hint(h)).unwrap();
            assert_eq!(postcard::from_bytes::<Outcome>(&bytes).unwrap(), Outcome::Hint(h));
        }
    }
}
