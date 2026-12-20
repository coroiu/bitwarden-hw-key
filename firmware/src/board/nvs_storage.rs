//! [`bhk_core::platform::Storage`] for the T-Embed, backed by ESP-IDF's
//! NVS (non-volatile storage) partition.
//!
//! The core's `Storage` trait is an opaque key/value blob store (`get`
//! returns `Option<Vec<u8>>`, `set` takes ownership of a `Vec<u8>`) — it
//! doesn't know or care that the underlying store is NVS. This adapter
//! is the thing that does.
//!
//! A key has one entry: a `u64` for a value shorter than 8 bytes (see
//! [`bhk_core::nvs_word`]), else a blob. Writing one over the same type keeps
//! the old value until the new one is stored; `EspNvs::set_raw` and `set_blob`
//! erase the key first, so this calls ESP-IDF directly. A value that changes
//! type is the exception: the old entry is erased first. `nvs_set_*` does not
//! replace an entry of another type (a blob written over a `u64` leaves both),
//! and `nvs_erase_key` takes whichever it finds first, so the old one could not
//! safely be erased afterwards. No stored value changes type.

use std::ffi::CStr;

use bhk_core::platform::Storage;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::{self, esp, nvs_handle_t, EspError, ESP_ERR_NVS_NOT_FOUND, ESP_ERR_NVS_TYPE_MISMATCH};

use super::fido_store::{c_key, read};

/// Errors from [`NvsStorage::set`]. `Storage::get` can't report errors
/// (the core trait returns a bare `Option`, not a `Result` — frozen in
/// W1), so a failed read is logged and treated as "key absent" instead;
/// this type only covers the fallible write path.
///
/// `#[allow(dead_code)]`: `Esp`'s inner `EspError` is read only through
/// the derived `Debug` impl (whatever eventually logs/panics on a write
/// failure), which `rustc`'s dead-code analysis deliberately doesn't
/// count as a "real" read of the field — see the identical situation and
/// note on `St7789SurfaceError`/`St7789SurfaceInitError`.
#[derive(Debug)]
#[allow(dead_code)]
pub enum NvsStorageError {
    /// The key is longer than NVS's 15-byte limit.
    KeyTooLong,
    /// The underlying NVS write failed.
    Esp(EspError),
}

impl From<EspError> for NvsStorageError {
    fn from(e: EspError) -> Self {
        Self::Esp(e)
    }
}

/// Opaque-blob key/value storage backed by ESP-IDF's default NVS
/// partition, namespaced so this app's keys can't collide with any other
/// NVS consumer sharing the same partition.
pub struct NvsStorage {
    handle: nvs_handle_t,
    /// Keeps the partition initialized while the handle is open.
    _partition: EspDefaultNvsPartition,
}

impl NvsStorage {
    /// The NVS namespace this app's keys live under.
    const NAMESPACE: &'static CStr = c"bhk";

    /// # Errors
    ///
    /// Returns `EspError` if the namespace can't be opened read/write.
    pub fn new(partition: EspDefaultNvsPartition) -> Result<Self, EspError> {
        let mut handle = 0;
        // SAFETY: the default partition is initialized (`partition`), the
        // name is NUL-terminated and `handle` is writable.
        esp!(unsafe { sys::nvs_open(Self::NAMESPACE.as_ptr(), sys::nvs_open_mode_t_NVS_READWRITE, &mut handle) })?;
        Ok(Self { handle, _partition: partition })
    }

    fn commit(&self) -> Result<(), EspError> {
        // SAFETY: `handle` is open.
        esp!(unsafe { sys::nvs_commit(self.handle) })
    }

    fn read_word(&self, key: &[u8; 16]) -> Option<u64> {
        let mut word = 0;
        // SAFETY: `handle` is open, `key` is NUL-terminated and `word` is
        // writable.
        let found = unsafe { sys::nvs_get_u64(self.handle, key.as_ptr().cast(), &mut word) };
        esp!(found).ok()?;
        Some(word)
    }

    /// Removes the key's entry, if it has one.
    fn erase(&self, key: &[u8; 16]) -> Result<(), EspError> {
        // SAFETY: `handle` is open and `key` is NUL-terminated.
        let erased = unsafe { sys::nvs_erase_key(self.handle, key.as_ptr().cast()) };
        if erased == ESP_ERR_NVS_NOT_FOUND {
            return Ok(());
        }
        esp!(erased)
    }
}

impl Drop for NvsStorage {
    fn drop(&mut self) {
        // SAFETY: opened by `new`, closed once.
        unsafe { sys::nvs_close(self.handle) };
    }
}

impl Storage for NvsStorage {
    type Error = NvsStorageError;

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let Some(c_key) = c_key(key) else {
            log::warn!("NvsStorage::get: key {key:?} exceeds NVS's 15-byte limit, treating as absent");
            return None;
        };
        let word = || self.read_word(&c_key).and_then(bhk_core::nvs_word::decode);
        match read(self.handle, &c_key) {
            Ok(Some(value)) => Some(value),
            Ok(None) => word(),
            Err(e) if e.code() == ESP_ERR_NVS_TYPE_MISMATCH => word(),
            Err(e) => {
                log::warn!("NvsStorage::get({key:?}): NVS read failed: {e:?}");
                None
            }
        }
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
        let key = c_key(key).ok_or(NvsStorageError::KeyTooLong)?;
        if let Some(word) = bhk_core::nvs_word::encode(&value) {
            if matches!(read(self.handle, &key), Ok(Some(_))) {
                self.erase(&key)?;
            }
            // SAFETY: `handle` is open and `key` is NUL-terminated.
            esp!(unsafe { sys::nvs_set_u64(self.handle, key.as_ptr().cast(), word) })?;
        } else {
            if self.read_word(&key).is_some() {
                self.erase(&key)?;
            }
            // SAFETY: `handle` is open, `key` is NUL-terminated and `value` is
            // valid for `value.len()` bytes.
            esp!(unsafe { sys::nvs_set_blob(self.handle, key.as_ptr().cast(), value.as_ptr().cast(), value.len()) })?;
        }
        self.commit()?;
        Ok(())
    }

    /// Overrides `Storage::remove`'s default ("overwrite with an empty
    /// blob") to free the entry, which matters on this partition's tight 64KB
    /// budget (shared with settings, passkeys and BLE bonds, see
    /// `partitions.csv`).
    fn remove(&mut self, key: &str) -> Result<(), Self::Error> {
        let key = c_key(key).ok_or(NvsStorageError::KeyTooLong)?;
        self.erase(&key)?;
        self.commit()?;
        Ok(())
    }
}
