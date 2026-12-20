//! Tests of the model, the device store and the two-source set together.

use std::collections::HashMap;
use std::fmt::Write;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use p256::ecdsa::VerifyingKey;

use super::*;
use crate::credential::{Algorithm, PrivateKey};
use crate::store::{CAPACITY, UNREADABLE};

/// A throwaway key made with `openssl`, encoded the way Bitwarden stores
/// `keyValue`: unpadded base64url of PKCS#8 DER.
const FIXTURE_KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgdNs2zngCLlxXPaALlHL4_F-sc9NjxU7PrFN5RqZYNNahRANCAATnhiGINnmULbbD4Rarf01HjRCp9w98eLG_epNEd8OzkqYVQo95AGI10FcfWZKEXbxNgMj2lp8nJr8P8CTlU8ck";
/// The uncompressed public point `openssl` derived for [`FIXTURE_KEY`].
const FIXTURE_PUBLIC: &str =
    "BOeGIYg2eZQttsPhFqt_TUeNEKn3D3x4sb96k0R3w7OSphVCj3kAYjXQVx9ZkoRdvE2AyPaWnycmvw_wJOVTxyQ";

#[derive(Default, Clone)]
struct MemStore {
    map: HashMap<String, Vec<u8>>,
    fail: bool,
}

impl FidoStore for MemStore {
    type Error = ();

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.map.get(key).cloned()
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), ()> {
        assert!(key.len() <= 15, "NVS key too long: {key}");
        if self.fail {
            return Err(());
        }
        self.map.insert(key.to_owned(), value);
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), ()> {
        if self.fail {
            return Err(());
        }
        self.map.remove(key);
        Ok(())
    }
}

fn fixture_key() -> PrivateKey {
    PrivateKey::from_pkcs8_der(URL_SAFE_NO_PAD.decode(FIXTURE_KEY).unwrap())
}

fn record(id: u8, rp_id: &str, user: u8) -> CredentialRecord {
    CredentialRecord {
        source: Source::Device,
        credential_id: vec![id; 16],
        rp_id: rp_id.to_owned(),
        rp_id_hash: rp_id_hash(rp_id),
        user_handle: vec![user],
        user_name: Some(format!("user{user}")),
        user_display_name: None,
        rp_name: None,
        private_key: fixture_key(),
        algorithm: Algorithm::Es256,
        discoverable: true,
        counter: 0,
        created_seq: 0,
        creation_date: None,
    }
}

fn vault_record(id: u8, rp_id: &str, counter: u32) -> CredentialRecord {
    CredentialRecord {
        source: Source::Vault {
            item_id: Some("item".to_owned()),
        },
        counter,
        creation_date: Some(1_700_000_000),
        ..record(id, rp_id, id)
    }
}

fn empty_set() -> CredentialSet<MemStore> {
    CredentialSet::new(DeviceCredentialStore::open(MemStore::default()))
}

fn reload(set: CredentialSet<MemStore>) -> CredentialSet<MemStore> {
    CredentialSet::new(DeviceCredentialStore::open(set.device.into_storage()))
}

fn ids(records: &[&CredentialRecord]) -> Vec<u8> {
    records.iter().map(|r| r.credential_id[0]).collect()
}

#[test]
fn persists_then_reloads() {
    let mut set = empty_set();
    let mut input = record(1, "example.com", 1);
    input.rp_name = Some("Example".to_owned());
    input.user_display_name = Some("User One".to_owned());
    set.device_mut().insert(input).unwrap();
    set.device_mut()
        .insert(record(2, "example.com", 2))
        .unwrap();
    let before: Vec<CredentialRecord> = set.list().cloned().collect();

    let mut set = reload(set);
    assert_eq!(set.list().cloned().collect::<Vec<_>>(), before);
    set.device_mut()
        .insert(record(3, "example.com", 3))
        .unwrap();
    assert!(set.device().get(&[3; 16]).unwrap().created_seq > before[1].created_seq);
}

#[test]
fn a_lost_meta_key_does_not_repeat_sequence_numbers() {
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.record_use(&rp_id_hash("a.com"), &[1; 16]).unwrap();
    let mut storage = set.device.into_storage();
    storage.map.remove("meta");

    let mut store = DeviceCredentialStore::open(storage);
    let last = store.last_used_seq(&[1; 16]);
    store.insert(record(2, "a.com", 2)).unwrap();
    assert!(store.get(&[2; 16]).unwrap().created_seq > last);
}

#[test]
fn holds_fifty_then_is_full_but_still_replaces() {
    let mut set = empty_set();
    for i in 0..50 {
        set.device_mut().insert(record(i, "a.com", i)).unwrap();
    }
    assert_eq!(CAPACITY, 50);
    assert!(set.device().is_full());
    assert_eq!(
        set.device_mut().insert(record(99, "a.com", 99)),
        Err(StoreError::Full)
    );
    set.device_mut().insert(record(100, "a.com", 7)).unwrap();

    let set = reload(set);
    assert_eq!(set.device().list().count(), 50);
    assert!(set.device().get(&[7; 16]).is_none());
    assert!(set.device().get(&[100; 16]).is_some());
}

#[test]
fn replaces_only_the_same_discoverable_account() {
    let mut set = empty_set();
    let hash = rp_id_hash("a.com");
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.record_use(&hash, &[1; 16]).unwrap();
    assert!(set.device().replaceable(&hash, &[1]).is_some());
    set.device_mut().insert(record(2, "a.com", 1)).unwrap();
    assert_eq!(set.device().list().count(), 1);
    assert!(set.device().get(&[1; 16]).is_none());
    assert_eq!(set.device().last_used_seq(&[1; 16]), 0);

    // Another relying party, and a non-discoverable credential, are added.
    set.device_mut().insert(record(3, "b.com", 1)).unwrap();
    let mut server_side = record(4, "a.com", 1);
    server_side.discoverable = false;
    set.device_mut().insert(server_side).unwrap();
    assert_eq!(set.device().list().count(), 3);
    assert_eq!(ids(&set.discoverable(&hash)), [2]);
}

#[test]
fn delete_frees_the_slot_for_good() {
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.device_mut().delete(&[1; 16]).unwrap();
    assert_eq!(set.device_mut().delete(&[1; 16]), Err(StoreError::NotFound));
    assert_eq!(reload(set).list().count(), 0);
}

#[test]
fn an_emptied_vault_leaves_every_device_record_intact() {
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.device_mut().insert(record(2, "b.com", 2)).unwrap();
    set.set_vault_passkeys(vec![vault_record(9, "a.com", 0)]);
    let device: Vec<CredentialRecord> = set.device().list().cloned().collect();

    set.set_vault_passkeys(Vec::new());
    assert_eq!(set.vault().records().len(), 0);
    assert_eq!(set.list().cloned().collect::<Vec<_>>(), device);
}

#[test]
fn overlay_counter_is_one_above_the_higher_of_vault_and_local() {
    let mut set = empty_set();
    let hash = rp_id_hash("a.com");
    set.set_vault_passkeys(vec![vault_record(1, "a.com", 10)]);
    let stored = set.vault().records().to_vec();
    assert_eq!(set.record_use(&hash, &[1; 16]), Ok(11));
    assert_eq!(set.record_use(&hash, &[1; 16]), Ok(12));
    assert_eq!(set.vault().records(), stored);

    let mut set = reload(set);
    set.set_vault_passkeys(vec![vault_record(1, "a.com", 5)]);
    assert_eq!(set.record_use(&hash, &[1; 16]), Ok(13));
    set.set_vault_passkeys(vec![vault_record(1, "a.com", 40)]);
    assert_eq!(set.record_use(&hash, &[1; 16]), Ok(41));
}

#[test]
fn counter_stays_zero_without_a_vault_counter() {
    let mut set = empty_set();
    let hash = rp_id_hash("a.com");
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.set_vault_passkeys(vec![vault_record(2, "a.com", 0)]);
    for id in [1, 1, 2, 2] {
        assert_eq!(set.record_use(&hash, &[id; 16]), Ok(0));
    }
}

#[test]
fn find_prefers_the_device_and_is_scoped_to_the_relying_party() {
    let mut set = empty_set();
    let hash = rp_id_hash("a.com");
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    let mut vault = vault_record(2, "a.com", 0);
    vault.credential_id = vec![2; 40];
    vault.rp_id_hash = [0; 32];
    set.set_vault_passkeys(vec![vault_record(1, "a.com", 0), vault]);

    assert_eq!(set.find(&hash, &[1; 16]).unwrap().source, Source::Device);
    assert!(matches!(
        set.find(&hash, &[2; 40]).unwrap().source,
        Source::Vault { .. }
    ));
    assert!(set.find(&rp_id_hash("evil.com"), &[1; 16]).is_none());
    assert_eq!(
        set.record_use(&rp_id_hash("evil.com"), &[1; 16]),
        Err(StoreError::NotFound)
    );
    // The vault copy of the device credential is not listed twice.
    assert_eq!(ids(&set.discoverable(&hash)), [1, 2]);
}

#[test]
fn discoverable_sorts_by_last_use_then_creation() {
    let mut set = empty_set();
    let hash = rp_id_hash("a.com");
    for i in 1..=3 {
        set.device_mut().insert(record(i, "a.com", i)).unwrap();
    }
    set.set_vault_passkeys(vec![vault_record(4, "a.com", 0)]);
    assert_eq!(ids(&set.discoverable(&hash)), [3, 2, 1, 4]);

    set.record_use(&hash, &[1; 16]).unwrap();
    set.record_use(&hash, &[4; 16]).unwrap();
    assert_eq!(ids(&set.discoverable(&hash)), [4, 1, 3, 2]);

    let mut set = reload(set);
    set.set_vault_passkeys(vec![vault_record(4, "a.com", 0)]);
    assert_eq!(ids(&set.discoverable(&hash)), [4, 1, 3, 2]);
}

#[test]
fn failed_writes_leave_the_cache_unchanged() {
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    let mut storage = set.device.into_storage();
    storage.fail = true;
    let mut store = DeviceCredentialStore::open(storage);

    assert_eq!(
        store.insert(record(2, "a.com", 1)),
        Err(StoreError::Storage(()))
    );
    assert_eq!(store.delete(&[1; 16]), Err(StoreError::Storage(())));
    assert_eq!(
        store.record_use(&[1; 16], None),
        Err(StoreError::Storage(()))
    );
    assert!(store.get(&[1; 16]).is_some());
    assert!(store.get(&[2; 16]).is_none());
    assert_eq!(store.last_used_seq(&[1; 16]), 0);
}

#[test]
fn unreadable_slots_are_never_overwritten() {
    let mut storage = MemStore::default();
    storage.map.insert("c00".to_owned(), vec![0xFF, 0x00]);
    let mut store = DeviceCredentialStore::open(storage);
    store.insert(record(1, "a.com", 1)).unwrap();
    assert_eq!(store.list().count(), 1);
    assert_eq!(store.into_storage().map["c00"], [0xFF, 0x00]);
}

#[test]
fn debug_output_contains_no_key_bytes() {
    let der = URL_SAFE_NO_PAD.decode(FIXTURE_KEY).unwrap();
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    set.set_vault_passkeys(vec![vault_record(2, "a.com", 0)]);
    let records: Vec<&CredentialRecord> = set.list().collect();
    let text = format!("{records:?} {:#?} {:?}", records, set.vault());

    assert!(text.contains("PrivateKey([redacted])"));
    // The secret scalar sits at bytes 36..68 of this PKCS#8 document.
    let scalar = &der[36..68];
    let listed = format!("{scalar:?}");
    let listed = listed.trim_matches(['[', ']']);
    let mut hex = String::new();
    for byte in scalar {
        write!(hex, "{byte:02x}").unwrap();
    }
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(!squeezed.contains(&listed.replace(' ', "")));
    assert!(!squeezed.to_lowercase().contains(&hex));
    assert!(!text.contains(&FIXTURE_KEY[48..90]));
}

#[test]
fn bitwarden_style_pkcs8_key_round_trips() {
    let mut set = empty_set();
    set.device_mut().insert(record(1, "a.com", 1)).unwrap();
    let set = reload(set);
    let stored = &set.device().get(&[1; 16]).unwrap().private_key;
    assert_eq!(stored, &fixture_key());

    let key = stored.signing_key().unwrap();
    let public = VerifyingKey::from(&key).to_encoded_point(false);
    assert_eq!(
        public.as_bytes(),
        URL_SAFE_NO_PAD.decode(FIXTURE_PUBLIC).unwrap()
    );
    let re_encoded = PrivateKey::from_signing_key(&key).unwrap();
    assert_eq!(re_encoded.signing_key().unwrap(), key);
    assert!(PrivateKey::from_pkcs8_der(vec![1, 2, 3])
        .signing_key()
        .is_err());
}

#[test]
fn signer_and_encoder_match_the_ones_that_derive_the_public_key() {
    use p256::ecdsa::signature::Signer as _;
    use p256::pkcs8::EncodePrivateKey;

    let key = fixture_key().signing_key().unwrap();
    let message = b"authenticator data and client data hash";
    let expected: p256::ecdsa::Signature = key.sign(message);
    assert_eq!(fixture_key().signer().unwrap().sign(message).unwrap(), expected);

    let der = p256::SecretKey::from(&key).to_pkcs8_der().unwrap();
    let encoded = PrivateKey::from_signing_key(&key).unwrap();
    assert_eq!(encoded, PrivateKey::from_pkcs8_der(der.as_bytes().to_vec()));

    assert!(PrivateKey::from_pkcs8_der(vec![1, 2, 3]).signer().is_err());
    // The same document naming another curve.
    let mut other = der.as_bytes().to_vec();
    let oid = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    let at = other.windows(oid.len()).position(|w| w == oid).unwrap();
    other[at + oid.len() - 1] = 0x01;
    assert!(PrivateKey::from_pkcs8_der(other).signer().is_err());
}

/// A store whose chosen keys exist but cannot be read.
#[derive(Default)]
struct Failing(MemStore, Vec<&'static str>);

impl FidoStore for Failing {
    type Error = ();

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        if self.1.contains(&key) {
            return Some(UNREADABLE.to_vec());
        }
        self.0.get(key)
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), ()> {
        self.0.set(key, value)
    }

    fn remove(&mut self, key: &str) -> Result<(), ()> {
        self.0.remove(key)
    }
}

#[test]
fn a_slot_that_cannot_be_read_is_never_overwritten() {
    let mut inner = MemStore::default();
    inner.map.insert("c00".to_owned(), b"a private key".to_vec());
    let mut store = DeviceCredentialStore::open(Failing(inner, vec!["c00"]));

    store.insert(record(1, "example.com", 1)).unwrap();

    let map = store.into_storage().0.map;
    assert_eq!(map["c00"], b"a private key".to_vec());
    assert!(map.contains_key("c01"));
}

#[test]
fn an_overlay_that_cannot_be_read_is_left_alone() {
    let mut inner = MemStore::default();
    inner.map.insert("use".to_owned(), b"counters".to_vec());
    let mut store = DeviceCredentialStore::open(Failing(inner, vec!["use"]));

    // A counter that may be behind is never sent; without one, 0 is right.
    assert_eq!(
        store.record_use(&[1; 16], Some(3)),
        Err(StoreError::Unreadable)
    );
    assert_eq!(store.current_counter(&[1; 16], Some(3)), None);
    assert_eq!(store.record_use(&[1; 16], Some(0)).unwrap(), 0);
    assert_eq!(store.record_use(&[1; 16], None).unwrap(), 0);
    store.insert(record(1, "example.com", 1)).unwrap();
    store.delete(&[1; 16]).unwrap();

    assert_eq!(store.into_storage().0.map["use"], b"counters".to_vec());
}
