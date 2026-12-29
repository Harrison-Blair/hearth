//! Device registry: a YAML mapping of device names to token hashes.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_saphyr::DuplicateKeyPolicy;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const DEVICES_PATH: &str = "config/devices.yaml";

/// The device registry cannot be read or changed.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DeviceError(String);

/// The registry file. Each call reads it, so a change works without a restart.
///
/// The file holds only hashes. [`DeviceStore::add`] returns the token once.
pub struct DeviceStore {
    path: PathBuf,
}

impl DeviceStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Registers a device and returns its new token.
    pub fn add(&self, device_id: &str) -> Result<String, DeviceError> {
        let mut devices = self.load()?;
        if devices.contains_key(device_id) {
            return Err(DeviceError(format!("device '{device_id}' already exists")));
        }
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        devices.insert(device_id.to_owned(), hash(&token));
        self.save(&devices)?;
        Ok(token)
    }

    /// Removes a registered device.
    pub fn remove(&self, device_id: &str) -> Result<(), DeviceError> {
        let mut devices = self.load()?;
        if devices.remove(device_id).is_none() {
            return Err(DeviceError(format!("device '{device_id}' does not exist")));
        }
        self.save(&devices)
    }

    /// Whether a device with this name is registered.
    pub fn contains(&self, device_id: &str) -> Result<bool, DeviceError> {
        Ok(self.load()?.contains_key(device_id))
    }

    /// Whether the token belongs to the device.
    pub fn verify(&self, device_id: &str, token: &str) -> Result<bool, DeviceError> {
        let devices = self.load()?;
        Ok(devices
            .get(device_id)
            .is_some_and(|stored| stored.as_bytes().ct_eq(hash(token).as_bytes()).into()))
    }

    fn load(&self) -> Result<BTreeMap<String, String>, DeviceError> {
        let path = self.path.display();
        if !self.path.is_file() {
            return Ok(BTreeMap::new());
        }
        let yaml = fs::read(&self.path)
            .map_err(|error| DeviceError(format!("cannot read device registry {path}: {error}")))?;
        // Keeps the meaning of existing files.
        let options = serde_saphyr::options! { duplicate_keys: DuplicateKeyPolicy::LastWins };
        let devices: Option<_> = serde_saphyr::from_slice_with_options(&yaml, options).map_err(
            // The message of the library can quote the file, so give only the place.
            |error| {
                let place = error.location().map_or(String::new(), |location| {
                    format!(" at line {}, column {}", location.line(), location.column())
                });
                DeviceError(format!(
                    "device registry {path} is not a mapping of names to hashes{place}"
                ))
            },
        )?;
        Ok(devices.unwrap_or_default())
    }

    fn save(&self, devices: &BTreeMap<String, String>) -> Result<(), DeviceError> {
        let options = serde_saphyr::ser_options! { quote_all: true };
        let yaml = serde_saphyr::to_string_with_options(devices, options)
            .expect("a map of strings is always valid YAML");
        let folder = self.path.parent().expect("the path names a file");
        fs::create_dir_all(folder)
            .and_then(|()| fs::write(&self.path, yaml))
            .map_err(|error| {
                let path = self.path.display();
                DeviceError(format!("cannot write device registry {path}: {error}"))
            })
    }
}

fn hash(token: &str) -> String {
    let digest = Sha256::digest(token);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
