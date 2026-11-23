//! Long-term pairing credentials, keyed by the device id discovery handed out.
//!
//! A receiver that asks for a code stores the identity pair-setup gave us, and
//! from then on it wants pair-verify against that identity — not a code, and not
//! the ephemeral key the legacy exchange uses. Losing this file is not a
//! disaster (the user pairs again), but losing it silently is: that is why a
//! corrupt file is reported rather than replaced with an empty one.
//!
//! `ltsk` is a private key. It lives in the per-user application config
//! directory, never in the repository and never in a log line.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::airplay::pair_setup::Credentials;

const FILE_NAME: &str = "pairings.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPairing {
    /// The name the receiver advertised, for the "已配对" row in the UI.
    pub name: String,
    pub credentials: Credentials,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    pairs: BTreeMap<String, StoredPairing>,
}

#[derive(Debug, Clone)]
pub struct PairStore {
    path: PathBuf,
}

impl PairStore {
    /// `dir` is the application config directory; this module does not know how
    /// Tauri resolves it.
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<File> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("Parsing {}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(error) => Err(error).with_context(|| format!("Reading {}", self.path.display())),
        }
    }

    fn write(&self, file: &File) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Creating {}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(file).context("Serializing pairings")?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, &text).with_context(|| format!("Writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("Replacing {}", self.path.display()))?;
        Ok(())
    }

    pub fn get(&self, device_id: &str) -> Result<Option<Credentials>> {
        Ok(self
            .read()?
            .pairs
            .get(device_id)
            .map(|pairing| pairing.credentials.clone()))
    }

    pub fn stored(&self, device_id: &str) -> Result<Option<StoredPairing>> {
        Ok(self.read()?.pairs.get(device_id).cloned())
    }

    pub fn put(&self, device_id: &str, name: &str, credentials: &Credentials) -> Result<()> {
        let mut file = self.read()?;
        file.pairs.insert(
            device_id.to_string(),
            StoredPairing {
                name: name.to_string(),
                credentials: credentials.clone(),
            },
        );
        self.write(&file)
    }

    /// Removes the pairing. A receiver keeps its half until the user removes
    /// this machine there, so forgetting locally is only half a reset.
    pub fn forget(&self, device_id: &str) -> Result<()> {
        let mut file = self.read()?;
        if file.pairs.remove(device_id).is_some() {
            self.write(&file)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> Credentials {
        Credentials {
            ltsk: [0x11; 32],
            ltpk: [0x22; 32],
            atv_id: b"receiver-id".to_vec(),
            client_id: b"client-id".to_vec(),
            password: None,
        }
    }

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aerosend-pair-store-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_pairing_survives_a_restart() {
        let dir = tempdir("roundtrip");
        let store = PairStore::new(&dir);
        assert!(store.get("mac:7000:airplay").unwrap().is_none());

        store
            .put("mac:7000:airplay", "iMac", &credentials())
            .unwrap();
        // A new store over the same directory is what the next app run builds.
        let reopened = PairStore::new(&dir);
        let read = reopened.get("mac:7000:airplay").unwrap().expect("stored");
        assert_eq!(read, credentials());
        assert_eq!(reopened.stored("mac:7000:airplay").unwrap().unwrap().name, "iMac");
        assert!(reopened.get("other:7000:airplay").unwrap().is_none());
    }

    #[test]
    fn forgetting_removes_only_that_device() {
        let dir = tempdir("forget");
        let store = PairStore::new(&dir);
        store.put("one", "One", &credentials()).unwrap();
        store.put("two", "Two", &credentials()).unwrap();
        store.forget("one").unwrap();
        assert!(store.get("one").unwrap().is_none());
        assert!(store.get("two").unwrap().is_some());
        // Forgetting something that is not there is not an error.
        store.forget("missing").unwrap();
    }

    /// A truncated file is a user-visible error, not a silent reset that would
    /// tell them to pair again with no explanation.
    #[test]
    fn a_corrupt_file_is_reported() {
        let dir = tempdir("corrupt");
        std::fs::write(dir.join(FILE_NAME), b"{ not json").unwrap();
        let store = PairStore::new(&dir);
        assert!(store.get("one").is_err());
    }
}
