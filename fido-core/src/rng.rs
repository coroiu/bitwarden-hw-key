//! Randomness. There is no RNG trait of our own: each function takes the
//! caller's [`CryptoRngCore`] (hardware RNG on the device, OS RNG on host).

use p256::ecdsa::SigningKey;
use rand_core::CryptoRngCore;
use uuid::Uuid;

/// A fresh credential ID: a random `UUIDv4`, the same shape Bitwarden uses.
pub fn credential_id(rng: &mut impl CryptoRngCore) -> Uuid {
    let mut bytes = [0; 16];
    rng.fill_bytes(&mut bytes);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// A fresh ES256 private key.
pub fn signing_key(rng: &mut impl CryptoRngCore) -> SigningKey {
    SigningKey::random(rng)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use p256::ecdsa::{signature::Signer, signature::Verifier, Signature, VerifyingKey};
    use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
    use rand_core::{CryptoRng, RngCore};
    use sha2::{Digest, Sha256};

    /// Deterministic SHA-256 counter stream. Tests only.
    pub(crate) struct TestRng(pub(crate) u64);

    impl RngCore for TestRng {
        fn next_u32(&mut self) -> u32 {
            rand_core::impls::next_u32_via_fill(self)
        }

        fn next_u64(&mut self) -> u64 {
            rand_core::impls::next_u64_via_fill(self)
        }

        fn fill_bytes(&mut self, dest: &mut [u8]) {
            for chunk in dest.chunks_mut(32) {
                let block = Sha256::digest(self.0.to_le_bytes());
                chunk.copy_from_slice(&block[..chunk.len()]);
                self.0 += 1;
            }
        }

        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(dest);
            Ok(())
        }
    }

    impl CryptoRng for TestRng {}

    #[test]
    fn credential_ids_are_distinct_uuid_v4() {
        let mut rng = TestRng(0);
        let a = credential_id(&mut rng);
        let b = credential_id(&mut rng);
        assert_ne!(a, b);
        assert_eq!(a.get_version_num(), 4);
        assert_eq!(a.get_variant(), uuid::Variant::RFC4122);
    }

    #[test]
    fn signing_key_round_trips_through_pkcs8_and_signs() {
        let key = signing_key(&mut TestRng(7));
        let der = p256::SecretKey::from(&key).to_pkcs8_der().unwrap();
        let restored = SigningKey::from_pkcs8_der(der.as_bytes()).unwrap();
        let signature: Signature = restored.sign(b"client data hash");
        VerifyingKey::from(&key)
            .verify(b"client data hash", &signature)
            .unwrap();
    }
}
