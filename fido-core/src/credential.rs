//! The credential model, shared by device-created and vault-sourced passkeys.

use ecdsa::hazmat::{bits2field, SignPrimitive};
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::zeroize::Zeroizing;
use p256::elliptic_curve::ALGORITHM_OID;
use p256::pkcs8::{
    AlgorithmIdentifierRef, AssociatedOid, DecodePrivateKey, PrivateKeyInfo, SecretDocument,
};
use p256::NistP256;
use sec1::EcPrivateKey;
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
    /// Wraps DER bytes as they are; [`Self::signer`] parses them.
    #[must_use]
    pub fn from_pkcs8_der(der: Vec<u8>) -> Self {
        Self(der)
    }

    /// The same bytes as `p256::SecretKey::to_pkcs8_der`, which would derive
    /// the public key once more: a point multiplication `key` has already
    /// paid for.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] if the key cannot be encoded.
    pub fn from_signing_key(key: &SigningKey) -> Result<Self, KeyError> {
        let secret = p256::SecretKey::from(key);
        let scalar = Zeroizing::new(secret.to_bytes());
        let point = key.verifying_key().to_encoded_point(false);
        let ec_key = SecretDocument::encode_msg(&EcPrivateKey {
            private_key: &scalar,
            parameters: None,
            public_key: Some(point.as_bytes()),
        });
        let ec_key = ec_key.map_err(|_| KeyError)?;
        let algorithm = AlgorithmIdentifierRef {
            oid: ALGORITHM_OID,
            parameters: Some((&NistP256::OID).into()),
        };
        let der = SecretDocument::encode_msg(&PrivateKeyInfo::new(algorithm, ec_key.as_bytes()))
            .map_err(|_| KeyError)?;
        Ok(Self(der.as_bytes().to_vec()))
    }

    /// The key ready to sign, at no point multiplication. Unlike
    /// [`Self::signing_key`] this derives no public key, and so does not check
    /// the one stored beside the private key.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] if the bytes are not a PKCS#8 P-256 key.
    pub fn signer(&self) -> Result<Signer, KeyError> {
        let info = PrivateKeyInfo::try_from(self.0.as_slice()).map_err(|_| KeyError)?;
        info.algorithm
            .assert_oids(ALGORITHM_OID, NistP256::OID)
            .map_err(|_| KeyError)?;
        let ec_key = EcPrivateKey::try_from(info.private_key).map_err(|_| KeyError)?;
        p256::SecretKey::from_slice(ec_key.private_key)
            .map(Signer)
            .map_err(|_| KeyError)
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

/// The private half of a P-256 key, wiped when dropped.
pub struct Signer(p256::SecretKey);

impl Signer {
    /// ES256 over `message`, with the deterministic nonce of RFC 6979: what
    /// [`SigningKey`] signs.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] if no signature can be made.
    pub fn sign(&self, message: &[u8]) -> Result<Signature, KeyError> {
        let digest = Sha256::digest(message);
        let z = bits2field::<NistP256>(&digest).map_err(|_| KeyError)?;
        let scalar = Zeroizing::new(self.0.to_nonzero_scalar());
        SignPrimitive::<NistP256>::try_sign_prehashed_rfc6979::<Sha256>(&**scalar, &z, &[])
            .map(|(signature, _)| signature)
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
