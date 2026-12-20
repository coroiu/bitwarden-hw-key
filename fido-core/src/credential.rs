//! The credential model, shared by device-created and vault-sourced passkeys.

use p256::ecdsa::SigningKey;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where a credential lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// Created on this device and persisted in its own store.
    Device,
    /// Pushed from the Bitwarden vault; read-only on the device.
    Vault {
        /// The vault item the passkey belongs to.
        item_id: Option<String>,
    },
}

/// Signature algorithm. Only ES256 exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Algorithm {
    Es256,
}

/// Why private key bytes could not be used. Carries no key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyError;

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not a PKCS#8 P-256 private key")
    }
}

impl std::error::Error for KeyError {}

/// A P-256 private key as PKCS#8 DER. `Debug` never prints the bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PrivateKey(#[serde(with = "serde_bytes")] Vec<u8>);

impl PrivateKey {
    /// Wraps DER bytes as they are; [`Self::signing_key`] validates them.
    #[must_use]
    pub fn from_pkcs8_der(der: Vec<u8>) -> Self {
        Self(der)
    }

    /// # Errors
    ///
    /// Returns [`KeyError`] if the key cannot be encoded.
    pub fn from_signing_key(key: &SigningKey) -> Result<Self, KeyError> {
        let der = p256::SecretKey::from(key)
            .to_pkcs8_der()
            .map_err(|_| KeyError)?;
        Ok(Self(der.as_bytes().to_vec()))
    }

    /// # Errors
    ///
    /// Returns [`KeyError`] if the bytes are not a PKCS#8 P-256 key.
    pub fn signing_key(&self) -> Result<SigningKey, KeyError> {
        p256::SecretKey::from_pkcs8_der(&self.0)
            .map(SigningKey::from)
            .map_err(|_| KeyError)
    }
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateKey([redacted])")
    }
}

/// Longest user name, user display name and relying party name that is stored,
/// in bytes. Longer ones would let 50 records outgrow the NVS partition.
pub const MAX_NAME_LEN: usize = 64;

/// Cuts `name` to at most [`MAX_NAME_LEN`] bytes, on a `char` boundary.
#[must_use]
pub fn truncate_name(name: &str) -> String {
    let mut end = name.len().min(MAX_NAME_LEN);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

/// The SHA-256 of a relying party ID, as CTAP2 scopes credentials.
#[must_use]
pub fn rp_id_hash(rp_id: &str) -> [u8; 32] {
    Sha256::digest(rp_id.as_bytes()).into()
}

/// One passkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub source: Source,
    /// 16 bytes for device-created credentials, any length for vault ones.
    #[serde(with = "serde_bytes")]
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    /// [`rp_id_hash`] of `rp_id`. The stores recompute it on the way in.
    pub rp_id_hash: [u8; 32],
    #[serde(with = "serde_bytes")]
    pub user_handle: Vec<u8>,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    /// Stored, never displayed.
    pub rp_name: Option<String>,
    pub private_key: PrivateKey,
    pub algorithm: Algorithm,
    pub discoverable: bool,
    /// Signature counter as the source reported it; 0 means none.
    pub counter: u32,
    /// Device creation order. 0 for vault credentials.
    pub created_seq: u64,
    /// Unix seconds. `None` for device-created credentials (no wall clock).
    pub creation_date: Option<u64>,
}
