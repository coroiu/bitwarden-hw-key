//! Lookups across device-created and vault-sourced credentials.

use std::cmp::Reverse;

use crate::credential::{rp_id_hash, CredentialRecord, Source};
use crate::store::{DeviceCredentialStore, FidoStore, StoreError};

/// The passkeys of the synced vault. Immutable: a sync replaces all of it.
#[derive(Debug, Default)]
pub struct VaultSnapshot(Vec<CredentialRecord>);

impl VaultSnapshot {
    /// Marks every record as vault-sourced and derives its `rp_id_hash`.
    #[must_use]
    pub fn new(mut records: Vec<CredentialRecord>) -> Self {
        for record in &mut records {
            if record.source == Source::Device {
                record.source = Source::Vault { item_id: None };
            }
            record.rp_id_hash = rp_id_hash(&record.rp_id);
        }
        Self(records)
    }

    #[must_use]
    pub fn records(&self) -> &[CredentialRecord] {
        &self.0
    }
}

/// The writable device store plus the read-only vault snapshot.
pub struct CredentialSet<S> {
    device: DeviceCredentialStore<S>,
    vault: VaultSnapshot,
    revision: u64,
}

impl<S: FidoStore> CredentialSet<S> {
    /// Starts with an empty vault snapshot.
    pub fn new(device: DeviceCredentialStore<S>) -> Self {
        Self {
            device,
            vault: VaultSnapshot::default(),
            revision: 0,
        }
    }

    #[must_use]
    pub fn device(&self) -> &DeviceCredentialStore<S> {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut DeviceCredentialStore<S> {
        self.revision += 1;
        &mut self.device
    }

    #[must_use]
    pub fn vault(&self) -> &VaultSnapshot {
        &self.vault
    }

    /// Replaces the vault snapshot. Never touches the device store.
    pub fn set_vault_passkeys(&mut self, records: Vec<CredentialRecord>) {
        self.vault = VaultSnapshot::new(records);
        self.revision += 1;
    }

    /// Changes whenever [`Self::list`] may have, so a UI knows when to read
    /// it again. It can also change when the list did not.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Device records, then vault records.
    pub fn list(&self) -> impl Iterator<Item = &CredentialRecord> {
        self.device.list().chain(self.vault.records())
    }

    /// An `allowList` entry, device first then vault. A credential only
    /// matches for its own relying party.
    #[must_use]
    pub fn find(&self, rp_id_hash: &[u8; 32], credential_id: &[u8]) -> Option<&CredentialRecord> {
        self.list()
            .find(|r| &r.rp_id_hash == rp_id_hash && r.credential_id == credential_id)
    }

    /// The discoverable credentials of a relying party, most recently used
    /// first, then newest first. A vault copy of a device credential is left
    /// out.
    #[must_use]
    pub fn discoverable(&self, rp_id_hash: &[u8; 32]) -> Vec<&CredentialRecord> {
        let mut found: Vec<&CredentialRecord> = self
            .list()
            .filter(|r| r.discoverable && &r.rp_id_hash == rp_id_hash)
            .filter(|r| {
                r.source == Source::Device
                    || self
                        .device
                        .get(&r.credential_id)
                        .map_or(true, |d| d.rp_id_hash != r.rp_id_hash)
            })
            .collect();
        found
            .sort_by_key(|r| Reverse((self.device.last_used_seq(&r.credential_id), r.created_seq)));
        found
    }

    /// The signature counter of `record` as of its last recorded assertion.
    #[must_use]
    pub fn current_counter(&self, record: &CredentialRecord) -> Option<u32> {
        self.device
            .current_counter(&record.credential_id, vault_counter(record))
    }

    /// Records an assertion in the overlay and returns the signature counter
    /// to send. Vault records themselves are never written.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], or an encode or storage failure.
    pub fn record_use(
        &mut self,
        rp_id_hash: &[u8; 32],
        credential_id: &[u8],
    ) -> Result<u32, StoreError<S::Error>> {
        let vault_counter = self.vault_counter_of(rp_id_hash, credential_id)?;
        self.device.record_use(credential_id, vault_counter)
    }

    /// As [`Self::record_use`], for a signature that does not say the account
    /// was chosen: the counter advances and the order of
    /// [`Self::discoverable`] stays.
    ///
    /// # Errors
    ///
    /// As [`Self::record_use`].
    pub fn record_signature(
        &mut self,
        rp_id_hash: &[u8; 32],
        credential_id: &[u8],
    ) -> Result<u32, StoreError<S::Error>> {
        let vault_counter = self.vault_counter_of(rp_id_hash, credential_id)?;
        self.device.record_signature(credential_id, vault_counter)
    }

    fn vault_counter_of(
        &self,
        rp_id_hash: &[u8; 32],
        credential_id: &[u8],
    ) -> Result<Option<u32>, StoreError<S::Error>> {
        self.find(rp_id_hash, credential_id)
            .map(vault_counter)
            .ok_or(StoreError::NotFound)
    }
}

fn vault_counter(record: &CredentialRecord) -> Option<u32> {
    match record.source {
        Source::Device => None,
        Source::Vault { .. } => Some(record.counter),
    }
}

#[cfg(test)]
mod tests;
