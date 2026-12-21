//! Operations the device's own UI performs. None of them is a CTAP command, so
//! no host can reach them.

use rand_core::CryptoRngCore;

use crate::credential::{CredentialRecord, Source};
use crate::pin::{PinCache, PinError};
use crate::status::Status;
use crate::store::{FidoStore, StoreError};

use super::{status_response, Authenticator, PIN_CACHE_KEY};

/// Why a device credential was not deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteError<E> {
    /// The PIN window is closed (or no PIN is set); see
    /// [`Authenticator::verify_pin`].
    PinRequired,
    /// The PIN given with the deletion was not accepted.
    Pin(PinError<E>),
    /// No such device credential, or storage failed.
    Store(StoreError<E>),
}

impl<E: std::fmt::Debug> std::fmt::Display for DeleteError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PinRequired => f.write_str("deleting needs the PIN"),
            Self::Pin(e) => e.fmt(f),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl<E: std::fmt::Debug> std::error::Error for DeleteError<E> {}

impl<S: FidoStore, R: CryptoRngCore> Authenticator<S, R> {
    /// Device passkeys, then vault passkeys. A vault copy of a device
    /// credential is left out.
    #[must_use]
    pub fn list_credentials(&self) -> Vec<&CredentialRecord> {
        let device = self.credentials.device();
        self.credentials
            .list()
            .filter(|r| {
                r.source == Source::Device
                    || device
                        .get(&r.credential_id)
                        .map_or(true, |d| d.rp_id_hash != r.rp_id_hash)
            })
            .collect()
    }

    /// Deletes one device passkey. Vault passkeys are read-only.
    ///
    /// # Errors
    ///
    /// [`DeleteError`]; nothing is deleted.
    pub fn delete_device_credential(
        &mut self,
        credential_id: &[u8],
        now_ms: u64,
    ) -> Result<(), DeleteError<S::Error>> {
        if !self.pin.is_unlocked(now_ms) {
            return Err(DeleteError::PinRequired);
        }
        self.credentials
            .device_mut()
            .delete(credential_id)
            .map_err(DeleteError::Store)
    }

    /// Deletes one device passkey after verifying `pin`. Works with the PIN
    /// cache off, when a correct PIN leaves no window open.
    ///
    /// # Errors
    ///
    /// [`DeleteError`]; nothing is deleted.
    pub fn delete_device_credential_with_pin(
        &mut self,
        credential_id: &[u8],
        pin: &str,
        now_ms: u64,
    ) -> Result<(), DeleteError<S::Error>> {
        self.verify_pin(pin, now_ms).map_err(DeleteError::Pin)?;
        self.credentials
            .device_mut()
            .delete(credential_id)
            .map_err(DeleteError::Store)
    }

    /// Wipes the device passkeys, the use overlay and the PIN, returns the PIN
    /// cache setting to its default, and drops any prompt or approval. The vault snapshot stays.
    ///
    /// Needs no PIN: this is the way out of a locked one.
    ///
    /// # Errors
    ///
    /// A storage failure. The PIN is removed last, so credentials are never
    /// left without it.
    pub fn factory_reset(&mut self) -> Result<(), StoreError<S::Error>> {
        self.nfc_mode_until = None;
        if let Some(pending) = self.pending.take() {
            let denied = status_response(Status::OperationDenied);
            self.response = Some((pending.prompt.id, denied));
        }
        self.credentials.device_mut().wipe()?;
        self.credentials
            .device_mut()
            .storage_mut()
            .remove(PIN_CACHE_KEY)
            .map_err(StoreError::Storage)?;
        self.apply_pin_cache(PinCache::default());
        self.pin.reset(self.credentials.device_mut().storage_mut())
    }
}
