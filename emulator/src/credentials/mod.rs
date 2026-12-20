//! The `bhk_core::VaultItem` conversion boundary for the push-protocol wire
//! types (`push_protocol::Credential`, see the `push-protocol` crate). This
//! impl deliberately lives here rather than in `push-protocol` itself:
//! `push-protocol` is a pure wire crate with no `bhk-core` dependency
//! (shared, unmodified, with the future companion app), while `emulator` is
//! the one crate that sees both `push-protocol` and `bhk-core` and can
//! bridge them.
//!
//! This can't be a `std::convert::From`/`Into` impl: with `Credential` now
//! defined in `push-protocol` and `VaultItem` in `bhk-core`, both types are
//! foreign to `emulator`, so `impl From<Credential> for VaultItem` here
//! would violate Rust's orphan rule (a foreign trait needs at least one
//! locally-defined type in the impl). `ToVaultItem` below is a trait
//! defined *in this crate*, so implementing it for the foreign `Credential`
//! type is legal.

use bhk_core::{VaultItem, VaultPasskey};
use push_protocol::{Credential, Passkey};

pub trait ToVaultItem {
    fn to_vault_item(&self) -> VaultItem;
}

impl ToVaultItem for Credential {
    fn to_vault_item(&self) -> VaultItem {
        VaultItem {
            id: self.id,
            name: self.name.clone(),
            username: self.username.clone(),
            password: self.password.clone(),
            uri: self.uri.clone(),
            notes: self.notes.clone(),
            passkeys: self.passkeys.iter().map(to_vault_passkey).collect(),
        }
    }
}

/// The reverse of [`ToVaultItem::to_vault_item`]: `VaultItem ->
/// Credential`. Added for bead `ai-bitwarden-hw-key-dh9`, whose only
/// caller is `main.rs`'s boot-time seeding of `SyncServer`'s shared
/// credential handle from `bhk_core::vault_persistence::load` (converting
/// the persisted, platform-agnostic `VaultItem`s back into the wire/
/// dev-aid-storage `Credential` shape `PushSyncSource`/`SyncServer`
/// operate on) -- see that module's doc comment ("Boot-seeding, not just
/// `App::new`'s `initial_items`") for why this seeding step exists at
/// all. A free function, not a second trait impl, since `From`/`Into`
/// between two foreign types would violate the orphan rule the same way
/// `ToVaultItem`'s own doc comment explains for the opposite direction.
#[must_use]
pub fn vault_item_to_credential(item: &VaultItem) -> Credential {
    Credential {
        id: item.id,
        name: item.name.clone(),
        username: item.username.clone(),
        password: item.password.clone(),
        uri: item.uri.clone(),
        notes: item.notes.clone(),
        passkeys: item.passkeys.iter().map(to_wire_passkey).collect(),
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

fn to_wire_passkey(passkey: &VaultPasskey) -> Passkey {
    Passkey {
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

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn vault_item_to_credential_round_trips_through_to_vault_item() {
        let item = VaultItem {
            id: Uuid::new_v4(),
            name: "GitHub".to_string(),
            username: "octocat".to_string(),
            password: "s3cr3t".to_string(),
            uri: Some("https://github.com".to_string()),
            notes: Some("work account".to_string()),
            passkeys: vec![VaultPasskey {
                credential_id: vec![1; 16],
                rp_id: "github.com".to_string(),
                user_handle: vec![2; 8],
                user_name: Some("octocat".to_string()),
                user_display_name: None,
                rp_name: Some("GitHub".to_string()),
                private_key: vec![3; 32],
                discoverable: true,
                counter: 7,
                creation_date: Some(1_700_000_000),
            }],
        };

        let credential = vault_item_to_credential(&item);
        let round_tripped = credential.to_vault_item();

        assert_eq!(round_tripped, item);
    }
}
