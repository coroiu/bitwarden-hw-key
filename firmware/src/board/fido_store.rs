//! The security key's persistent store: NVS namespace `fido` on the default
//! partition, apart from the app's `bhk` namespace, so that neither a vault
//! sync nor "Clear all items" can reach a device passkey.
//!
//! Every value is an NVS blob written with `nvs_set_blob`, which keeps the old
//! value until the new one is stored, so a power cut or a full partition
//! leaves the old record. This calls ESP-IDF directly: `EspNvs::set_blob` and
//! `set_raw` both erase the key before writing it.
//!
//! A read that fails is never reported as "absent": see
//! [`fido_core::store::UNREADABLE`].
//!
//! Private keys are stored in plaintext, and NVS only marks a removed entry
//! deleted: the old bytes stay in flash until the page is reused.

use std::ffi::CStr;

use fido_core::store::{FidoStore, UNREADABLE};
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::{
    self, esp, nvs_handle_t, EspError, ESP_ERR_NVS_NOT_FOUND,
};

/// A build that lets serial commands approve requests keeps its throwaway
/// credentials away from the real ones.
const NAMESPACE: &CStr = if cfg!(any(feature = "remote-verify", feature = "fido-test-approve")) { c"fido-test" } else { c"fido" };

pub struct BoardFidoStore {
    /// `None` if the namespace could not be opened: everything then reads as
    /// unreadable and no write succeeds.
    handle: Option<nvs_handle_t>,
    /// Keeps the partition initialized while the handle is open.
    _partition: EspDefaultNvsPartition,
}

/// Why a write failed.
#[derive(Debug)]
#[allow(dead_code)] // read through `Debug`
pub enum FidoStoreError {
    Unopened,
    Key,
    Esp(EspError),
}

/// NVS keys are at most 15 bytes plus the NUL.
pub(super) fn c_key(key: &str) -> Option<[u8; 16]> {
    let mut buf = [0; 16];
    (key.len() < buf.len() && !key.bytes().any(|b| b == 0)).then(|| {
        buf[..key.len()].copy_from_slice(key.as_bytes());
        buf
    })
}

pub(super) fn read(handle: nvs_handle_t, key: &[u8; 16]) -> Result<Option<Vec<u8>>, EspError> {
    let mut len = 0;
    // SAFETY: `handle` is open, `key` is NUL-terminated, and a null buffer
    // asks only for the length.
    let found = unsafe { sys::nvs_get_blob(handle, key.as_ptr().cast(), std::ptr::null_mut(), &mut len) };
    if found == ESP_ERR_NVS_NOT_FOUND {
        return Ok(None);
    }
    esp!(found)?;
    let mut buf = vec![0; len];
    // SAFETY: as above; `buf` has room for `len` bytes.
    esp!(unsafe { sys::nvs_get_blob(handle, key.as_ptr().cast(), buf.as_mut_ptr().cast(), &mut len) })?;
    buf.truncate(len);
    Ok(Some(buf))
}

fn commit(handle: nvs_handle_t) -> Result<(), FidoStoreError> {
    // SAFETY: `handle` is open.
    esp!(unsafe { sys::nvs_commit(handle) }).map_err(FidoStoreError::Esp)
}

impl BoardFidoStore {
    #[must_use]
    pub fn open(partition: EspDefaultNvsPartition) -> Self {
        let mut handle = 0;
        // SAFETY: the default partition is initialized (`partition`), the
        // name is NUL-terminated and `handle` is writable.
        let opened = esp!(unsafe { sys::nvs_open(NAMESPACE.as_ptr(), sys::nvs_open_mode_t_NVS_READWRITE, &mut handle) });
        let handle = match opened {
            Ok(()) => Some(handle),
            Err(e) => {
                log::error!("fido: cannot open NVS namespace {NAMESPACE:?}: {e:?}");
                None
            }
        };
        Self { handle, _partition: partition }
    }
}

impl Drop for BoardFidoStore {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            // SAFETY: opened by `open`, closed once.
            unsafe { sys::nvs_close(handle) };
        }
    }
}

impl FidoStore for BoardFidoStore {
    type Error = FidoStoreError;

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let (Some(handle), Some(c_key)) = (self.handle, c_key(key)) else {
            return Some(UNREADABLE.to_vec());
        };
        read(handle, &c_key).unwrap_or_else(|e| {
            log::error!("fido: reading {key} failed: {e:?}");
            Some(UNREADABLE.to_vec())
        })
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), FidoStoreError> {
        let handle = self.handle.ok_or(FidoStoreError::Unopened)?;
        let key = c_key(key).ok_or(FidoStoreError::Key)?;
        // SAFETY: `handle` is open, `key` is NUL-terminated and `value` is
        // valid for `value.len()` bytes.
        esp!(unsafe { sys::nvs_set_blob(handle, key.as_ptr().cast(), value.as_ptr().cast(), value.len()) })
            .map_err(FidoStoreError::Esp)?;
        commit(handle)
    }

    fn remove(&mut self, key: &str) -> Result<(), FidoStoreError> {
        let handle = self.handle.ok_or(FidoStoreError::Unopened)?;
        let key = c_key(key).ok_or(FidoStoreError::Key)?;
        // SAFETY: `handle` is open and `key` is NUL-terminated.
        let erased = unsafe { sys::nvs_erase_key(handle, key.as_ptr().cast()) };
        if erased == ESP_ERR_NVS_NOT_FOUND {
            return Ok(());
        }
        esp!(erased).map_err(FidoStoreError::Esp)?;
        commit(handle)
    }
}
