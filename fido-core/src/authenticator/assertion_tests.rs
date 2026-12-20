use base64::{engine::general_purpose::STANDARD, Engine};
use p256::ecdsa::VerifyingKey;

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

/// The first tap: refused, leaving an arm-only prompt.
fn first_tap(auth: &mut Auth, message: &[u8], now_ms: u64) -> Prompt {
    assert_eq!(nfc(auth, message, now_ms), NOT_APPROVED);
    let prompt = auth.pending().expect("a prompt").clone();
    assert!(prompt.arm_only);
    assert_eq!(prompt.transport, Transport::Nfc);
    prompt
}

fn arm(auth: &mut Auth, message: &[u8], account: Option<usize>, now_ms: u64) {
    let prompt = first_tap(auth, message, now_ms);
    assert_eq!(
        auth.resolve(prompt.id, approve(account), now_ms).unwrap(),
        [0u8; 0]
    );
    assert_eq!(auth.take_response(prompt.id), None);
    assert!(auth.is_armed(now_ms));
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
    assert!(!prompt.arm_only);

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
fn two_taps_arm_then_complete_once() {
    let mut auth = authenticator();
    let (_, key) = register(&mut auth, 1);
    let request = GetAssertionRequest::new(RP);
    let message = request.to_bytes();

    arm(&mut auth, &message, None, 100);
    assert_eq!(auth.pending(), None);
    let response = nfc(&mut auth, &message, 200);
    let _ = verify_assertion(&response, &request, &key);
    assert!(!auth.is_armed(200));

    // Single use: the next tap starts over.
    first_tap(&mut auth, &message, 300);
}

#[test]
fn two_taps_register() {
    let mut auth = authenticator();
    let request = registration(1);
    arm(&mut auth, &request.to_bytes(), None, 0);
    assert!(auth.list_credentials().is_empty());

    let _ = verify_attestation(&nfc(&mut auth, &request.to_bytes(), 1), &request);
    assert_eq!(auth.list_credentials().len(), 1);
}

#[test]
fn an_approval_expires() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    let message = GetAssertionRequest::new(RP).to_bytes();

    arm(&mut auth, &message, None, 100);
    assert!(auth.is_armed(100 + ARM_TIMEOUT_MS - 1));
    assert!(!auth.is_armed(100 + ARM_TIMEOUT_MS));
    first_tap(&mut auth, &message, 100 + ARM_TIMEOUT_MS);
}

#[test]
fn an_unmatched_tap_does_not_consume_the_approval() {
    let mut auth = authenticator();
    let (_, key) = register(&mut auth, 1);
    let other = MakeCredentialRequest::new("other.test", &[1]);
    let request = GetAssertionRequest::new(RP);
    let message = request.to_bytes();
    arm(&mut auth, &message, None, 0);

    // Another relying party, another operation, another account.
    for unmatched in [other.to_bytes(), registration(2).to_bytes(), vec![0x0B]] {
        let prompt = first_tap(&mut auth, &unmatched, 1);
        assert!(auth.is_armed(1));
        auth.resolve(prompt.id, Decision::Cancel, 1).unwrap();
    }
    let _ = verify_assertion(&nfc(&mut auth, &message, 2), &request, &key);
}

#[test]
fn an_approval_is_bound_to_the_picked_account() {
    let mut auth = authenticator();
    let (first, first_key) = register(&mut auth, 1);
    let (second, _) = register(&mut auth, 2);
    let request = GetAssertionRequest::new(RP);
    arm(&mut auth, &request.to_bytes(), Some(1), 0);

    let only_second = GetAssertionRequest {
        allow: vec![second],
        ..GetAssertionRequest::new(RP)
    };
    let prompt = first_tap(&mut auth, &only_second.to_bytes(), 1);
    auth.resolve(prompt.id, Decision::Cancel, 1).unwrap();

    let response = nfc(&mut auth, &request.to_bytes(), 2);
    let assertion = verify_assertion(&response, &request, &first_key);
    assert_eq!(assertion.credential_id, first);
    assert!(assertion.user_selected);
}

#[test]
fn a_waiting_tap_prompt_still_serves_the_retap() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    let message = GetAssertionRequest::new(RP).to_bytes();
    let prompt = first_tap(&mut auth, &message, 0);

    // The reader taps again before the press: same answer, same prompt.
    assert_eq!(nfc(&mut auth, &[0x04], 1)[0], 0);
    assert_eq!(nfc(&mut auth, &message, 1), NOT_APPROVED);
    assert_eq!(auth.pending(), Some(&prompt));
    // Anything else needing the user is busy, on either transport.
    assert_eq!(nfc(&mut auth, &[0x0B], 1), [0x06]);
    assert_eq!(done(&mut auth, &message, Transport::Usb, 1), [0x06]);
    // Unanswered, it times out with nothing to send and nothing armed.
    assert_eq!(auth.tick(PROMPT_TIMEOUT_MS), None);
    assert_eq!(auth.pending(), None);
    assert!(!auth.is_armed(PROMPT_TIMEOUT_MS));
}

#[test]
fn a_verified_tap_needs_the_pin_once() {
    let mut auth = authenticator();
    let (_, key) = register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    let request = GetAssertionRequest {
        uv: Some(true),
        ..GetAssertionRequest::new(RP)
    };
    let prompt = first_tap(&mut auth, &request.to_bytes(), 0);
    assert!(prompt.needs_pin);
    assert_eq!(
        auth.resolve(prompt.id, approve(None), 1),
        Err(ResolveError::PinRequired)
    );
    let with_pin = Decision::Approve {
        account: None,
        pin_ok: true,
    };
    auth.resolve(prompt.id, with_pin, 2).unwrap();
    let response = nfc(&mut auth, &request.to_bytes(), 3);
    assert_eq!(
        verify_assertion(&response, &request, &key).flags,
        FLAG_UP | FLAG_UV
    );
}

#[test]
fn held_tap_prompts_like_usb() {
    let mut auth = authenticator();
    auth.set_nfc_consent(NfcConsent::HeldTap);
    let outcome = auth.begin(&[0x0B], Transport::Nfc, 0);
    let Outcome::Pending(prompt) = outcome else {
        panic!("not pending: {outcome:?}");
    };
    assert!(!prompt.arm_only);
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

/// Approving a registration must not let the next tap sign in with a passkey
/// whose ID the host chose as `user.id`.
fn assert_no_sign_in_after(
    auth: &mut Auth,
    registration: &MakeCredentialRequest,
    kind: PromptKind,
) {
    let victim = registration.user_id.clone();
    let prompt = first_tap(auth, &registration.to_bytes(), 0);
    assert_eq!(prompt.kind, kind);
    auth.resolve(prompt.id, approve(None), 0).unwrap();
    let request = GetAssertionRequest {
        allow: vec![victim],
        ..GetAssertionRequest::new(RP)
    };
    first_tap(auth, &request.to_bytes(), 1);
    assert!(auth.is_armed(1), "not consumed");
}

fn victim_registration() -> MakeCredentialRequest {
    MakeCredentialRequest {
        rk: Some(true),
        ..MakeCredentialRequest::new(RP, &[7; 16])
    }
}

#[test]
fn a_register_approval_does_not_sign() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "victim", 0)]);
    assert_no_sign_in_after(&mut auth, &victim_registration(), PromptKind::Register);
}

#[test]
fn an_excluded_match_approval_does_not_sign() {
    let mut auth = authenticator();
    auth.set_vault_passkeys(vec![vault_passkey(7, "victim", 0)]);
    let request = MakeCredentialRequest {
        exclude: vec![vec![7; 16]],
        ..victim_registration()
    };
    assert_no_sign_in_after(&mut auth, &request, PromptKind::ExcludedMatch);
}

#[test]
fn a_storage_full_approval_does_not_sign() {
    let mut auth = authenticator();
    for user in 0..crate::store::CAPACITY {
        register(&mut auth, u8::try_from(user).unwrap() + 100);
    }
    auth.set_vault_passkeys(vec![vault_passkey(7, "victim", 0)]);
    assert_no_sign_in_after(&mut auth, &victim_registration(), PromptKind::StorageFull);
}

#[test]
fn a_registration_approval_covers_only_what_was_shown() {
    let shown = registration(1);
    let changed = [
        MakeCredentialRequest {
            rk: None,
            ..shown.clone()
        },
        MakeCredentialRequest {
            user_name: Some("mallory".to_owned()),
            ..shown.clone()
        },
        MakeCredentialRequest {
            user_display_name: Some("Mallory".to_owned()),
            ..shown.clone()
        },
    ];
    for request in changed {
        let mut auth = authenticator();
        arm(&mut auth, &shown.to_bytes(), None, 0);
        first_tap(&mut auth, &request.to_bytes(), 1);
        assert!(auth.is_armed(1));
        assert!(auth.list_credentials().is_empty());
    }
}

#[test]
fn a_changed_retap_is_not_the_waiting_request() {
    let mut auth = authenticator();
    first_tap(&mut auth, &registration(1).to_bytes(), 0);
    let changed = MakeCredentialRequest {
        user_name: Some("mallory".to_owned()),
        ..registration(1)
    };
    assert_eq!(nfc(&mut auth, &changed.to_bytes(), 1), [0x06]);
}

#[test]
fn a_wrong_pin_drops_an_approval() {
    let mut auth = authenticator();
    register(&mut auth, 1);
    auth.set_pin(PIN).unwrap();
    arm(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), None, 0);

    assert!(auth.verify_pin("9999", 1).is_err());
    assert!(!auth.is_armed(1));
}

#[test]
fn a_later_deny_drops_an_approval() {
    for transport in [Transport::Usb, Transport::Nfc] {
        let mut auth = authenticator();
        register(&mut auth, 1);
        arm(&mut auth, &GetAssertionRequest::new(RP).to_bytes(), None, 0);

        let _ = auth.begin(&[0x0B], transport, 1);
        let id = auth.pending().expect("a prompt").id;
        auth.resolve(id, Decision::Deny, 2).unwrap();
        assert!(!auth.is_armed(2), "{transport:?}");
    }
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
