use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A credential as presented to the UI/render layer.
///
/// `VaultItem` is a view-model: it's the projection any `SyncSource` yields
/// to the app core, deliberately decoupled from:
/// - the push-CBOR wire format (`Credential`/`SyncRequest`/`SyncResponse`,
///   which live in `emulator` as an implementation detail of the dev-aid
///   HTTP push protocol), and
/// - any future Bitwarden SDK type (`Cipher` etc.), should on-device SDK
///   sync ever be revived.
///
/// Field shape mirrors the former `credentials::Credential` type 1:1 for
/// now (this bead is a structural migration, not a data-model redesign);
/// future `SyncSource` work may reshape this independently of the wire
/// format on either side.
///
/// `Serialize`/`Deserialize` (bead `ai-bitwarden-hw-key-dh9`) are for
/// `crate::vault_persistence`'s own plaintext CBOR encoding of this exact
/// type via the `Storage` trait -- deliberately still not the push-CBOR
/// wire format (`push_protocol::Credential` keeps its own, separate
/// derive), so persistence stays decoupled from the wire contract exactly
/// as this doc comment already requires views to be.
///
/// See: .planning/decisions/2026-08-11-sync-source-abstraction.md
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultItem {
    pub id: Uuid,
    pub name: String,
    pub username: String,
    pub password: String,
    pub uri: Option<String>,
    pub notes: Option<String>,
    /// Absent in vaults persisted before passkeys existed.
    #[serde(default)]
    pub passkeys: Vec<VaultPasskey>,
}

/// A passkey of a vault item: the fields `fido_core`'s credential record
/// needs from the vault. `Debug` never prints the private key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPasskey {
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    pub user_handle: Vec<u8>,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    pub rp_name: Option<String>,
    /// PKCS#8 DER, P-256.
    pub private_key: Vec<u8>,
    pub discoverable: bool,
    /// 0 means none.
    pub counter: u32,
    /// Unix seconds.
    pub creation_date: Option<u64>,
}

impl std::fmt::Debug for VaultPasskey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultPasskey")
            .field("rp_id", &self.rp_id)
            .field("user_name", &self.user_name)
            .field("private_key", &"[redacted]")
            .finish_non_exhaustive()
    }
}
