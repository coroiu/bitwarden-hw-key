//! Plaintext CBOR persistence of the synced vault to whatever `Storage`
//! the platform provides (NVS on firmware, a JSON-wrapped blob file on the
//! emulator) -- so the vault survives a reboot (including, eventually,
//! deep sleep's cold-boot wake, once bead `ai-bitwarden-hw-key-194`'s
//! `DEEP_SLEEP_ARMED` flips) without forcing a re-sync. Mirrors
//! `crate::power::IdlePowerSetting`'s "one `Storage`-trait key, load once
//! at boot, save on change" pattern.
//!
//! # Plaintext, deliberately (bead `ai-bitwarden-hw-key-dh9`)
//!
//! Andreas's decision (2026-08-19, logged on that bead): plaintext, not
//! ESP32-S3 hardware-encrypted NVS. Hardware-encrypted NVS auto-decrypts
//! with an eFuse key at runtime with no user secret involved, so it does
//! not meaningfully change the threat model versus plaintext -- anyone
//! with physical access to an *unlocked* device can already autofill
//! every credential regardless of at-rest encryption. The real security
//! boundary is a user PIN/passphrase gating both decryption and autofill,
//! deferred to bead `ai-bitwarden-hw-key-vpq`. Do not "fix" this file to
//! add encryption without revisiting that decision.
//!
//! # Boot-seeding, not just `App::new`'s `initial_items`
//!
//! Loading this module's persisted vault and handing it to `App::new` as
//! `initial_items` is NOT enough on its own: `crate::run::run` calls
//! `App::step`, which re-pulls from `SyncSource::sync()`, every single
//! loop iteration (including the very first one) -- see that module's
//! doc comment. A `SyncSource` whose own backing store (the
//! `Arc<Mutex<Vec<Credential>>>` `PushSyncSource`/`SerialSyncSource` wrap)
//! starts empty would report "0 items" on that very first `step`, which
//! `VaultStore` would honestly interpret as a real, intentional resync to
//! empty -- silently wiping the just-loaded persisted vault (and, via
//! `crate::run::run`'s own persistence hook below, immediately erasing
//! the persisted blob too). Firmware's and the emulator's `main.rs` must
//! seed their `SyncSource`'s backing store from this module's [`load`]
//! *before* the first `sync()`/`app.step` call, not just pass the loaded
//! items to `App::new`.
//!
//! # Where saving happens
//!
//! `crate::run::run` calls [`save`] whenever `App::step` reports the item
//! set actually changed (not on every frame -- `SyncSource::sync()` is
//! polled every frame per its own doc comment, so persisting on every
//! call would hammer flash for no reason and, on real NVS, wear it out).
//!
//! # NVS sizing (measured 2026-08-19, bead `ai-bitwarden-hw-key-dh9`)
//!
//! The firmware NVS partition is 64KB total (`partitions.csv`), shared
//! with `power::IdlePowerSetting` (1 byte) and, once bead
//! `ai-bitwarden-hw-key-gty.10` lands, NimBLE's own bond/LTK records.
//! Measured CBOR size for synthetic `VaultItem` vaults with realistic
//! field lengths (short name/username/password/URI, no notes): **~155
//! bytes/item**, e.g. 100 items -> ~15.5KB, 200 items -> ~31KB. That fits
//! comfortably within the partition with room for the other keys, for
//! vault sizes in the "tens to ~150 items" range this bead's dispatch
//! called "realistic". With heavier field content (long names/usernames,
//! and every item's `notes` populated with a sentence), the size roughly
//! doubles to **~300 bytes/item** -- 100 items -> ~30KB, 300 items ->
//! ~90KB, which **exceeds the entire 64KB partition on its own**. NVS's
//! actual usable capacity is somewhat below the raw 64KB besides (one
//! page reserved, plus per-entry bookkeeping overhead for blobs spanning
//! multiple 32-byte slots across 4KB pages), so the real ceiling is
//! tighter than the raw byte count suggests.
//!
//! **Conclusion, reported rather than silently shipped:** this
//! implementation is correct and safe for the vault sizes realistic for
//! this project today, but a large vault (several hundred items, or
//! many items with long notes) can exceed the partition. If/when real
//! usage approaches that range, bump the `nvs` partition in
//! `partitions.csv` (16MB of flash is available, per that file's own
//! comment) or move the vault blob to a dedicated data partition --
//! do not treat 64KB as a hard ceiling this module silently assumes is
//! always enough.

use std::cell::RefCell;

use crate::platform::Storage;
use crate::vault_item::VaultItem;
use crate::vault_store::VaultStore;

/// `Storage` key the vault blob persists under. 5 ASCII bytes, comfortably
/// under NVS's 15-byte key limit (see
/// `crate::power::IdlePowerSetting::STORAGE_KEY`'s doc comment for the
/// same constraint).
pub const VAULT_STORAGE_KEY: &str = "vault";

/// Errors from [`save`]: either the CBOR encode itself failed, or the
/// underlying `Storage::set` write failed.
#[derive(Debug)]
pub enum SaveError<E> {
    /// `ciborium` failed to encode the item list. `VaultItem` has no
    /// custom `Serialize` impl and no field type that can fail to encode
    /// (strings, `Option<String>`, `Uuid`), and writing into an in-memory
    /// `Vec<u8>` can't realistically hit a real I/O error either -- so
    /// this is not expected to be reachable in practice. Kept as a real
    /// error variant (rather than an `expect`/`panic!`) because encoding
    /// still goes through a fallible `ciborium` API and a silent
    /// data-loss panic on a persistence path is worse than a propagated
    /// error. The inner type is `std::io::Error`, not e.g. `Infallible`:
    /// with `ciborium`'s `std` feature enabled (as it is workspace-wide
    /// here), `Vec<u8>`'s `ciborium_io::Write` impl comes from ciborium's
    /// blanket-over-`std::io::Write` impl, not its `no_std`-only native
    /// one -- so `io::Error` is the real type `into_writer` reports below,
    /// even though a `Vec<u8>` write can't practically fail.
    Encode(ciborium::ser::Error<std::io::Error>),
    /// The underlying `Storage::set` write failed (e.g. an NVS write
    /// failure on real hardware, or a filesystem error on host).
    Storage(E),
}

impl<E: std::fmt::Display> std::fmt::Display for SaveError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Encode(e) => write!(f, "failed to CBOR-encode vault for persistence: {e}"),
            SaveError::Storage(e) => write!(f, "failed to persist vault to storage: {e}"),
        }
    }
}

/// Loads the persisted vault from `storage`, decoding it as CBOR.
///
/// Mirrors `IdlePowerSetting::load`'s forgiving contract: a missing key,
/// an empty blob (as [`clear_all`] leaves via `Storage::remove`'s default
/// implementation, or an implementation choosing to write one instead of
/// truly deleting), or a blob that fails to CBOR-decode as `Vec<VaultItem>`
/// (corrupt data, or a foreign/legacy value under this key) is treated
/// the same as "nothing persisted yet" -- an empty vault -- never a hard
/// error. There is nothing sensible to propagate a decode error into at
/// boot: the caller has no fallback data source better than "start empty
/// and wait for the next real sync."
#[must_use]
pub fn load<S: Storage>(storage: &S) -> Vec<VaultItem> {
    let Some(bytes) = storage.get(VAULT_STORAGE_KEY) else {
        return Vec::new();
    };
    if bytes.is_empty() {
        return Vec::new();
    }
    ciborium::de::from_reader(bytes.as_slice()).unwrap_or_else(|error| {
        log::warn!(
            "vault_persistence::load: stored vault under {VAULT_STORAGE_KEY:?} failed to decode ({error:?}), starting empty"
        );
        Vec::new()
    })
}

/// Persists `items` as a plaintext CBOR blob under [`VAULT_STORAGE_KEY`],
/// unconditionally overwriting whatever was there before (a fresh sync
/// replaces the persisted set -- there is no incremental/merge story).
/// Called by `crate::run::run` whenever `App::step` reports the vault's
/// item set changed (see the module doc); safe to call more often (e.g.
/// directly, from a test) -- it's a plain overwrite either way.
///
/// # Errors
///
/// See [`SaveError`].
pub fn save<S: Storage>(storage: &mut S, items: &[VaultItem]) -> Result<(), SaveError<S::Error>> {
    let mut bytes = Vec::new();
    ciborium::ser::into_writer(items, &mut bytes).map_err(SaveError::Encode)?;
    storage.set(VAULT_STORAGE_KEY, bytes).map_err(SaveError::Storage)
}

/// Wipes the persisted vault: clears `store`'s in-RAM items (via
/// [`VaultStore::clear`]) and removes [`VAULT_STORAGE_KEY`] from
/// `storage`. The future Settings-screen "clear all items" action (a
/// separate, later bead -- see `ai-bitwarden-hw-key-dh9`'s scope note) is
/// expected to call this directly; it is **not** wired to any UI, `App`,
/// or `run` loop yet.
///
/// # Errors
///
/// Returns `S::Error` if the underlying `Storage::remove` fails. The
/// in-RAM store is cleared regardless of whether this returns `Ok` --
/// there is no sensible partial-failure story where the UI-visible state
/// stays out of sync with "the user asked to clear everything" just
/// because the flash write failed; a caller that wants to surface that
/// failure can still inspect the `Result`.
pub fn clear_all<S: Storage>(store: &RefCell<VaultStore>, storage: &mut S) -> Result<(), S::Error> {
    store.borrow_mut().clear();
    storage.remove(VAULT_STORAGE_KEY)
}

/// A vault store that keeps nothing: every save is dropped and nothing is ever
/// loaded. For builds that must not read or write the stored vault.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPersistence;

impl Storage for NoPersistence {
    type Error = std::convert::Infallible;

    fn get(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }

    fn set(&mut self, _key: &str, _value: Vec<u8>) -> Result<(), Self::Error> {
        Ok(())
    }

    fn remove(&mut self, _key: &str) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use uuid::Uuid;

    #[test]
    fn no_persistence_never_hands_anything_back() {
        let mut storage = NoPersistence;
        storage.set(VAULT_STORAGE_KEY, vec![1, 2, 3]).unwrap();
        assert_eq!(storage.get(VAULT_STORAGE_KEY), None);
        assert!(load(&storage).is_empty());
    }

    /// A minimal, fully-in-memory `Storage` double whose `remove` is a
    /// REAL `HashMap` removal (unlike the trait's default "overwrite with
    /// an empty blob" implementation) -- so `clear_all_...`'s test below
    /// can assert the key is truly gone (`get` returns `None`), not just
    /// logically empty, exactly mirroring `FileStorage`/`NvsStorage`'s
    /// real overrides.
    #[derive(Default)]
    struct StubStorage {
        entries: HashMap<String, Vec<u8>>,
    }
    impl Storage for StubStorage {
        type Error = std::convert::Infallible;
        fn get(&self, key: &str) -> Option<Vec<u8>> {
            self.entries.get(key).cloned()
        }
        fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
            self.entries.insert(key.to_string(), value);
            Ok(())
        }
        fn remove(&mut self, key: &str) -> Result<(), Self::Error> {
            self.entries.remove(key);
            Ok(())
        }
    }

    fn item(name: &str) -> VaultItem {
        VaultItem {
            id: Uuid::new_v4(),
            name: name.to_string(),
            username: format!("{name}-user@example.com"),
            password: "hunter2".to_string(),
            uri: Some(format!("https://{name}.example.com")),
            notes: None,
            passkeys: Vec::new(),
        }
    }

    #[test]
    fn load_with_nothing_persisted_yet_returns_an_empty_vault() {
        let storage = StubStorage::default();
        assert!(load(&storage).is_empty());
    }

    #[test]
    fn save_then_load_round_trips_the_exact_items() {
        let mut storage = StubStorage::default();
        let items = vec![item("GitHub"), item("Gmail")];

        save(&mut storage, &items).unwrap();
        let loaded = load(&storage);

        assert_eq!(loaded, items);
    }

    #[test]
    fn save_then_load_round_trips_a_realistic_many_item_vault() {
        // Not just a 2-item smoke test: proves the encode/decode path
        // holds up at a size in the ballpark of a real vault (see the
        // bead's NVS-sizing concern, addressed separately/empirically,
        // not by this test -- this only proves round-trip correctness at
        // scale, not that it fits in 64KB of NVS).
        let mut storage = StubStorage::default();
        let items: Vec<VaultItem> = (0..100).map(|i| item(&format!("Service{i}"))).collect();

        save(&mut storage, &items).unwrap();
        let loaded = load(&storage);

        assert_eq!(loaded, items);
    }

    #[test]
    fn save_then_load_round_trips_an_empty_vault() {
        let mut storage = StubStorage::default();

        save(&mut storage, &[]).unwrap();

        assert!(load(&storage).is_empty());
    }

    #[test]
    fn load_with_corrupt_bytes_under_the_key_falls_back_to_empty_rather_than_erroring() {
        let mut storage = StubStorage::default();
        storage.set(VAULT_STORAGE_KEY, vec![0xFF, 0xFF, 0xFF]).unwrap();

        assert!(load(&storage).is_empty());
    }

    #[test]
    fn a_fresh_sync_replaces_the_previously_persisted_set() {
        let mut storage = StubStorage::default();
        save(&mut storage, &[item("Old")]).unwrap();

        save(&mut storage, &[item("New")]).unwrap();
        let loaded = load(&storage);

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "New");
    }

    #[test]
    fn boot_loading_a_previously_persisted_vault_makes_it_immediately_available() {
        // Simulates a reboot: one `storage` "session" saves, then a
        // fresh `load` call (as boot code makes, with no sync having run
        // yet this boot) sees exactly what was persisted.
        let mut storage = StubStorage::default();
        let items = vec![item("Persisted")];
        save(&mut storage, &items).unwrap();

        let loaded_at_boot = load(&storage);

        assert_eq!(loaded_at_boot, items);
    }

    #[test]
    fn clear_all_empties_the_in_ram_store_and_removes_the_storage_key() {
        let mut storage = StubStorage::default();
        let store = RefCell::new(VaultStore::new());
        let items = vec![item("GitHub")];
        store.borrow_mut().apply_sync_ok(items.clone());
        save(&mut storage, &items).unwrap();

        clear_all(&store, &mut storage).unwrap();

        assert!(store.borrow().items().is_empty(), "the in-RAM store must be emptied");
        assert_eq!(storage.get(VAULT_STORAGE_KEY), None, "the storage key must be gone, not just empty");
        // And a subsequent boot-style load must honestly report empty too.
        assert!(load(&storage).is_empty());
    }

    #[test]
    fn clear_all_on_an_already_empty_store_and_storage_is_a_harmless_no_op() {
        let mut storage = StubStorage::default();
        let store = RefCell::new(VaultStore::new());

        clear_all(&store, &mut storage).unwrap();

        assert!(store.borrow().items().is_empty());
        assert_eq!(storage.get(VAULT_STORAGE_KEY), None);
    }
}
