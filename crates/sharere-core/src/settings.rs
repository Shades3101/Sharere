//! User settings, stored as `settings.json` in the data directory.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::{
    hello::clean_name,
    node::{default_device_name, default_download_dir, AcceptMode, Internet, NodeConfig},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name other devices see.
    pub device_name: String,
    /// Where received files go.
    pub download_dir: PathBuf,
    /// Ask before accepting files from every paired device, even ones set
    /// to be accepted without asking (`PairedDevice::auto_accept`).
    pub ask_before_receiving: bool,
    /// Be visible to other Sharere devices on this network.
    pub visible: bool,
    /// The user has seen and kept (or changed) the device name. False on a
    /// new install and in settings saved by 0.1.0, which then ask once.
    pub name_confirmed: bool,
    /// Send over the internet: reach paired devices on other networks
    /// through n0's public relays, and publish this device's relay under its
    /// device ID so they can find it. Off: this network only. Settings saved
    /// before this existed get the default (on).
    pub internet: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: default_device_name(),
            download_dir: default_download_dir(),
            ask_before_receiving: false,
            visible: true,
            name_confirmed: false,
            internet: true,
        }
    }
}

const FILE: &str = "settings.json";

impl Settings {
    /// Loads settings; missing or unreadable files give defaults.
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read(data_dir.join(FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(Settings::normalized)
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;
        crate::store::write_atomic(&data_dir.join(FILE), &serde_json::to_vec_pretty(self)?)
    }

    /// Checks user-entered values.
    pub fn validate(&self) -> Result<()> {
        if self.device_name.trim().is_empty() {
            bail!("the device name can't be empty");
        }
        if !self.download_dir.is_absolute() {
            bail!("the download folder must be a full path");
        }
        Ok(())
    }

    fn normalized(mut self) -> Self {
        self.device_name = clean_name(&self.device_name);
        if !self.download_dir.is_absolute() {
            self.download_dir = default_download_dir();
        }
        self
    }

    pub fn to_config(&self, data_dir: PathBuf) -> NodeConfig {
        let mut c = NodeConfig::new(data_dir);
        c.device_name = clean_name(&self.device_name);
        c.download_dir = self.download_dir.clone();
        c.accept_mode = if self.ask_before_receiving { AcceptMode::Ask } else { AcceptMode::Auto };
        c.advertise = self.visible;
        c.internet = if self.internet { Internet::Public } else { Internet::Off };
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings written by 0.1.0 load unchanged, and the name is asked once.
    #[test]
    fn settings_from_0_1_0_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let dl = dir.path().join("Received");
        let old = format!(
            r#"{{"device_name":"Work PC","download_dir":{:?},"ask_before_receiving":true,"visible":false}}"#,
            dl.to_string_lossy()
        );
        std::fs::write(dir.path().join(FILE), old).unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s.device_name, "Work PC");
        assert_eq!(s.download_dir, dl);
        assert!(s.ask_before_receiving && !s.visible);
        assert!(!s.name_confirmed);
        assert!(s.internet, "older settings get the default: on");

        let confirmed = Settings { name_confirmed: true, ..s };
        confirmed.save(dir.path()).unwrap();
        assert!(Settings::load(dir.path()).name_confirmed);
    }

    #[test]
    fn roundtrip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()), Settings::default());
        let s = Settings { device_name: "Work laptop".into(), ask_before_receiving: true, ..Default::default() };
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()), s);
        std::fs::write(dir.path().join(FILE), br#"{"device_name":"x\u0007y"}"#).unwrap();
        let l = Settings::load(dir.path());
        assert_eq!(l.device_name, "xy");
        assert!(l.visible, "missing fields fall back to defaults");
    }

    /// The setting maps to the node's mode, survives a save, and an older
    /// reader (which ignores unknown fields) still loads the file.
    #[test]
    fn internet_setting() {
        let dir = tempfile::tempdir().unwrap();
        let off = Settings { internet: false, ..Default::default() };
        assert!(!off.to_config(dir.path().into()).internet.is_on());
        assert!(matches!(Settings::default().to_config(dir.path().into()).internet, Internet::Public));
        off.save(dir.path()).unwrap();
        assert!(!Settings::load(dir.path()).internet);
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Older {
            device_name: String,
            visible: bool,
        }
        let raw = std::fs::read(dir.path().join(FILE)).unwrap();
        assert!(serde_json::from_slice::<Older>(&raw).is_ok());
    }
}
