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
    /// Accept files from this device without asking. Missing in files
    /// written by older versions means yes, so older pairings work as
    /// before, unless `ask_first.json` lists the device (see `parse`).
    /// Only the local user changes it; nothing the device sends can.
    #[serde(default = "yes")]
    pub auto_accept: bool,
}

fn yes() -> bool {
    true
}

/// Devices set to ask first are also listed in `ask_first.json`. Older
/// versions don't know that file, so it survives when they rewrite
/// devices.json and drop the `auto_accept` field. Without it, those devices
/// would quietly go back to accepting files without asking.
const ASK_FIRST: &str = "ask_first.json";

/// Reads devices.json. A device with no `auto_accept` field asks first if
/// `ask_first` lists it, and accepts without asking otherwise.
fn parse(bytes: &[u8], ask_first: &[EndpointId]) -> serde_json::Result<Vec<PairedDevice>> {
    let mut raw: Vec<serde_json::Value> = serde_json::from_slice(bytes)?;
    for v in &mut raw {
        let Some(obj) = v.as_object_mut() else { continue };
        if obj.contains_key("auto_accept") {
            continue;
        }
        let listed = obj
            .get("id")
            .and_then(|id| serde_json::from_value::<EndpointId>(id.clone()).ok())
            .is_some_and(|id| ask_first.contains(&id));
        obj.insert("auto_accept".into(), (!listed).into());
    }
    raw.into_iter().map(serde_json::from_value).collect()
}

pub struct Store {
    path: PathBuf,
    ask_first_path: PathBuf,
    lock: Mutex<()>,
    tx: watch::Sender<Vec<PairedDevice>>,
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("devices.json");
        let ask_first_path = data_dir.join(ASK_FIRST);
        let ask_first = read_ask_first(&ask_first_path);
        let devices: Vec<PairedDevice> = match std::fs::read(&path) {
            Ok(b) => match parse(&b, &ask_first) {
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
        Ok(Self { path, ask_first_path, lock: Mutex::new(()), tx })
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

    /// Sets whether files from a paired device are accepted without
    /// asking. Returns false if the device isn't paired.
    pub fn set_auto_accept(&self, id: &EndpointId, auto_accept: bool) -> Result<bool> {
        let mut found = false;
        self.modify(|list| {
            let Some(d) = list.iter_mut().find(|d| d.id == *id) else { return false };
            found = true;
            let changed = d.auto_accept != auto_accept;
            d.auto_accept = auto_accept;
            changed
        })?;
        Ok(found)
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
            Ok(b) => parse(&b, &read_ask_first(&self.ask_first_path)).unwrap_or_else(|_| self.list()),
            Err(_) => self.list(),
        };
        if !f(&mut list) {
            if list != *self.tx.borrow() {
                self.tx.send_replace(list);
            }
            return Ok(());
        }
        list.sort_by_key(|a| a.name.to_lowercase());
        // Written first: if saving devices.json then fails, the list only
        // makes a device ask when it didn't need to, never the other way.
        let ask_first: Vec<EndpointId> = list.iter().filter(|d| !d.auto_accept).map(|d| d.id).collect();
        write_atomic(&self.ask_first_path, &serde_json::to_vec_pretty(&ask_first)?)?;
        write_atomic(&self.path, &serde_json::to_vec_pretty(&list)?)?;
        self.tx.send_replace(list);
        Ok(())
    }
}

fn read_ask_first(path: &Path) -> Vec<EndpointId> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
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
            auto_accept: false,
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
    fn old_files_accept_without_asking() {
        // A devices.json from before the auto_accept field.
        let dir = tempfile::tempdir().unwrap();
        let id = dev(1, "").id;
        let old = format!(r#"[{{"id":"{id}","name":"old","os":"linux","paired_at":1,"last_addrs":[]}}]"#);
        std::fs::write(dir.path().join("devices.json"), old).unwrap();
        let s = Store::open(dir.path()).unwrap();
        assert!(s.get(&id).unwrap().auto_accept);
    }

    #[test]
    fn older_versions_can_read_new_files() {
        // The struct as older versions define it (no auto_accept field).
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Old {
            id: EndpointId,
            name: String,
            os: String,
            paired_at: u64,
            #[serde(default)]
            last_addrs: Vec<SocketAddr>,
        }
        let json = serde_json::to_vec(&vec![dev(1, "a")]).unwrap();
        assert!(String::from_utf8_lossy(&json).contains("auto_accept"));
        let old: Vec<Old> = serde_json::from_slice(&json).unwrap();
        assert_eq!(old[0].name, "a");
    }

    #[test]
    fn ask_first_survives_an_older_version_rewriting_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let (asks, trusted) = (dev(1, "a"), dev(2, "b"));
        s.upsert(asks.clone()).unwrap();
        s.upsert(PairedDevice { auto_accept: true, ..trusted.clone() }).unwrap();
        // An older version rewrites devices.json without the field.
        let path = dir.path().join("devices.json");
        let mut raw: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for v in &mut raw {
            v.as_object_mut().unwrap().remove("auto_accept");
        }
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let s = Store::open(dir.path()).unwrap();
        assert!(!s.get(&asks.id).unwrap().auto_accept, "still asks");
        assert!(s.get(&trusted.id).unwrap().auto_accept);
        // Changes made after that keep working.
        s.seen(&trusted.id, Some("c"), &[]).unwrap();
        assert!(!s.get(&asks.id).unwrap().auto_accept);
        assert!(s.set_auto_accept(&asks.id, true).unwrap());
        assert!(Store::open(dir.path()).unwrap().get(&asks.id).unwrap().auto_accept);
    }

    #[test]
    fn auto_accept_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let d = dev(1, "a");
        s.upsert(d.clone()).unwrap();
        assert!(!s.get(&d.id).unwrap().auto_accept);
        assert!(s.set_auto_accept(&d.id, true).unwrap());
        assert!(Store::open(dir.path()).unwrap().get(&d.id).unwrap().auto_accept);
        assert!(s.set_auto_accept(&d.id, false).unwrap());
        assert!(!Store::open(dir.path()).unwrap().get(&d.id).unwrap().auto_accept);
        assert!(!s.set_auto_accept(&dev(9, "").id, true).unwrap(), "not paired");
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
