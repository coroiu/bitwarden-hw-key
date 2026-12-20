//! The security key's persistent store: NVS namespace `fido` on the default
//! partition, apart from the app's `bhk` namespace, so that neither a vault
//! sync nor "Clear all items" can reach a device passkey.
//!
//! Every value is an NVS blob written with `nvs_set_blob`, which keeps the old
//! value until the new one is stored. `EspNvs::set_raw` (what
//! [`super::NvsStorage`] uses) erases first, so a power cut there would lose
//! a private key, or the PIN.
//!
//! A read that fails is never reported as "absent": see
//! [`fido_core::store::UNREADABLE`].
//!
//! Private keys are stored in plaintext, and NVS only marks a removed entry
//! deleted: the old bytes stay in flash until the page is reused.

use fido_core::store::{FidoStore, UNREADABLE};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;

/// A build that lets serial commands approve requests keeps its throwaway
/// credentials away from the real ones.
const NAMESPACE: &str = if cfg!(feature = "remote-verify") { "fido-test" } else { "fido" };

pub struct BoardFidoStore {
    /// `None` if the namespace could not be opened: everything then reads as
    /// unreadable and no write succeeds.
    nvs: Option<EspNvs<NvsDefault>>,
}

/// The namespace is not open.
#[derive(Debug)]
#[allow(dead_code)] // read through `Debug`
pub enum FidoStoreError {
    Unopened,
    Esp(EspError),
}

impl BoardFidoStore {
    #[must_use]
    pub fn open(partition: EspDefaultNvsPartition) -> Self {
        let nvs = EspNvs::new(partition, NAMESPACE, true)
            .map_err(|e| log::error!("fido: cannot open NVS namespace {NAMESPACE}: {e:?}"))
            .ok();
        Self { nvs }
    }

    fn read(nvs: &EspNvs<NvsDefault>, key: &str) -> Result<Option<Vec<u8>>, EspError> {
        let Some(len) = nvs.blob_len(key)? else {
            return Ok(None);
        };
        let mut buf = vec![0; len];
        Ok(nvs.get_blob(key, &mut buf)?.map(<[u8]>::to_vec))
    }
}

impl FidoStore for BoardFidoStore {
    type Error = FidoStoreError;

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let Some(nvs) = &self.nvs else {
            return Some(UNREADABLE.to_vec());
        };
        Self::read(nvs, key).unwrap_or_else(|e| {
            log::error!("fido: reading {key} failed: {e:?}");
            Some(UNREADABLE.to_vec())
        })
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), FidoStoreError> {
        let nvs = self.nvs.as_mut().ok_or(FidoStoreError::Unopened)?;
        nvs.set_blob(key, &value).map_err(FidoStoreError::Esp)
    }

    fn remove(&mut self, key: &str) -> Result<(), FidoStoreError> {
        let nvs = self.nvs.as_mut().ok_or(FidoStoreError::Unopened)?;
        nvs.remove(key).map(|_| ()).map_err(FidoStoreError::Esp)
    }
}
