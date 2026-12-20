//! Wire-format types for the companion-app -> device HTTP+CBOR push
//! protocol (`POST /api/sync`; see
//! `.planning/decisions/2026-08-11-sync-direction-companion-push.md`).
//!
//! This crate is deliberately pure: serde + ciborium + uuid only, no
//! `bhk-core`, no `firmware`, no `emulator`. Both the `emulator` crate (the
//! device side today) and the future companion app depend on it so the
//! contract is defined exactly once and can't drift between the two ends of
//! the wire. Anything that needs to convert these types into
//! `bhk_core::VaultItem` — the render-layer view model — lives in
//! `emulator` instead, since that's the only crate that sees both
//! `push-protocol` and `bhk-core`.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Wire/storage format for the HTTP+CBOR push protocol (dev-aid + fallback
/// per the sync-source ADR) and the on-disk JSON credential store.
/// Deliberately a distinct type from `bhk_core::VaultItem`: this is what
/// crosses the network/disk boundary, `VaultItem` is what the render layer
/// consumes. The `From<Credential> for VaultItem` conversion lives in
/// `emulator::credentials`, the boundary between the two.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Credential {
    pub id: Uuid,
    pub name: String,           // "GitHub"
    pub username: String,       // "user@example.com"
    pub password: String,       // Plaintext for now
    pub uri: Option<String>,    // "https://github.com"
    pub notes: Option<String>,
    /// Absent from older senders and older stored files.
    #[serde(default)]
    pub passkeys: Vec<Passkey>,
}

/// A passkey of a vault item. `Debug` never prints the private key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passkey {
    #[serde(with = "serde_bytes")]
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    #[serde(with = "serde_bytes")]
    pub user_handle: Vec<u8>,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    pub rp_name: Option<String>,
    /// PKCS#8 DER, P-256.
    #[serde(with = "serde_bytes")]
    pub private_key: Vec<u8>,
    pub discoverable: bool,
    /// 0 means none.
    pub counter: u32,
    /// Unix seconds.
    pub creation_date: Option<u64>,
}

impl std::fmt::Debug for Passkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Passkey")
            .field("rp_id", &self.rp_id)
            .field("user_name", &self.user_name)
            .field("private_key", &"[redacted]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SyncRequest {
    pub credentials: Vec<Credential>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SyncResponse {
    pub status: String,
    pub synced: usize,
    pub total_bytes: usize,
}
