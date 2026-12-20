//! [`SerialSyncSource`]: the `bhk_core::SyncSource` implementation for the
//! USB-Serial/JTAG link, a structural clone of
//! `emulator::desktop::PushSyncSource` for the HTTP+CBOR push model.
//!
//! Wraps the `Arc<Mutex<Vec<Credential>>>` a `SerialSyncReceiver` hands out
//! via [`crate::SerialSyncReceiver::vault_ref`]. It does not talk to the
//! serial link or `device_link` itself -- `SerialSyncReceiver::feed` already
//! owns that job (byte decoding, framing, chunk reassembly, verification)
//! and only ever swaps this shared handle once a sync has been fully
//! verified. `SerialSyncSource` is a thin adapter that turns "give me
//! whatever the host most recently successfully synced" into the
//! `SyncSource::sync() -> Vec<VaultItem>` shape the app core expects, doing
//! the `Credential -> VaultItem` conversion at the boundary -- the same
//! `push_protocol::Credential -> bhk_core::VaultItem` split
//! `emulator::credentials::ToVaultItem` already establishes, just
//! re-implemented here rather than depended on directly: `emulator` is a
//! desktop/host-only crate (minifb, `tiny_http`), and this crate must stay
//! buildable on the xtensa firmware target too, so it cannot depend on
//! `emulator` to reuse that conversion.
//!
//! `sync()` never actually fails today (reading a shared `Vec` behind a
//! `Mutex` has no failure mode other than a poisoned lock, which would
//! indicate a prior panic elsewhere and is not something this type can
//! meaningfully recover from), so `Error = Infallible` -- mirroring
//! `PushSyncSource` exactly.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use bhk_core::{SyncSource, VaultItem, VaultPasskey};
use push_protocol::{Credential, Passkey};

fn to_vault_item(credential: &Credential) -> VaultItem {
    VaultItem {
        id: credential.id,
        name: credential.name.clone(),
        username: credential.username.clone(),
        password: credential.password.clone(),
        uri: credential.uri.clone(),
        notes: credential.notes.clone(),
        passkeys: credential.passkeys.iter().map(to_vault_passkey).collect(),
    }
}

fn to_vault_passkey(passkey: &Passkey) -> VaultPasskey {
    VaultPasskey {
        credential_id: passkey.credential_id.clone(),
        rp_id: passkey.rp_id.clone(),
        user_handle: passkey.user_handle.clone(),
        user_name: passkey.user_name.clone(),
        user_display_name: passkey.user_display_name.clone(),
        rp_name: passkey.rp_name.clone(),
        private_key: passkey.private_key.clone(),
        discoverable: passkey.discoverable,
        counter: passkey.counter,
        creation_date: passkey.creation_date,
    }
}

/// `bhk_core::SyncSource` over whatever a `SerialSyncReceiver` most recently
/// swapped into the shared vault handle.
pub struct SerialSyncSource {
    vault: Arc<Mutex<Vec<Credential>>>,
}

impl SerialSyncSource {
    /// Wraps the shared vault handle a `SerialSyncReceiver` hands out via
    /// `SerialSyncReceiver::vault_ref()`. Cloning the `Arc` here means this
    /// source always sees the latest successfully-synced credentials, even
    /// ones that land after construction (the receiver writes into the same
    /// `Mutex` as new syncs complete).
    #[must_use]
    pub fn new(vault: Arc<Mutex<Vec<Credential>>>) -> Self {
        Self { vault }
    }
}

impl SyncSource for SerialSyncSource {
    type Error = Infallible;

    fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
        let credentials = self.vault.lock().unwrap();
        Ok(credentials.iter().map(to_vault_item).collect())
    }

    // Also the receiver's buffer, which is this same handle. Only a completed
    // transfer writes to it again.
    fn clear(&mut self) {
        self.vault.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn clear_empties_the_shared_buffer_until_it_is_written_again() {
        // The handle a receiver is seeded through and pushes into.
        let shared = Arc::new(Mutex::new(vec![credential("GitHub")]));
        let mut source = SerialSyncSource::new(shared.clone());

        source.clear();

        assert!(source.sync().unwrap().is_empty());
        assert!(shared.lock().unwrap().is_empty());
        shared.lock().unwrap().push(credential("Pushed"));
        assert_eq!(source.sync().unwrap().len(), 1);
    }

    fn credential(name: &str) -> Credential {
        Credential {
            id: Uuid::new_v4(),
            name: name.to_string(),
            username: "user@example.com".to_string(),
            password: "hunter2".to_string(),
            uri: Some("https://example.com".to_string()),
            notes: None,
            passkeys: Vec::new(),
        }
    }

    #[test]
    fn sync_returns_empty_vec_when_nothing_has_been_synced_yet() {
        let mut source = SerialSyncSource::new(Arc::new(Mutex::new(Vec::new())));

        let items = source.sync().unwrap();

        assert!(items.is_empty());
    }

    #[test]
    fn sync_reflects_credentials_synced_after_construction() {
        // The whole point of holding an `Arc` rather than a snapshot `Vec`:
        // a `SerialSyncReceiver::feed` call landing after construction (a
        // later successful sync) must be visible on the next `sync()` call
        // without reconstructing the source.
        let shared = Arc::new(Mutex::new(Vec::new()));
        let mut source = SerialSyncSource::new(shared.clone());

        assert!(source.sync().unwrap().is_empty());

        shared.lock().unwrap().push(credential("Newly Synced"));

        let items = source.sync().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Newly Synced");
    }

    #[test]
    fn sync_maps_all_credential_fields_onto_the_vault_item_view_model() {
        let cred = Credential {
            id: Uuid::new_v4(),
            name: "GitHub".to_string(),
            username: "octocat".to_string(),
            password: "s3cr3t".to_string(),
            uri: Some("https://github.com".to_string()),
            notes: Some("work account".to_string()),
            passkeys: Vec::new(),
        };
        let expected_id = cred.id;
        let mut source = SerialSyncSource::new(Arc::new(Mutex::new(vec![cred])));

        let items = source.sync().unwrap();

        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.id, expected_id);
        assert_eq!(item.name, "GitHub");
        assert_eq!(item.username, "octocat");
        assert_eq!(item.password, "s3cr3t");
        assert_eq!(item.uri, Some("https://github.com".to_string()));
        assert_eq!(item.notes, Some("work account".to_string()));
    }
}
