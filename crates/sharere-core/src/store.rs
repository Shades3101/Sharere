//! Persistent list of paired ("my") devices: `devices.json` in the data dir.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::{Context, Result};
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::warn;

/// Addresses kept per paired device.
const MAX_ADDRS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub id: EndpointId,
    pub name: String,
    pub os: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// Last direct addresses seen, used when mDNS is blocked.
    #[serde(default)]
    pub last_addrs: Vec<SocketAddr>,
}

pub struct Store {
    path: PathBuf,
    lock: Mutex<()>,
    tx: watch::Sender<Vec<PairedDevice>>,
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("devices.json");
        let devices: Vec<PairedDevice> = match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(d) => d,
                Err(e) => {
                    // Keep the unreadable file for inspection rather than losing it.
                    let backup = path.with_extension("json.corrupt");
                    warn!("devices.json is unreadable ({e}); moved to {}", backup.display());
                    let _ = std::fs::rename(&path, &backup);
                    Vec::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let (tx, _) = watch::channel(devices);
        Ok(Self { path, lock: Mutex::new(()), tx })
    }

    pub fn list(&self) -> Vec<PairedDevice> {
        self.tx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<PairedDevice>> {
        self.tx.subscribe()
    }

    pub fn get(&self, id: &EndpointId) -> Option<PairedDevice> {
        self.tx.borrow().iter().find(|d| d.id == *id).cloned()
    }

    pub fn is_paired(&self, id: &EndpointId) -> bool {
        self.tx.borrow().iter().any(|d| d.id == *id)
    }

    /// Adds or replaces a device.
    pub fn upsert(&self, dev: PairedDevice) -> Result<()> {
        self.modify(|list| {
            list.retain(|d| d.id != dev.id);
            list.push(dev);
            true
        })
    }

    pub fn remove(&self, id: &EndpointId) -> Result<bool> {
        let mut removed = false;
        self.modify(|list| {
            let before = list.len();
            list.retain(|d| d.id != *id);
            removed = list.len() != before;
            removed
        })?;
        Ok(removed)
    }

    /// Records fresh addresses/name for a paired device (no-op if unchanged
    /// or not paired).
    pub fn seen(&self, id: &EndpointId, name: Option<&str>, addrs: &[SocketAddr]) -> Result<()> {
        self.modify(|list| {
            let Some(d) = list.iter_mut().find(|d| d.id == *id) else { return false };
            let mut changed = false;
            // Newest first, older ones kept (a few): a laptop met at home
            // and on its own hotspot is found again at either.
            if !addrs.is_empty() {
                let mut merged = addrs.to_vec();
                merged.extend(d.last_addrs.iter().copied().filter(|a| !addrs.contains(a)));
                merged.truncate(MAX_ADDRS);
                if d.last_addrs != merged {
                    d.last_addrs = merged;
                    changed = true;
                }
            }
            if let Some(n) = name {
                if d.name != n {
                    d.name = n.to_string();
                    changed = true;
                }
            }
            changed
        })
    }

    fn modify(&self, f: impl FnOnce(&mut Vec<PairedDevice>) -> bool) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        // Start from what's on disk, so a change made by another process
        // (e.g. the command-line tool) is never overwritten.
        let mut list = match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| self.list()),
            Err(_) => self.list(),
        };
        if !f(&mut list) {
            if list != *self.tx.borrow() {
                self.tx.send_replace(list);
            }
            return Ok(());
        }
        list.sort_by_key(|a| a.name.to_lowercase());
        write_atomic(&self.path, &serde_json::to_vec_pretty(&list)?)?;
        self.tx.send_replace(list);
        Ok(())
    }
}

/// Writes a file so that after a crash it holds either the old or the new
/// contents, never a truncated mix.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("saving {}", path.display()))?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(seed: u8, name: &str) -> PairedDevice {
        PairedDevice {
            id: iroh::SecretKey::from_bytes(&[seed; 32]).public(),
            name: name.into(),
            os: "linux".into(),
            paired_at: 1,
            last_addrs: vec![],
        }
    }

    #[test]
    fn persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.upsert(dev(1, "b")).unwrap();
        s.upsert(dev(2, "a")).unwrap();
        s.seen(&dev(1, "").id, Some("renamed"), &["10.0.0.2:5000".parse().unwrap()]).unwrap();
        let s2 = Store::open(dir.path()).unwrap();
        let list = s2.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "a");
        assert_eq!(list[1].name, "renamed");
        assert_eq!(list[1].last_addrs.len(), 1);
        // A new address goes first; the old one is kept.
        s2.seen(&dev(1, "").id, None, &["192.168.137.1:5000".parse().unwrap()]).unwrap();
        let addrs = s2.list().into_iter().find(|d| d.name == "renamed").unwrap().last_addrs;
        assert_eq!(addrs, ["192.168.137.1:5000".parse().unwrap(), "10.0.0.2:5000".parse().unwrap()]);
        assert!(s2.remove(&dev(2, "").id).unwrap());
        assert_eq!(Store::open(dir.path()).unwrap().list().len(), 1);
    }

    #[test]
    fn corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("devices.json"), b"{not json").unwrap();
        let s = Store::open(dir.path()).unwrap();
        assert!(s.list().is_empty());
        assert!(dir.path().join("devices.json.corrupt").exists());
    }
}
