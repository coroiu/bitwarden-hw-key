//! Persistence of device-created credentials and of the "use" overlay.
//!
//! Keys, all at most 15 bytes (the NVS limit):
//!
//! - `c00` .. `c49`: one [`CredentialRecord`] per slot;
//! - `meta`: the next sequence number;
//! - `pin`: the device PIN record (see [`crate::pin`]);
//! - `use`: per credential ID, when it was last used and its local signature
//!   counter. This also covers vault-sourced credentials, which are otherwise
//!   never written.

use std::collections::BTreeMap;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_bytes::ByteBuf;

use crate::credential::{rp_id_hash, CredentialRecord, Source};

/// Maximum number of device-created credentials.
pub const CAPACITY: usize = 50;

const META_KEY: &str = "meta";
const USE_KEY: &str = "use";
const VERSION: u8 = 1;

/// What [`FidoStore::get`] returns for a key that exists, or may exist, but
/// cannot be read. It decodes as nothing, so whatever is stored there is
/// treated as unreadable: a credential slot is never overwritten and the PIN
/// counts as locked. Answering `None` would let the next write destroy it.
pub const UNREADABLE: &[u8] = &[0xFF];

/// Persistent key/value storage. Same shape as `bhk_core::platform::Storage`,
/// repeated here so this crate does not depend on `bhk-core`.
pub trait FidoStore {
    type Error;

    /// `None` only if the key is absent; [`UNREADABLE`] if reading failed.
    fn get(&self, key: &str) -> Option<Vec<u8>>;

    /// # Errors
    ///
    /// Returns `Self::Error` if the value could not be persisted.
    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error>;

    /// Removes `key`; `Ok` if it was already absent.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` if the value could not be removed.
    fn remove(&mut self, key: &str) -> Result<(), Self::Error>;
}

/// Why a store operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError<E> {
    /// All [`CAPACITY`] slots are taken.
    Full,
    /// No such credential.
    NotFound,
    /// The value could not be serialized.
    Encode,
    /// The stored counters cannot be read, so none can safely be sent.
    Unreadable,
    /// The underlying storage failed.
    Storage(E),
}

impl<E: std::fmt::Debug> std::fmt::Display for StoreError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => f.write_str("credential store is full"),
            Self::NotFound => f.write_str("no such credential"),
            Self::Encode => f.write_str("could not serialize"),
            Self::Unreadable => f.write_str("stored data is unreadable"),
            Self::Storage(e) => write!(f, "storage failed: {e:?}"),
        }
    }
}

impl<E: std::fmt::Debug> std::error::Error for StoreError<E> {}

#[derive(Serialize, Deserialize)]
struct Versioned<T> {
    version: u8,
    data: T,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Use {
    last_used_seq: u64,
    counter: u32,
}

type Uses = BTreeMap<ByteBuf, Use>;

enum Slot {
    Empty,
    Used(Box<CredentialRecord>),
    /// Data we cannot decode (corrupt, or a newer format). Kept, so a
    /// firmware downgrade never overwrites a private key.
    Unreadable,
}

fn slot_key(index: usize) -> String {
    format!("c{index:02}")
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let envelope: Versioned<T> = ciborium::from_reader(bytes).ok()?;
    (envelope.version == VERSION).then_some(envelope.data)
}

pub(crate) fn save<S: FidoStore, T: Serialize>(
    storage: &mut S,
    key: &str,
    data: T,
) -> Result<(), StoreError<S::Error>> {
    let mut bytes = Vec::new();
    let envelope = Versioned {
        version: VERSION,
        data,
    };
    ciborium::into_writer(&envelope, &mut bytes).map_err(|_| StoreError::Encode)?;
    storage.set(key, bytes).map_err(StoreError::Storage)
}

/// The writable store of device-created credentials.
///
/// Everything is cached in memory; the cache only changes after the matching
/// write succeeded.
pub struct DeviceCredentialStore<S> {
    storage: S,
    slots: Vec<Slot>,
    uses: Uses,
    /// The stored overlay could not be read: leave it alone, so that a later
    /// boot may still recover its counters.
    keep_uses: bool,
    next_seq: u64,
}

impl<S: FidoStore> DeviceCredentialStore<S> {
    /// Loads whatever `storage` holds.
    pub fn open(storage: S) -> Self {
        let slots: Vec<Slot> = (0..CAPACITY)
            .map(|i| match storage.get(&slot_key(i)) {
                None => Slot::Empty,
                Some(bytes) if bytes.is_empty() => Slot::Empty,
                Some(bytes) => decode(&bytes).map_or(Slot::Unreadable, |r| Slot::Used(Box::new(r))),
            })
            .collect();
        let (uses, keep_uses) = match storage.get(USE_KEY) {
            None => (Uses::new(), false),
            Some(bytes) => match decode(&bytes) {
                Some(uses) => (uses, false),
                None => (Uses::new(), true),
            },
        };
        let meta: u64 = storage.get(META_KEY).and_then(|b| decode(&b)).unwrap_or(1);
        let mut store = Self {
            storage,
            slots,
            uses,
            keep_uses,
            next_seq: meta,
        };
        // A lost or stale `meta` must not make sequence numbers repeat.
        let highest = store
            .list()
            .map(|r| r.created_seq)
            .chain(store.uses.values().map(|u| u.last_used_seq))
            .max()
            .unwrap_or(0);
        store.next_seq = store.next_seq.max(highest.saturating_add(1));
        store
    }

    /// The underlying storage, shared with the PIN record. Callers must not
    /// write the keys this store owns.
    pub(crate) fn storage_mut(&mut self) -> &mut S {
        &mut self.storage
    }

    #[cfg(test)]
    pub(crate) fn storage(&self) -> &S {
        &self.storage
    }

    /// Gives the storage back.
    pub fn into_storage(self) -> S {
        self.storage
    }

    /// The device credentials, in slot order.
    pub fn list(&self) -> impl Iterator<Item = &CredentialRecord> {
        self.slots.iter().filter_map(|slot| match slot {
            Slot::Used(record) => Some(record.as_ref()),
            _ => None,
        })
    }

    #[must_use]
    pub fn get(&self, credential_id: &[u8]) -> Option<&CredentialRecord> {
        self.list().find(|r| r.credential_id == credential_id)
    }

    /// The discoverable credential that a new discoverable one for this
    /// account would replace.
    #[must_use]
    pub fn replaceable(
        &self,
        rp_id_hash: &[u8; 32],
        user_handle: &[u8],
    ) -> Option<&CredentialRecord> {
        self.list()
            .find(|r| r.discoverable && &r.rp_id_hash == rp_id_hash && r.user_handle == user_handle)
    }

    /// Whether no slot is free. A replacement still fits when full.
    #[must_use]
    pub fn is_full(&self) -> bool {
        !self.slots.iter().any(|s| matches!(s, Slot::Empty))
    }

    /// When `credential_id` was last used; 0 if never.
    #[must_use]
    pub fn last_used_seq(&self, credential_id: &[u8]) -> u64 {
        self.uses
            .get(&ByteBuf::from(credential_id))
            .map_or(0, |u| u.last_used_seq)
    }

    /// Stores a new credential, replacing the same account's discoverable one.
    ///
    /// The store owns `source`, `rp_id_hash`, `counter`, `created_seq` and
    /// `creation_date`; the caller's values are overwritten.
    ///
    /// # Errors
    ///
    /// [`StoreError::Full`], or an encode or storage failure.
    pub fn insert(&mut self, mut record: CredentialRecord) -> Result<(), StoreError<S::Error>> {
        record.source = Source::Device;
        record.rp_id_hash = rp_id_hash(&record.rp_id);
        record.counter = 0;
        record.creation_date = None;

        let replaced = record.discoverable.then(|| {
            self.slots.iter().position(|slot| {
                matches!(slot, Slot::Used(old) if old.discoverable
                    && old.rp_id_hash == record.rp_id_hash
                    && old.user_handle == record.user_handle)
            })
        });
        let index = replaced
            .flatten()
            .or_else(|| self.slots.iter().position(|s| matches!(s, Slot::Empty)))
            .ok_or(StoreError::Full)?;

        record.created_seq = self.next_seq;
        save(&mut self.storage, META_KEY, self.next_seq + 1)?;
        self.next_seq += 1;
        // One key per slot, so a replacement is a single atomic write.
        save(&mut self.storage, &slot_key(index), &record)?;
        let old = std::mem::replace(&mut self.slots[index], Slot::Used(Box::new(record)));
        if let Slot::Used(old) = old {
            self.forget_use(&old.credential_id);
        }
        Ok(())
    }

    /// Removes a device credential and its overlay entry.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], or a storage failure.
    pub fn delete(&mut self, credential_id: &[u8]) -> Result<(), StoreError<S::Error>> {
        let index = self
            .slots
            .iter()
            .position(|s| matches!(s, Slot::Used(r) if r.credential_id == credential_id))
            .ok_or(StoreError::NotFound)?;
        self.storage
            .remove(&slot_key(index))
            .map_err(StoreError::Storage)?;
        self.slots[index] = Slot::Empty;
        self.forget_use(credential_id);
        Ok(())
    }

    /// Removes every device credential, readable or not, and the whole
    /// overlay.
    ///
    /// # Errors
    ///
    /// A storage failure; what was already removed stays removed.
    pub(crate) fn wipe(&mut self) -> Result<(), StoreError<S::Error>> {
        for index in 0..CAPACITY {
            self.storage
                .remove(&slot_key(index))
                .map_err(StoreError::Storage)?;
            self.slots[index] = Slot::Empty;
        }
        self.storage.remove(USE_KEY).map_err(StoreError::Storage)?;
        self.uses.clear();
        self.keep_uses = false;
        self.storage.remove(META_KEY).map_err(StoreError::Storage)?;
        self.next_seq = 1;
        Ok(())
    }

    /// Whether the last counter sent for a credential with a vault counter is
    /// unknown. Sending a lower one looks like a cloned authenticator.
    fn counter_lost(&self, vault_counter: Option<u32>) -> bool {
        self.keep_uses && vault_counter.is_some_and(|vault| vault > 0)
    }

    /// The signature counter to send with no user presence: the last one
    /// sent, without recording anything. `None` if it is unknown.
    pub(crate) fn current_counter(
        &self,
        credential_id: &[u8],
        vault_counter: Option<u32>,
    ) -> Option<u32> {
        if self.counter_lost(vault_counter) {
            return None;
        }
        Some(vault_counter.map_or(0, |vault| {
            let local = self
                .uses
                .get(&ByteBuf::from(credential_id))
                .map_or(0, |u| u.counter);
            vault.max(local)
        }))
    }

    /// Records an assertion and returns the signature counter to send.
    ///
    /// `vault_counter` is `None` for device credentials, whose counter is
    /// always 0. A vault credential with a counter gets
    /// `max(vault, local) + 1`; one without stays at 0.
    pub(crate) fn record_use(
        &mut self,
        credential_id: &[u8],
        vault_counter: Option<u32>,
    ) -> Result<u32, StoreError<S::Error>> {
        let counter = self.next_counter(credential_id, vault_counter)?;
        let used = Use {
            last_used_seq: self.next_seq,
            counter,
        };
        self.save_use(credential_id, used)?;
        self.next_seq += 1;
        Ok(counter)
    }

    /// The counter of [`Self::record_use`] without marking the credential
    /// used. Nothing is written for a counter that stays at 0.
    pub(crate) fn record_signature(
        &mut self,
        credential_id: &[u8],
        vault_counter: Option<u32>,
    ) -> Result<u32, StoreError<S::Error>> {
        let counter = self.next_counter(credential_id, vault_counter)?;
        if counter != 0 {
            let used = Use {
                last_used_seq: self.last_used_seq(credential_id),
                counter,
            };
            self.save_use(credential_id, used)?;
        }
        Ok(counter)
    }

    fn next_counter(
        &self,
        credential_id: &[u8],
        vault_counter: Option<u32>,
    ) -> Result<u32, StoreError<S::Error>> {
        if self.counter_lost(vault_counter) {
            return Err(StoreError::Unreadable);
        }
        Ok(vault_counter.map_or(0, |vault| {
            let local = self
                .uses
                .get(&ByteBuf::from(credential_id))
                .map_or(0, |u| u.counter);
            match vault.max(local) {
                0 => 0,
                highest => highest.saturating_add(1),
            }
        }))
    }

    fn save_use(&mut self, credential_id: &[u8], used: Use) -> Result<(), StoreError<S::Error>> {
        let mut uses = self.uses.clone();
        uses.insert(ByteBuf::from(credential_id), used);
        if !self.keep_uses {
            save(&mut self.storage, USE_KEY, &uses)?;
        }
        self.uses = uses;
        Ok(())
    }

    /// Best effort: a stale entry for a gone credential is harmless.
    fn forget_use(&mut self, credential_id: &[u8]) {
        if self.uses.remove(&ByteBuf::from(credential_id)).is_some() && !self.keep_uses {
            let _ = save(&mut self.storage, USE_KEY, &self.uses);
        }
    }
}
