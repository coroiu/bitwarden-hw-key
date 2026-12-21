use base64::{engine::general_purpose::STANDARD, Engine};
use p256::ecdsa::VerifyingKey;

use crate::pin::PinCache;
use super::*;
use crate::rng::tests::TestRng;
use crate::test_client::{
    verify_assertion, verify_attestation, Assertion, GetAssertionRequest, MakeCredentialRequest,
    MemStore,
};

const RP: &str = "example.com";
const PIN: &str = "1234";
const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const NOT_APPROVED: [u8; 1] = [0x27];

// Made with `openssl genpkey` and `openssl pkcs8 -topk8 -nocrypt`, so neither
// the key nor the public point comes from the code under test.
const VAULT_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgEsIr+EaVmA35pCSOnY5oSJYEMFhE0clsyDelN4YybjuhRANCAAQZWknBonRjTLLBl204CxaQsadD1zxNpZCIpSoHmShmZz1QEQERRSlXa7FRI1pVoAoZMJGctNfakPA/bmXaxCu3";
const VAULT_PUBLIC: &str =
    "BBlaScGidGNMssGXbTgLFpCxp0PXPE2lkIilKgeZKGZnPVARARFFKVdrsVEjWlWgChkwkZy019qQ8D9uZdrEK7c=";

type Auth = Authenticator<MemStore, TestRng>;

fn authenticator() -> Auth {
    Authenticator::new(MemStore::default(), TestRng(1), 0)
}

fn vault_key() -> VerifyingKey {
    VerifyingKey::from_sec1_bytes(&STANDARD.decode(VAULT_PUBLIC).unwrap()).unwrap()
}

fn vault_passkey(id: u8, name: &str, counter: u32) -> CredentialRecord {
    CredentialRecord {
        source: Source::Vault { item_id: None },
        credential_id: vec![id; 16],
        rp_id: RP.to_owned(),
        rp_id_hash: [0; 32],
        user_handle: vec![id],
        user_name: Some(name.to_owned()),
        user_display_name: None,
        rp_name: None,
        private_key: PrivateKey::from_pkcs8_der(STANDARD.decode(VAULT_PKCS8).unwrap()),
        algorithm: Algorithm::Es256,
        discoverable: true,
        counter,
        created_seq: 0,
        creation_date: None,
    }
}

const fn approve(account: Option<usize>) -> Decision {
    Decision::Approve {
        account,
        pin_ok: false,
    }
}

fn registration(user: u8) -> MakeCredentialRequest {
    MakeCredentialRequest {
        rk: Some(true),
        user_name: Some(format!("user{user}")),
        ..MakeCredentialRequest::new(RP, &[user])
    }
}

/// Registers over USB and returns the credential ID and public key.
fn register(auth: &mut Auth, user: u8) -> (Vec<u8>, VerifyingKey) {
    let request = registration(user);
    let prompt = pending(auth, &request.to_bytes(), 0);
    let response = auth.resolve(prompt.id, approve(None), 1).unwrap();
    let attestation = verify_attestation(&response, &request);
    (attestation.credential_id, attestation.public_key)
}

fn pending(auth: &mut Auth, message: &[u8], now_ms: u64) -> Prompt {
    match auth.begin(message, Transport::Usb, now_ms) {
        Outcome::Pending(prompt) => prompt,
        Outcome::Done(response) => panic!("no prompt, response {response:02x?}"),
    }
}

fn done(auth: &mut Auth, message: &[u8], transport: Transport, now_ms: u64) -> Vec<u8> {
    match auth.begin(message, transport, now_ms) {
        Outcome::Done(response) => response,
        Outcome::Pending(prompt) => panic!("prompted: {prompt:?}"),
    }
}

fn nfc(auth: &mut Auth, message: &[u8], now_ms: u64) -> Vec<u8> {
    done(auth, message, Transport::Nfc, now_ms)
}

fn sign_in(
    auth: &mut Auth,
    request: &GetAssertionRequest,
    account: Option<usize>,
    key: &VerifyingKey,
) -> Assertion {
    let prompt = pending(auth, &request.to_bytes(), 10);
    let response = auth.resolve(prompt.id, approve(account), 11).unwrap();
    verify_assertion(&response, request, key)
}

#[test]
fn a_device_passkey_signs_an_assertion() {
    let mut auth = authenticator();
    let (id, key) = register(&mut auth, 1);
    let request = GetAssertionRequest::new(RP);

    let prompt = pending(&mut auth, &request.to_bytes(), 5);
    assert_eq!(prompt.kind, PromptKind::SignIn);
    assert_eq!(prompt.rp_id, RP);
    assert_eq!(prompt.user_name.as_deref(), Some("user1"));
    assert_eq!(prompt.accounts.len(), 1);
    assert_eq!(prompt.accounts[0].source, Source::Device);

    let response = auth.resolve(prompt.id, approve(None), 6).unwrap();
    let assertion = verify_assertion(&response, &request, &key);
    assert_eq!(assertion.credential_id, id);
    assert_eq!(assertion.flags, FLAG_UP);
    assert_eq!(assertion.counter, 0);
    assert_eq!(assertion.user_id, Some(vec![1]));
    assert_eq!(assertion.user_name, None, "not verified");
    assert!(!assertion.user_selected);
    assert!(auth.credentials().device().last_used_seq(&id) > 0);
}

#[test]
fn a_vault_passkey_signs_and_counts() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 41)]);
    let request = GetAssertionRequest {
        allow: vec![vec![7; 16]],
        ..GetAssertionRequest::new(RP)
    };

    let first = sign_in(&mut auth, &request, None, &vault_key());
    let second = sign_in(&mut auth, &request, None, &vault_key());
    assert_eq!(first.credential_id, vec![7; 16]);
    assert_eq!((first.counter, second.counter), (42, 43));
    assert_eq!(first.user_id, Some(vec![7]));
}

#[test]
fn the_picker_offers_the_most_recently_used_first() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 0)]);
    let (first, first_key) = register(&mut auth, 1);
    let (second, _) = register(&mut auth, 2);
    let request = GetAssertionRequest::new(RP);
    let names = |prompt: &Prompt| {
        let names = prompt.accounts.iter().map(|a| a.user_name.clone().unwrap());
        names.collect::<Vec<_>>()
    };

    // Unused: newest device passkey first, then the vault's.
    let prompt = pending(&mut auth, &request.to_bytes(), 0);
    assert_eq!(prompt.kind, PromptKind::SignInPick);
    assert_eq!(prompt.user_name, None);
    assert_eq!(names(&prompt), ["user2", "user1", "vaulted"]);
    assert_eq!(prompt.accounts[2].source, Source::Vault { item_id: None });
    assert_eq!(
        auth.resolve(prompt.id, approve(Some(3)), 1),
        Err(ResolveError::NoSuchAccount)
    );
    let response = auth.resolve(prompt.id, approve(Some(1)), 1).unwrap();
    let picked = verify_assertion(&response, &request, &first_key);
    assert_eq!(picked.credential_id, first);
    assert!(picked.user_selected);

    // Now the one just used leads, and is the default.
    let prompt = pending(&mut auth, &request.to_bytes(), 2);
    assert_eq!(names(&prompt), ["user1", "user2", "vaulted"]);
    let response = auth.resolve(prompt.id, approve(None), 3).unwrap();
    assert_eq!(
        verify_assertion(&response, &request, &first_key).credential_id,
        first
    );
    assert_ne!(first, second);
}

#[test]
fn a_silent_probe_answers_without_a_prompt_or_a_use() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 41)]);
    let request = GetAssertionRequest {
        allow: vec![vec![1; 16], vec![7; 16]],
        up: Some(false),
        ..GetAssertionRequest::new(RP)
    };

    let response = done(&mut auth, &request.to_bytes(), Transport::Usb, 0);
    let assertion = verify_assertion(&response, &request, &vault_key());
    assert_eq!(assertion.flags, 0);
    assert_eq!(assertion.counter, 41);
    assert_eq!(auth.pending(), None);
    assert_eq!(auth.credentials().device().last_used_seq(&[7; 16]), 0);
    // Over NFC too, and it leaves no prompt behind.
    assert_eq!(nfc(&mut auth, &request.to_bytes(), 0)[0], 0);
    assert_eq!(auth.pending(), None);

    let discoverable = GetAssertionRequest {
        allow: Vec::new(),
        ..request
    };
    assert_eq!(
        done(&mut auth, &discoverable.to_bytes(), Transport::Usb, 0),
        [0x2C]
    );
}

#[test]
fn no_match_is_no_credentials_without_a_prompt() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    let cases = [
        GetAssertionRequest::new("other.test"),
        GetAssertionRequest {
            allow: vec![vec![9; 16]],
            ..GetAssertionRequest::new(RP)
        },
        GetAssertionRequest {
            allow: vec![vec![9; 16]],
            up: Some(false),
            ..GetAssertionRequest::new(RP)
        },
    ];
    for request in cases {
        for transport in [Transport::Usb, Transport::Nfc] {
            assert_eq!(done(&mut auth, &request.to_bytes(), transport, 0), [0x2E]);
            assert_eq!(auth.pending(), None);
        }
    }
}

#[test]
fn verification_needs_the_pin_and_reveals_the_names() {
    let mut auth = authenticator();
    let (_, key) = register(&mut auth, 1);
    let request = GetAssertionRequest {
        uv: Some(true),
        ..GetAssertionRequest::new(RP)
    };
    assert_eq!(
        done(&mut auth, &request.to_bytes(), Transport::Usb, 0),
        [0x2B]
    );
    auth.set_pin(PIN).unwrap();

    let prompt = pending(&mut auth, &request.to_bytes(), 0);
    assert!(prompt.needs_pin);
    assert_eq!(
        auth.resolve(prompt.id, approve(None), 1),
        Err(ResolveError::PinRequired)
    );
    auth.verify_pin(PIN, 2).unwrap();
    let response = auth.resolve(prompt.id, approve(None), 3).unwrap();
    let assertion = verify_assertion(&response, &request, &key);
    assert_eq!(assertion.flags, FLAG_UP | FLAG_UV);
    assert_eq!(assertion.user_name.as_deref(), Some("user1"));
}

#[test]
fn the_response_is_held_for_its_transport() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    let prompt = pending(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), 0);
    assert_eq!(auth.take_response(prompt.id), None);

    let response = auth.resolve(prompt.id, approve(None), 1).unwrap();
    assert_eq!(auth.take_response(prompt.id + 1), None);
    assert_eq!(auth.take_response(prompt.id), Some(response));
    assert_eq!(auth.take_response(prompt.id), None);

    let timed_out = pending(&mut auth, &[0x0B], 0);
    auth.tick(PROMPT_TIMEOUT_MS);
    assert_eq!(auth.take_response(timed_out.id), Some(vec![0x2F]));
}

#[test]
fn a_passkey_removed_while_prompting_is_no_credentials() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 0)]);
    let prompt = pending(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), 0);
    auth.set_vault_passkeys(Vec::new());
    assert_eq!(auth.resolve(prompt.id, approve(None), 1).unwrap(), [0x2E]);
}

#[test]
fn selection_reset_and_next_assertion() {
    let mut auth = authenticator();
    let prompt = pending(&mut auth, &[0x0B], 0);
    assert_eq!(prompt.kind, PromptKind::Selection);
    assert_eq!(auth.resolve(prompt.id, approve(None), 1).unwrap(), [0x00]);

    register(&mut auth, 1);
    for command in [0x07, 0x08] {
        assert_eq!(done(&mut auth, &[command], Transport::Usb, 2), [0x30]);
    }
    assert_eq!(auth.list_credentials().len(), 1);
}

#[test]
fn factory_reset_wipes_the_device_but_not_the_vault() {
    let mut storage = MemStore::default();
    // A slot nothing can decode still has to go.
    storage.map.insert("c49".to_owned(), vec![0xFF]);
    let mut auth = Authenticator::new(storage, TestRng(1), 0);
    register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 5)]);
    let request = GetAssertionRequest {
        allow: vec![vec![7; 16]],
        ..GetAssertionRequest::new(RP)
    };
    sign_in(&mut auth, &request, None, &vault_key());
    let prompt = pending(&mut auth, &[0x0B], 0);

    auth.factory_reset().unwrap();

    assert_eq!(auth.pending(), None);
    assert_eq!(auth.take_response(prompt.id), Some(vec![0x27]));
    assert!(!auth.pin().is_set());
    assert_eq!(auth.credentials().device().list().count(), 0);
    assert_eq!(auth.list_credentials().len(), 1);
    assert_eq!(auth.credentials().device().last_used_seq(&[7; 16]), 0);
    let left: Vec<&String> = auth.credentials().device().storage().map.keys().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_failed_factory_reset_keeps_the_pin() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    auth.credentials.device_mut().storage_mut().fail = true;

    assert!(auth.factory_reset().is_err());
    assert!(auth.pin().is_set());
}

#[test]
fn deleting_needs_the_pin() {
    let mut auth = authenticator();
    let (id, _) = register(&mut auth, 1);
    assert_eq!(
        auth.delete_device_credential(&id, 0),
        Err(DeleteError::PinRequired),
        "no PIN set"
    );
    auth.set_pin(PIN).unwrap();
    assert_eq!(
        auth.delete_device_credential(&id, 0),
        Err(DeleteError::PinRequired)
    );
    assert_eq!(auth.list_credentials().len(), 1);

    auth.verify_pin(PIN, 0).unwrap();
    auth.delete_device_credential(&id, 1).unwrap();
    assert!(auth.list_credentials().is_empty());
    assert_eq!(
        auth.delete_device_credential(&id, 1),
        Err(DeleteError::Store(StoreError::NotFound))
    );
}

#[test]
fn an_open_pin_window_gives_no_uv_without_presence() {
    let mut auth = authenticator();
    let (id, _) = register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 2).unwrap();
    let request = GetAssertionRequest {
        allow: vec![id],
        up: Some(false),
        uv: Some(true),
        ..GetAssertionRequest::new(RP)
    };
    assert_eq!(done(&mut auth, &request.to_bytes(), Transport::Usb, 3), NOT_APPROVED);
}

// NFC mode

fn in_mode(auth: &mut Auth, now_ms: u64) {
    if !auth.pin().is_set() {
        auth.set_pin(PIN).unwrap();
    }
    auth.start_nfc_mode(PIN, now_ms).unwrap();
}

fn done_notice(operation: NfcOperation, outcome: NfcOutcome, account: Option<&str>) -> NfcNotice {
    NfcNotice::Done {
        operation,
        outcome,
        rp_id: RP.to_owned(),
        account: account.map(str::to_owned),
        client_chooses: false,
    }
}

#[test]
fn nfc_mode_registers_with_the_pin_verified_and_no_prompt() {
    let mut auth = authenticator();
    in_mode(&mut auth, 0);
    let request = registration(1);
    let response = nfc(&mut auth, &request.to_bytes(), 1);
    let attestation = verify_attestation(&response, &request);
    assert_eq!(attestation.flags & FLAG_UV, FLAG_UV, "the PIN was verified");
    assert_eq!(auth.pending(), None);
    assert_eq!(auth.list_credentials().len(), 1);
    assert!(!auth.is_nfc_mode(1), "one operation");
    assert_eq!(
        auth.take_nfc_notice(),
        Some(done_notice(NfcOperation::Register, NfcOutcome::Succeeded, Some("user1")))
    );
    assert_eq!(auth.take_nfc_notice(), None, "once");
}

#[test]
fn nfc_mode_signs_in_with_the_pin_verified() {
    let mut auth = authenticator();
    let (id, key) = register(&mut auth, 1);
    in_mode(&mut auth, 10);
    let request = GetAssertionRequest::new(RP);
    let response = nfc(&mut auth, &request.to_bytes(), 11);
    let assertion = verify_assertion(&response, &request, &key);
    assert_eq!(assertion.credential_id, id);
    assert_eq!(assertion.flags, FLAG_UP | FLAG_UV);
    assert_eq!(assertion.user_name.as_deref(), Some("user1"), "verified: named");
    assert!(!auth.is_nfc_mode(11));
    assert_eq!(
        auth.take_nfc_notice(),
        Some(done_notice(NfcOperation::SignIn, NfcOutcome::Succeeded, Some("user1")))
    );
}

#[test]
fn several_accounts_over_nfc_start_with_the_most_recently_used() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 0)]);
    let (first, first_key) = register(&mut auth, 1);
    register(&mut auth, 2);
    // Use the first, so that it leads.
    let request = GetAssertionRequest::new(RP);
    let prompt = pending(&mut auth, &request.to_bytes(), 5);
    auth.resolve(prompt.id, approve(Some(1)), 6).unwrap();

    in_mode(&mut auth, 10);
    let response = nfc(&mut auth, &request.to_bytes(), 11);
    let assertion = verify_assertion(&response, &request, &first_key);
    assert_eq!(assertion.credential_id, first);
    assert!(!assertion.user_selected, "picked by recency, not by the user");
    assert_eq!(
        auth.take_nfc_notice(),
        Some(NfcNotice::Done {
            operation: NfcOperation::SignIn,
            outcome: NfcOutcome::Succeeded,
            rp_id: RP.to_owned(),
            account: None,
            client_chooses: true,
        })
    );
}

#[test]
fn an_allow_list_decides_the_account_over_nfc() {
    let mut auth = authenticator();
    let (first, first_key) = register(&mut auth, 1);
    register(&mut auth, 2);
    in_mode(&mut auth, 10);
    let request = GetAssertionRequest {
        allow: vec![first.clone()],
        ..GetAssertionRequest::new(RP)
    };
    let response = nfc(&mut auth, &request.to_bytes(), 11);
    assert_eq!(verify_assertion(&response, &request, &first_key).credential_id, first);
}

#[test]
fn outside_nfc_mode_a_request_needing_the_user_is_refused_and_noted() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    for message in [GetAssertionRequest::new(RP).to_bytes(), registration(2).to_bytes()] {
        assert_eq!(nfc(&mut auth, &message, 1), NOT_APPROVED);
        assert_eq!(auth.pending(), None);
        assert_eq!(
            auth.take_nfc_notice(),
            Some(NfcNotice::NeedsNfcMode { rp_id: RP.to_owned() })
        );
    }
    assert_eq!(auth.list_credentials().len(), 1);
}

#[test]
fn nfc_mode_expires_ends_on_request_and_on_sleep() {
    let mut auth = authenticator();
    in_mode(&mut auth, 100);
    assert!(auth.is_nfc_mode(100 + NFC_MODE_TIMEOUT_MS - 1));
    assert_eq!(auth.nfc_mode_remaining_ms(100), NFC_MODE_TIMEOUT_MS);
    assert!(!auth.is_nfc_mode(100 + NFC_MODE_TIMEOUT_MS));
    assert_eq!(nfc(&mut auth, &registration(1).to_bytes(), 100 + NFC_MODE_TIMEOUT_MS), NOT_APPROVED);

    in_mode(&mut auth, 0);
    auth.end_nfc_mode();
    assert!(!auth.is_nfc_mode(1));

    in_mode(&mut auth, 0);
    auth.lock_pin();
    assert!(!auth.is_nfc_mode(1), "the screen went to sleep");

    in_mode(&mut auth, 0);
    auth.set_nfc_enabled(false).unwrap();
    assert!(!auth.is_nfc_mode(1));
    assert!(matches!(auth.start_nfc_mode(PIN, 2), Err(NfcModeError::NfcOff)));

    auth.set_nfc_enabled(true).unwrap();
    in_mode(&mut auth, 0);
    auth.factory_reset().unwrap();
    assert!(!auth.is_nfc_mode(1));
}

#[test]
fn starting_nfc_mode_needs_the_right_pin_and_opens_the_unlock_window() {
    let mut auth = authenticator();
    assert!(matches!(
        auth.start_nfc_mode(PIN, 0),
        Err(NfcModeError::Pin(PinError::NotSet))
    ));
    auth.set_pin(PIN).unwrap();
    assert!(matches!(
        auth.start_nfc_mode("9999", 0),
        Err(NfcModeError::Pin(PinError::Wrong { retries_left: 7 }))
    ));
    assert!(matches!(
        auth.start_nfc_mode_unlocked(1),
        Err(NfcModeError::PinRequired)
    ));
    assert!(!auth.is_nfc_mode(1));

    auth.start_nfc_mode(PIN, 2).unwrap();
    assert!(auth.is_nfc_mode(3));
    assert!(auth.pin().is_unlocked(3));
}

#[test]
fn inside_the_window_nfc_mode_starts_without_the_pin_and_does_not_extend_it() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 0).unwrap();
    let end = PinCache::default().window_ms();

    auth.start_nfc_mode_unlocked(end - 1).unwrap();
    assert!(!auth.pin().is_unlocked(end));
    assert!(matches!(
        auth.start_nfc_mode_unlocked(end),
        Err(NfcModeError::PinRequired)
    ));

    auth.verify_pin(PIN, end).unwrap();
    auth.set_nfc_enabled(false).unwrap();
    assert!(matches!(
        auth.start_nfc_mode_unlocked(end + 1),
        Err(NfcModeError::NfcOff)
    ));
}

#[test]
fn nfc_mode_started_from_the_cache_ends_with_the_window() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 0).unwrap();
    let end = PinCache::default().window_ms();

    auth.start_nfc_mode_unlocked(end - 1_000).unwrap();
    assert_eq!(auth.nfc_mode_remaining_ms(end - 1_000), 1_000);
    assert!(auth.is_nfc_mode(end - 1));
    assert!(!auth.is_nfc_mode(end));
    assert_eq!(nfc(&mut auth, &registration(1).to_bytes(), end), NOT_APPROVED);

    // With more of the window left than the mode lasts, the timeout holds.
    auth.verify_pin(PIN, end).unwrap();
    auth.start_nfc_mode_unlocked(end + 1).unwrap();
    assert_eq!(auth.nfc_mode_remaining_ms(end + 1), NFC_MODE_TIMEOUT_MS);
}

#[test]
fn a_failed_pin_verification_ends_nfc_mode() {
    let mut auth = authenticator();
    in_mode(&mut auth, 0);
    assert!(auth.verify_pin("9999", 1).is_err());
    assert!(!auth.is_nfc_mode(2));
    assert_eq!(nfc(&mut auth, &registration(1).to_bytes(), 2), NOT_APPROVED);
}

#[test]
fn a_wrong_current_pin_in_a_pin_change_ends_nfc_mode() {
    let mut auth = authenticator();
    in_mode(&mut auth, 0);
    // A new PIN that is not one is refused before the current one is checked.
    assert!(auth.change_pin(PIN, "x", 1).is_err());
    assert!(auth.is_nfc_mode(2));
    assert!(auth.change_pin("9999", "5678", 2).is_err());
    assert!(!auth.is_nfc_mode(3));
}

#[test]
fn the_pin_cache_setting_bounds_the_window_and_survives_a_restart() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    assert_eq!(auth.pin_cache(), PinCache::default());
    let long = PinCache::from_minutes(30).unwrap();
    auth.set_pin_cache(long).unwrap();
    auth.verify_pin(PIN, 0).unwrap();
    assert!(auth.pin().is_unlocked(30 * 60 * 1000 - 1));
    assert!(!auth.pin().is_unlocked(30 * 60 * 1000));

    let storage = auth.credentials().device().storage().clone();
    let reloaded = Authenticator::new(storage, TestRng(1), 0);
    assert_eq!(reloaded.pin_cache(), long);
    assert!(!reloaded.pin().is_unlocked(1), "a restart ends the window");
}

#[test]
fn a_shorter_pin_cache_applies_to_an_open_window_and_a_longer_one_does_not() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 0).unwrap();

    auth.set_pin_cache(PinCache::from_minutes(30).unwrap()).unwrap();
    assert!(!auth.pin().is_unlocked(5 * 60 * 1000), "not extended");

    auth.set_pin_cache(PinCache::from_minutes(1).unwrap()).unwrap();
    assert!(auth.pin().is_unlocked(59_999));
    assert!(!auth.pin().is_unlocked(60_000), "counted from the entry");

    auth.set_pin_cache(PinCache::OFF).unwrap();
    assert!(!auth.pin().is_unlocked(1));
    auth.set_pin_cache(PinCache::default()).unwrap();
    assert!(!auth.pin().is_unlocked(1), "a closed window stays closed");

    auth.set_pin_cache(PinCache::OFF).unwrap();
    auth.start_nfc_mode(PIN, 10).unwrap();
    assert!(auth.is_nfc_mode(11));
    assert!(!auth.pin().is_unlocked(11));
}

#[test]
fn factory_reset_returns_the_pin_cache_to_its_default() {
    let mut auth = authenticator();
    auth.set_pin_cache(PinCache::OFF).unwrap();
    auth.factory_reset().unwrap();
    assert_eq!(auth.pin_cache(), PinCache::default());
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 0).unwrap();
    assert!(auth.pin().is_unlocked(1));
}

#[test]
fn an_unreadable_pin_cache_setting_is_off() {
    for stored in [vec![7], vec![], vec![5, 5]] {
        let mut storage = MemStore::default();
        storage.map.insert("pin_cache".to_owned(), stored);
        let auth = Authenticator::new(storage, TestRng(1), 0);
        assert_eq!(auth.pin_cache(), PinCache::OFF);
    }
}

#[test]
fn deleting_with_the_pin_works_with_the_cache_off() {
    let mut auth = authenticator();
    let (id, _) = register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    auth.set_pin_cache(PinCache::OFF).unwrap();
    assert!(auth.delete_device_credential_with_pin(&id, "9999", 2).is_err());
    assert_eq!(auth.credentials().device().list().count(), 1);
    auth.delete_device_credential_with_pin(&id, PIN, 3).unwrap();
    assert_eq!(auth.credentials().device().list().count(), 0);
}

#[test]
fn the_mode_is_used_up_by_a_failure_too() {
    let mut auth = authenticator();
    // Already registered here: the relying party knows this credential.
    let (id, _) = register(&mut auth, 1);
    in_mode(&mut auth, 10);
    let excluded = MakeCredentialRequest {
        exclude: vec![id],
        ..registration(1)
    };
    assert_eq!(nfc(&mut auth, &excluded.to_bytes(), 11), [0x19]);
    assert!(!auth.is_nfc_mode(11));
    assert_eq!(
        auth.take_nfc_notice(),
        Some(done_notice(NfcOperation::Register, NfcOutcome::AlreadyRegistered, Some("user1")))
    );

    let mut auth = authenticator();
    for user in 0..crate::store::CAPACITY {
        register(&mut auth, u8::try_from(user).unwrap() + 100);
    }
    in_mode(&mut auth, 10);
    assert_eq!(nfc(&mut auth, &registration(1).to_bytes(), 11), [0x28]);
    assert_eq!(
        auth.take_nfc_notice(),
        Some(done_notice(NfcOperation::Register, NfcOutcome::StorageFull, Some("user1")))
    );
}

#[test]
fn replacing_a_passkey_over_nfc_is_reported_as_such() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    in_mode(&mut auth, 10);
    let _ = nfc(&mut auth, &registration(1).to_bytes(), 11);
    assert_eq!(auth.list_credentials().len(), 1);
    assert_eq!(
        auth.take_nfc_notice(),
        Some(done_notice(NfcOperation::ReplacePasskey, NfcOutcome::Succeeded, Some("user1")))
    );
}

#[test]
fn a_registration_over_nfc_never_signs() {
    // `user.id` is chosen by the host; here it is a vault passkey's ID.
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "victim", 0)]);
    in_mode(&mut auth, 0);
    let request = MakeCredentialRequest {
        rk: Some(true),
        ..MakeCredentialRequest::new(RP, &[7; 16])
    };
    let response = nfc(&mut auth, &request.to_bytes(), 1);
    let _ = verify_attestation(&response, &request);
    assert!(!auth.is_nfc_mode(1));
}

#[test]
fn a_usb_prompt_keeps_nfc_busy_and_the_mode_alive() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    in_mode(&mut auth, 10);
    pending(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), 11);
    assert_eq!(nfc(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), 12), [0x06]);
    assert!(auth.is_nfc_mode(12));
}

#[test]
fn up_false_preflight_is_unprompted_and_leaves_the_mode() {
    let mut auth = authenticator();
    let (id, _) = register(&mut auth, 1);
    in_mode(&mut auth, 10);
    let request = GetAssertionRequest {
        allow: vec![id],
        up: Some(false),
        ..GetAssertionRequest::new(RP)
    };
    let response = nfc(&mut auth, &request.to_bytes(), 11);
    assert_eq!(response[0], 0x00);
    assert!(auth.is_nfc_mode(11));
    assert_eq!(auth.take_nfc_notice(), None);
}

// Several accounts over NFC

const NEXT: [u8; 1] = [0x08];
const NOT_ALLOWED: [u8; 1] = [0x30];

/// Two device passkeys and a vault one, most recently used first: the vault's,
/// then the newer device one. Returns their keys in that order, in NFC mode.
fn three_accounts() -> (Auth, Vec<(Vec<u8>, VerifyingKey)>) {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "vaulted", 41)]);
    let older = register(&mut auth, 1);
    let newer = register(&mut auth, 2);
    let request = GetAssertionRequest {
        allow: vec![vec![7; 16]],
        ..GetAssertionRequest::new(RP)
    };
    sign_in(&mut auth, &request, None, &vault_key());
    in_mode(&mut auth, 100);
    let vaulted = (vec![7; 16], vault_key());
    (auth, vec![vaulted, newer, older])
}

/// The first response of a sign-in over NFC with [`three_accounts`].
fn first_of_three(auth: &mut Auth, keys: &[(Vec<u8>, VerifyingKey)]) -> Assertion {
    let request = GetAssertionRequest::new(RP);
    let response = nfc(auth, &request.to_bytes(), 200);
    verify_assertion(&response, &request, &keys[0].1)
}

#[test]
fn nfc_sign_in_with_several_accounts_lets_the_client_list_them() {
    let (mut auth, keys) = three_accounts();
    let request = GetAssertionRequest::new(RP);

    let first = first_of_three(&mut auth, &keys);
    assert_eq!(first.number_of_credentials, Some(3));
    let mut all = vec![first];
    for (_, key) in &keys[1..] {
        let response = nfc(&mut auth, &NEXT, 300);
        let next = verify_assertion(&response, &request, key);
        assert_eq!(next.number_of_credentials, None);
        all.push(next);
    }
    assert_eq!(nfc(&mut auth, &NEXT, 300), NOT_ALLOWED, "all returned");

    let ids: Vec<&Vec<u8>> = all.iter().map(|a| &a.credential_id).collect();
    assert_eq!(ids, keys.iter().map(|(id, _)| id).collect::<Vec<_>>());
    for assertion in &all {
        assert_eq!(assertion.flags, FLAG_UP | FLAG_UV);
        assert!(!assertion.user_selected);
    }
    let names: Vec<_> = all.iter().map(|a| a.user_name.as_deref()).collect();
    assert_eq!(names, [Some("vaulted"), Some("user2"), Some("user1")]);
    let users: Vec<_> = all.iter().map(|a| a.user_id.clone()).collect();
    assert_eq!(users, [Some(vec![7]), Some(vec![2]), Some(vec![1])]);
    // The vault's counter went 42 before the tap; device ones stay at 0.
    assert_eq!(all.iter().map(|a| a.counter).collect::<Vec<_>>(), [43, 0, 0]);
    assert_eq!(
        auth.take_nfc_notice(),
        Some(NfcNotice::Done {
            operation: NfcOperation::SignIn,
            outcome: NfcOutcome::Succeeded,
            rp_id: RP.to_owned(),
            account: None,
            client_chooses: true,
        })
    );
}

#[test]
fn listing_accounts_counts_each_and_keeps_their_order() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![
        vault_passkey(7, "seven", 41),
        vault_passkey(8, "eight", 10),
    ]);
    let request = GetAssertionRequest::new(RP);
    let round = |auth: &mut Auth, now_ms| {
        in_mode(auth, now_ms);
        [request.to_bytes(), NEXT.to_vec()].map(|message| {
            let response = nfc(auth, &message, now_ms);
            let assertion = verify_assertion(&response, &request, &vault_key());
            (assertion.credential_id[0], assertion.counter)
        })
    };
    assert_eq!(round(&mut auth, 0), [(7, 42), (8, 11)]);
    assert_eq!(round(&mut auth, 1), [(7, 43), (8, 12)]);
    assert_eq!(auth.credentials().device().last_used_seq(&[8; 16]), 0);
}

#[test]
fn an_allow_list_or_a_single_account_has_no_next_assertion() {
    let (mut auth, keys) = three_accounts();
    let request = GetAssertionRequest {
        allow: keys.iter().map(|(id, _)| id.clone()).collect(),
        ..GetAssertionRequest::new(RP)
    };
    let response = nfc(&mut auth, &request.to_bytes(), 200);
    let assertion = verify_assertion(&response, &request, &keys[0].1);
    assert_eq!(assertion.number_of_credentials, None);
    assert_eq!(nfc(&mut auth, &NEXT, 200), NOT_ALLOWED);

    let mut auth = authenticator();
    let (_, key) = register(&mut auth, 1);
    in_mode(&mut auth, 0);
    let request = GetAssertionRequest::new(RP);
    let response = nfc(&mut auth, &request.to_bytes(), 1);
    assert_eq!(verify_assertion(&response, &request, &key).number_of_credentials, None);
    assert_eq!(nfc(&mut auth, &NEXT, 1), NOT_ALLOWED);
}

#[test]
fn the_next_assertion_has_thirty_seconds_from_the_call_before() {
    let (mut auth, keys) = three_accounts();
    first_of_three(&mut auth, &keys);
    let late = 200 + NEXT_ASSERTION_TIMEOUT_MS;
    assert_eq!(nfc(&mut auth, &NEXT, late)[0], 0);
    // Each call restarts the time.
    assert_eq!(nfc(&mut auth, &NEXT, late + NEXT_ASSERTION_TIMEOUT_MS)[0], 0);

    let (mut auth, keys) = three_accounts();
    first_of_three(&mut auth, &keys);
    assert_eq!(nfc(&mut auth, &NEXT, late + 1), NOT_ALLOWED);
    assert_eq!(nfc(&mut auth, &NEXT, 201), NOT_ALLOWED, "and it is gone");
}

#[test]
fn whatever_else_happens_ends_the_listing() {
    type Interruption = fn(&mut Auth);
    let interruptions: [(&str, Interruption); 11] = [
        ("getInfo", |a| {
            a.begin(&[0x04], Transport::Nfc, 200);
        }),
        ("a USB command", |a| {
            a.begin(&[0x04], Transport::Usb, 200);
        }),
        ("a USB getNextAssertion", |a| {
            assert_eq!(done(a, &NEXT, Transport::Usb, 200), NOT_ALLOWED);
        }),
        ("parameters", |a| {
            assert_eq!(nfc(a, &[0x08, 0xA0], 200), [0x03]);
        }),
        ("NFC mode starting", |a| in_mode(a, 200)),
        ("NFC mode ending", |a| a.end_nfc_mode()),
        ("PIN lock", |a| a.lock_pin()),
        ("a wrong PIN", |a| {
            assert!(a.verify_pin("0000", 200).is_err());
        }),
        ("NFC switched off", |a| a.set_nfc_enabled(false).unwrap()),
        ("factory reset", |a| a.factory_reset().unwrap()),
        ("a registration refused", |a| {
            assert_eq!(nfc(a, &registration(3).to_bytes(), 200), NOT_APPROVED);
        }),
    ];
    for (what, interrupt) in interruptions {
        let (mut auth, keys) = three_accounts();
        first_of_three(&mut auth, &keys);
        interrupt(&mut auth);
        assert_eq!(nfc(&mut auth, &NEXT, 200), NOT_ALLOWED, "after {what}");
    }
}

#[test]
fn an_account_removed_while_listing_is_no_credentials() {
    let (mut auth, keys) = three_accounts();
    first_of_three(&mut auth, &keys);
    assert_eq!(nfc(&mut auth, &NEXT, 200)[0], 0);
    let (older, _) = &keys[2];
    auth.credentials.device_mut().delete(older).unwrap();
    assert_eq!(nfc(&mut auth, &NEXT, 200), [0x2E]);
    assert_eq!(nfc(&mut auth, &NEXT, 200), NOT_ALLOWED);
}

#[test]
fn a_usb_sign_in_leaves_nothing_to_list() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    let (_, key) = register(&mut auth, 2);
    let request = GetAssertionRequest::new(RP);
    let assertion = sign_in(&mut auth, &request, None, &key);
    assert_eq!(assertion.number_of_credentials, None);
    for transport in [Transport::Usb, Transport::Nfc] {
        assert_eq!(done(&mut auth, &NEXT, transport, 20), NOT_ALLOWED);
    }
}
