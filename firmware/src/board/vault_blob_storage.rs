//! [`bhk_core::platform::Storage`] for the T-Embed's dedicated raw
//! `vault` data partition (bead `ai-bitwarden-hw-key-46o.3`, Ada's design
//! comment on epic `ai-bitwarden-hw-key-46o`) -- replaces the TEMPORARY
//! "vault blob lives in the shared 64KB `nvs` partition" wiring from
//! bead `ai-bitwarden-hw-key-46o.1` (`board::platform::BoardPlatform`'s
//! `VaultStorage` used to alias `NvsStorage`; see that type's updated doc
//! comment).
//!
//! # Why not NVS
//!
//! `crate::vault_persistence`'s module doc (bead `ai-bitwarden-hw-key-dh9`)
//! measured a large real vault (hundreds of items, or many with long
//! notes) as able to exceed the entire 64KB `nvs` partition -- NVS is a
//! key/value store meant for small settings, with real per-entry/page
//! overhead, not a place for one big blob. This partition is a dedicated
//! 2MB raw region (`partitions.csv`, bead `ai-bitwarden-hw-key-46o.2`)
//! with no such structure, sized with real headroom above any realistic
//! vault size.
//!
//! # Blob framing
//!
//! This module owns turning a payload into "what goes on flash" (erase,
//! then write a word-aligned header+payload) and back; the pure
//! `{magic, version, len, crc32}` header format itself -- including
//! corruption/partial-write handling -- and the choice of what to erase so
//! that no earlier vault bytes survive a rewrite or removal live in the
//! dependency-free, host-unit-tested `vault_blob_framing` crate (see that
//! crate's doc comment for why the split exists and exactly what counts
//! as "corrupt").
//!
//! # Single-blob store
//!
//! This partition holds exactly one value (the synced vault blob, under
//! `crate::vault_persistence::VAULT_STORAGE_KEY`) -- unlike `NvsStorage`,
//! which is a real namespaced key/value store shared by multiple
//! `Storage` keys (settings, and eventually BLE bonds). `get`/`set`/
//! `remove`'s `key` argument is therefore accepted (to satisfy the
//! `Storage` trait) but ignored: whatever key is passed always reads/
//! writes/erases the same underlying blob at partition offset 0. This is
//! safe in practice because `crate::run::run` and `main.rs`'s boot-load
//! are the only callers of `Platform::vault_storage()`, and both always
//! pass `vault_persistence::VAULT_STORAGE_KEY` -- see
//! `bhk_core::platform::Platform::vault_storage`'s doc comment.
//!
//! # No A/B buffering (`PoC` scope, per Ada's design)
//!
//! `set` erases-then-writes in place. A power loss between the erase and
//! the write completing leaves the partition either fully erased (reads
//! back as `0xFF`, `vault_blob_framing::BlobHeader::decode` correctly
//! rejects it) or partially written (the CRC check in `get` catches it).
//! Either way [`VaultBlobStorage::scrub_if_invalid`] erases the remains at
//! the next boot, `get` returns `None`, and `bhk_core::vault_persistence::
//! load`'s existing graceful fallback (start empty, re-sync) takes over
//! -- exactly the behavior Ada's design calls out as acceptable for this
//! `PoC`, at the cost of losing whatever was persisted before the
//! interrupted write (never silent corruption of a stale-but-valid
//! blob, since the old header/payload is erased before the new one is
//! written).
//!
//! # Hardware-gated
//!
//! This **builds and links** for `xtensa-esp32s3-espidf` and its framing
//! logic is host-unit-tested (`vault_blob_framing`'s test suite), but the
//! `esp_partition_*` calls themselves (via `esp_idf_svc::partition::
//! EspPartition`) have not run against a real T-Embed -- verifying a
//! real large-vault sync survives a reboot, and that a power-loss-mid-
//! write boots empty and re-syncs, is the orchestrator's/Andreas's job on
//! real hardware (see this bead's dispatch).

use std::cell::RefCell;
use std::time::Instant;

use bhk_core::platform::Storage;
use esp_idf_svc::partition::EspPartition;
use esp_idf_svc::sys::EspError;
use vault_blob_framing::{encode_blob, erase_for_rewrite, read_blob, scrub_if_invalid, Flash, Scrub, HEADER_LEN};

/// Errors from [`VaultBlobStorage::new`]/[`VaultBlobStorage::set`]/
/// [`VaultBlobStorage::remove`]. `Storage::get` can't report errors (the
/// core trait returns a bare `Option`, not a `Result` -- frozen in W1),
/// so a failed or corrupt read is logged and treated as "absent" instead
/// (see this module's doc comment); this type only covers the fallible
/// constructor and write paths.
#[derive(Debug)]
#[allow(dead_code)]
pub enum VaultBlobStorageError {
    /// No partition labeled `"vault"` was found in the flashed partition
    /// table -- almost certainly a build from before bead
    /// `ai-bitwarden-hw-key-46o.2`'s `partitions.csv` entry, or hardware
    /// still running a stale, previously-flashed table (custom partition
    /// tables are only applied by actually re-flashing, not by a code
    /// update alone).
    PartitionNotFound,
    /// `value`'s length (plus the fixed framing header) exceeds the
    /// partition's usable capacity.
    TooLarge { value_len: usize, capacity: usize },
    /// An underlying `esp_partition_*` find/read/write/erase call failed.
    Esp(EspError),
}

impl From<EspError> for VaultBlobStorageError {
    fn from(e: EspError) -> Self {
        Self::Esp(e)
    }
}

/// Opaque-blob storage backed by the dedicated raw `vault` data partition
/// -- see this module's doc comment.
pub struct VaultBlobStorage {
    /// `RefCell`, not a plain field: `esp_idf_svc::partition::EspPartition
    /// ::read/write/erase` all take `&mut self`, but `bhk_core::platform::
    /// Storage::get` is `&self` (frozen in W1, matching every other
    /// `Storage` impl's read path) -- interior mutability is the only way
    /// to satisfy both without changing the core trait. Single-threaded
    /// use only (this is a `!Sync`-in-practice board adapter driven from
    /// one run loop, exactly like every other `board::` type), so the
    /// `RefCell`'s runtime borrow check can never actually panic here.
    partition: RefCell<EspPartition>,
    /// `EspPartition::size()`, cached at construction (it's an immutable
    /// property of the flashed partition table, not something that can
    /// change at runtime) so `get`/`set` don't need a borrow just to read
    /// it.
    capacity: usize,
}

impl VaultBlobStorage {
    /// The `partitions.csv` label this adapter opens (bead
    /// `ai-bitwarden-hw-key-46o.2`). Found by label, not by type/subtype,
    /// so this stays correct even if the table gains other custom data
    /// partitions later.
    const LABEL: &'static str = "vault";

    /// Opens the `vault` partition.
    ///
    /// # Safety invariant (not enforced by the type system)
    ///
    /// `EspPartition::new`'s own contract requires that only one
    /// `EspPartition` ever wraps a given label at a time. This crate
    /// upholds that by construction: `main.rs` calls this exactly once
    /// per boot and hands the result into `BoardPlatform`, which never
    /// re-opens the label anywhere else -- there is no safe way to
    /// express "at most one caller, ever" in this constructor's own
    /// signature, so this is documented rather than type-checked, the
    /// same way `NvsStorage::new`'s "the default NVS partition is already
    /// taken elsewhere" failure mode is documented rather than prevented.
    ///
    /// # Errors
    ///
    /// Returns [`VaultBlobStorageError::PartitionNotFound`] if no
    /// partition named `"vault"` exists in the flashed partition table,
    /// or [`VaultBlobStorageError::Esp`] if the underlying ESP-IDF lookup
    /// call fails.
    pub fn new() -> Result<Self, VaultBlobStorageError> {
        // SAFETY: see this fn's doc comment -- exactly one `VaultBlobStorage`
        // (hence exactly one `EspPartition` for this label) is ever
        // constructed, by `main.rs`, once per boot.
        let partition = unsafe { EspPartition::new(Self::LABEL) }?.ok_or(VaultBlobStorageError::PartitionNotFound)?;
        let capacity = partition.size();
        Ok(Self { partition: RefCell::new(partition), capacity })
    }

    /// Usable payload capacity: the partition's total size minus the
    /// fixed framing header ([`HEADER_LEN`]).
    fn usable_capacity(&self) -> usize {
        self.capacity.saturating_sub(HEADER_LEN)
    }

    /// Erases whatever an interrupted save or removal left in the partition
    /// if it holds no valid blob (see [`scrub_if_invalid`]). Meant to run
    /// once at boot. With no valid blob this reads the whole partition.
    ///
    /// # Errors
    ///
    /// Returns [`VaultBlobStorageError::Esp`] if a read or erase fails. A
    /// failure to read the blob itself erases nothing.
    pub fn scrub_if_invalid(&mut self) -> Result<Scrub, VaultBlobStorageError> {
        let partition = self.partition.get_mut();
        Ok(scrub_if_invalid(&mut PartitionFlash { partition, capacity: self.capacity })?)
    }
}

/// [`Flash`] over the `vault` partition.
struct PartitionFlash<'a> {
    partition: &'a mut EspPartition,
    capacity: usize,
}

impl Flash for PartitionFlash<'_> {
    type Error = EspError;

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn erase_size(&self) -> usize {
        self.partition.erase_size()
    }

    fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.partition.read(offset, buf)
    }

    fn erase(&mut self, offset: usize, len: usize) -> Result<(), Self::Error> {
        self.partition.erase(offset, len)
    }
}

impl Storage for VaultBlobStorage {
    type Error = VaultBlobStorageError;

    /// Ignores `key` -- see this module's doc comment ("Single-blob
    /// store"). Returns `None` for a never-written partition (freshly
    /// erased flash), a header from a different format/version, or a
    /// payload that fails length/CRC validation (a partial write from a
    /// power loss mid-`set`) -- all three look identical to callers,
    /// matching `vault_blob_framing`'s own "corrupt looks like absent"
    /// design (see that crate's doc comment).
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let _ = key;
        let mut partition = self.partition.borrow_mut();

        match read_blob(&mut PartitionFlash { partition: &mut partition, capacity: self.capacity }) {
            Ok(payload) => payload,
            Err(e) => {
                log::warn!("VaultBlobStorage::get: read failed: {e:?}");
                None
            }
        }
    }

    /// Ignores `key` -- see this module's doc comment ("Single-blob
    /// store"). Erases the sectors the new framed blob needs plus any later
    /// sector that is not blank (see [`erase_for_rewrite`]), then writes
    /// the header+payload in one call. See the module doc comment's "No A/B
    /// buffering" section for what happens if power is lost mid-call.
    ///
    /// # Errors
    ///
    /// Returns [`VaultBlobStorageError::TooLarge`] if `value` doesn't fit
    /// in the partition's usable capacity, or
    /// [`VaultBlobStorageError::Esp`] if the underlying erase/write call
    /// fails.
    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
        let _ = key;

        let usable = self.usable_capacity();
        if value.len() > usable {
            return Err(VaultBlobStorageError::TooLarge { value_len: value.len(), capacity: usable });
        }

        let mut framed = encode_blob(&value);
        // Word-align the total write length (`EspPartition::write`'s
        // documented write-alignment expectation) by padding with zero
        // bytes at the end. Safe: `get` above only ever reads back
        // exactly `HEADER_LEN + header.len` bytes (`header.len` is the
        // UNPADDED payload length `encode_blob` recorded), so this
        // trailing padding is never observed by any reader.
        while framed.len() % 4 != 0 {
            framed.push(0);
        }

        let mut partition = self.partition.borrow_mut();

        let started = Instant::now();
        erase_for_rewrite(&mut PartitionFlash { partition: &mut partition, capacity: self.capacity }, framed.len())?;
        partition.write(0, &framed)?;
        log::info!("VaultBlobStorage::set: wrote {} bytes in {} ms", framed.len(), started.elapsed().as_millis());

        Ok(())
    }

    /// Ignores `key` -- see this module's doc comment ("Single-blob
    /// store"). Overrides `Storage::remove`'s default ("overwrite with an
    /// empty blob") to erase every non-blank sector of the partition (see
    /// [`erase_for_rewrite`]), so no plaintext from any earlier blob stays
    /// in flash and a later `get` sees a bad magic (erased flash) rather
    /// than a validly-framed empty payload -- mirrors `NvsStorage::remove`'s same override for
    /// the same "actually free the slot" reasoning, though here there's
    /// only ever one slot to free.
    ///
    /// # Errors
    ///
    /// Returns [`VaultBlobStorageError::Esp`] if the underlying erase
    /// call fails.
    fn remove(&mut self, key: &str) -> Result<(), Self::Error> {
        let _ = key;
        let mut partition = self.partition.borrow_mut();
        erase_for_rewrite(&mut PartitionFlash { partition: &mut partition, capacity: self.capacity }, 0)?;
        Ok(())
    }
}
