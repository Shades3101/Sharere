//! How far each file of a transfer has been checked (hashed), kept in
//! memory so that resuming after a dropped connection doesn't re-read what
//! was already checked.
//!
//! A file's checksum covers the whole file, so a resumed transfer has to
//! hash the part already sent (sender) or received (receiver) again before
//! it can continue. For a big file on a busy computer that meant re-reading
//! gigabytes while nothing moved. Now both sides note their hasher every
//! [`EVERY`] bytes; a resume on the same running app starts from the latest
//! note at or before the resume point and reads only the rest.
//!
//! Only used while the file on disk is exactly as it was when the attempt
//! ended (same size and modification time); otherwise, and after a
//! restart, the whole part is read again as before.

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

use iroh::EndpointId;

use crate::proto::TransferId;

/// Note the hasher this often (bytes of the file).
pub const EVERY: u64 = 64 * 1024 * 1024;
/// Notes kept per file: the receiver may be up to a few flow-control
/// windows behind the sender, so the newest note can be past the resume
/// point.
const NOTES: usize = 4;
/// Forget notes this old (an abandoned transfer).
const MAX_AGE: Duration = Duration::from_secs(2 * 60 * 60);
/// At most this many files remembered.
const MAX_FILES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub peer: EndpointId,
    pub id: TransferId,
    pub index: u32,
    /// Our side: the source file (sending) or the partial file (receiving).
    pub sending: bool,
}

/// What a file looked like: if either changes, the notes don't apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { len: m.len(), modified: m.modified().ok() })
    }
}

/// Hasher states at points of one file: `(offset, hasher that has seen
/// bytes 0..offset)`, oldest first.
#[derive(Clone, Default)]
pub struct Notes(VecDeque<(u64, blake3::Hasher)>);

impl Notes {
    pub fn note(&mut self, offset: u64, hasher: &blake3::Hasher) {
        if self.0.back().is_some_and(|(o, _)| *o >= offset) {
            return;
        }
        if self.0.len() == NOTES {
            self.0.pop_front();
        }
        self.0.push_back((offset, hasher.clone()));
    }
    fn latest_upto(self, upto: u64) -> Option<(u64, blake3::Hasher)> {
        self.0.into_iter().rev().find(|(o, _)| *o <= upto)
    }
}

struct Entry {
    notes: Notes,
    stamp: Stamp,
    saved: Instant,
}

#[derive(Default)]
pub struct HashMemo {
    files: Mutex<HashMap<Key, Entry>>,
    /// Bytes read again to rebuild checksums (for tests and the log).
    reread: AtomicU64,
}

impl HashMemo {
    /// Keeps `notes` for a file whose attempt ended, the file now being as
    /// `stamp` says.
    pub fn save(&self, key: Key, notes: Notes, stamp: Option<Stamp>) {
        let Some(stamp) = stamp else { return };
        if notes.0.is_empty() {
            return;
        }
        let mut files = self.files.lock().unwrap();
        files.retain(|_, e| e.saved.elapsed() < MAX_AGE);
        if files.len() >= MAX_FILES && !files.contains_key(&key) {
            if let Some(oldest) = files.iter().min_by_key(|(_, e)| e.saved).map(|(k, _)| *k) {
                files.remove(&oldest);
            }
        }
        files.insert(key, Entry { notes, stamp, saved: Instant::now() });
    }

    /// A hasher that has seen bytes `0..offset` of the file, for the
    /// largest noted `offset <= upto`, if the file is unchanged (`now`).
    /// Each note is used once.
    pub fn resume(&self, key: Key, upto: u64, now: Option<Stamp>) -> Option<(u64, blake3::Hasher)> {
        let e = self.files.lock().unwrap().remove(&key)?;
        if Some(e.stamp) != now || e.saved.elapsed() >= MAX_AGE {
            return None;
        }
        e.notes.latest_upto(upto)
    }

    /// Drops everything about a transfer (finished or cancelled).
    pub fn forget(&self, peer: EndpointId, id: &TransferId) {
        self.files.lock().unwrap().retain(|k, _| !(k.peer == peer && &k.id == id));
    }

    pub fn note_reread(&self, bytes: u64) {
        self.reread.fetch_add(bytes, Ordering::Relaxed);
    }
    pub fn reread(&self) -> u64 {
        self.reread.load(Ordering::Relaxed)
    }
}

/// Saves a file's notes when its attempt ends, however it ends (the notes
/// of a transfer that completes are dropped by [`HashMemo::forget`]; those
/// of a file that was deleted aren't kept, having no [`Stamp`]).
pub struct SaveOnExit<'a> {
    memo: &'a HashMemo,
    key: Key,
    path: &'a Path,
    pub notes: Notes,
}

impl<'a> SaveOnExit<'a> {
    pub fn new(memo: &'a HashMemo, key: Key, path: &'a Path) -> Self {
        Self { memo, key, path, notes: Notes::default() }
    }
}

impl Drop for SaveOnExit<'_> {
    fn drop(&mut self) {
        self.memo.save(self.key, std::mem::take(&mut self.notes), Stamp::of(self.path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(index: u32) -> Key {
        Key { peer: iroh::SecretKey::from_bytes(&[7; 32]).public(), id: [1; 16], index, sending: false }
    }

    fn hashed(bytes: &[u8]) -> blake3::Hasher {
        let mut h = blake3::Hasher::new();
        h.update(bytes);
        h
    }

    #[test]
    fn resumes_from_the_latest_note_before_the_point() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("0.part");
        let data = vec![5u8; 1000];
        std::fs::write(&path, &data).unwrap();
        let memo = HashMemo::default();
        let mut notes = Notes::default();
        for o in [0, 300, 600, 900] {
            notes.note(o, &hashed(&data[..o as usize]));
        }
        memo.save(key(0), notes.clone(), Stamp::of(&path));
        // The receiver kept 700 bytes: start from the note at 600.
        let (o, h) = memo.resume(key(0), 700, Stamp::of(&path)).unwrap();
        assert_eq!(o, 600);
        assert_eq!(h.finalize(), hashed(&data[..600]).finalize());
        assert!(memo.resume(key(0), 700, Stamp::of(&path)).is_none(), "used once");

        // A changed file isn't trusted.
        memo.save(key(1), notes.clone(), Stamp::of(&path));
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, vec![6u8; 1000]).unwrap();
        assert!(memo.resume(key(1), 700, Stamp::of(&path)).is_none());

        // Nothing at or before the point (the receiver lost its data).
        memo.save(key(2), notes, Stamp::of(&path));
        let mut only_late = Notes::default();
        only_late.note(900, &hashed(&data[..900]));
        memo.save(key(3), only_late, Stamp::of(&path));
        assert!(memo.resume(key(3), 100, Stamp::of(&path)).is_none());

        // Finished transfers are forgotten.
        memo.forget(key(2).peer, &[1; 16]);
        assert!(memo.resume(key(2), 700, Stamp::of(&path)).is_none());
    }

    #[test]
    fn notes_keep_the_last_few_and_only_move_forward() {
        let mut n = Notes::default();
        for o in [0, 10, 20, 20, 15, 30, 40, 50] {
            n.note(o, &blake3::Hasher::new());
        }
        assert_eq!(n.0.iter().map(|(o, _)| *o).collect::<Vec<_>>(), [20, 30, 40, 50]);
    }
}
