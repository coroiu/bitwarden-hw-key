use p256::ecdsa::VerifyingKey;

use super::*;
use crate::credential::MAX_NAME_LEN;
use crate::rng::tests::TestRng;
use crate::store::CAPACITY;
use crate::test_client::{
    verify_attestation, GetAssertionRequest, MakeCredentialRequest, MemStore,
};

const RP: &str = "example.com";
const PIN: &str = "1234";
const FLAG_UP_AT: u8 = 0x41;
const FLAG_UV: u8 = 0x04;

type Auth = Authenticator<MemStore, TestRng>;

fn authenticator() -> Auth {
    Authenticator::new(MemStore::default(), TestRng(1), 0)
}

fn request(user: u8) -> MakeCredentialRequest {
    MakeCredentialRequest::new(RP, &[user])
}

fn rk(user: u8) -> MakeCredentialRequest {
    MakeCredentialRequest {
        rk: Some(true),
        ..request(user)
    }
}

fn prompt(auth: &mut Auth, request: &MakeCredentialRequest, now_ms: u64) -> Prompt {
    match auth.begin(&request.to_bytes(), Transport::Usb, now_ms) {
        Outcome::Pending(prompt) => prompt,
        Outcome::Done(response) => panic!("no prompt, response {response:02x?}"),
    }
}

/// The status of a request that is answered without a prompt.
fn rejected(auth: &mut Auth, message: &[u8]) -> u8 {
    match auth.begin(message, Transport::Usb, 0) {
        Outcome::Done(response) => {
            assert_eq!(response.len(), 1);
            response[0]
        }
        Outcome::Pending(prompt) => panic!("prompted: {prompt:?}"),
    }
}

const APPROVE: Decision = Decision::Approve {
    account: None,
    pin_ok: false,
};

fn register(auth: &mut Auth, request: &MakeCredentialRequest) -> Vec<u8> {
    let prompt = prompt(auth, request, 0);
    auth.resolve(prompt.id, APPROVE, 1).unwrap()
}

fn device_count(auth: &Auth) -> usize {
    auth.credentials().device().list().count()
}

fn fill(auth: &mut Auth) {
    for user in 0..CAPACITY {
        let response = register(auth, &rk(u8::try_from(user).unwrap()));
        assert_eq!(response[0], 0);
    }
}

#[test]
fn approve_attests_and_persists_the_new_key() {
    let mut auth = authenticator();
    let request = rk(1);
    let prompt = prompt(&mut auth, &request, 1000);
    assert_eq!(prompt.kind, PromptKind::Register);
    assert_eq!(prompt.rp_id, RP);
    assert_eq!(prompt.user_name.as_deref(), Some("alice@example.com"));
    assert_eq!(prompt.user_display_name.as_deref(), Some("Alice"));
    assert!(!prompt.needs_pin);
    assert_eq!(prompt.deadline_ms, 1000 + PROMPT_TIMEOUT_MS);
    assert_eq!(auth.pending(), Some(&prompt));
    assert_eq!(device_count(&auth), 0);

    let response = auth.resolve(prompt.id, APPROVE, 2000).unwrap();

    let attestation = verify_attestation(&response, &request);
    assert_eq!(attestation.flags, FLAG_UP_AT);
    assert_eq!(attestation.counter, 0);
    assert_eq!(attestation.credential_id.len(), 16);
    assert_eq!(attestation.credential_id[6] >> 4, 4, "UUIDv4");
    assert_eq!(auth.pending(), None);
    let stored = auth
        .credentials()
        .device()
        .get(&attestation.credential_id)
        .unwrap();
    assert!(stored.discoverable);
    assert_eq!(stored.user_handle, [1]);
    assert_eq!(
        VerifyingKey::from(&stored.private_key.signing_key().unwrap()),
        attestation.public_key
    );
}

#[test]
fn non_discoverable_credentials_are_stored_too() {
    let mut auth = authenticator();
    assert_eq!(register(&mut auth, &request(1))[0], 0);
    let stored: Vec<_> = auth.credentials().device().list().collect();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].discoverable);
}

#[test]
fn deny_timeout_and_cancel_have_their_own_status() {
    for (decision, status) in [
        (Decision::Deny, 0x27),
        (Decision::Timeout, 0x2F),
        (Decision::Cancel, 0x2D),
    ] {
        let mut auth = authenticator();
        let prompt = prompt(&mut auth, &rk(1), 0);
        assert_eq!(auth.resolve(prompt.id, decision, 1).unwrap(), [status]);
        assert_eq!(auth.pending(), None);
        assert_eq!(device_count(&auth), 0);
    }
}

#[test]
fn tick_times_out_at_the_deadline() {
    let mut auth = authenticator();
    assert_eq!(auth.tick(0), None);
    prompt(&mut auth, &rk(1), 500);
    assert_eq!(auth.tick(500 + PROMPT_TIMEOUT_MS - 1), None);
    assert_eq!(auth.tick(500 + PROMPT_TIMEOUT_MS), Some(vec![0x2F]));
    assert_eq!(auth.pending(), None);
    assert_eq!(auth.tick(u64::MAX), None);
}

#[test]
fn late_approval_is_a_timeout() {
    let mut auth = authenticator();
    let prompt = prompt(&mut auth, &rk(1), 0);
    let response = auth.resolve(prompt.id, APPROVE, PROMPT_TIMEOUT_MS);
    assert_eq!(response.unwrap(), [0x2F]);
    assert_eq!(device_count(&auth), 0);
}

#[test]
fn second_request_is_busy_and_stale_ids_are_ignored() {
    let mut auth = authenticator();
    let first = prompt(&mut auth, &rk(1), 0);
    assert_eq!(rejected(&mut auth, &rk(2).to_bytes()), 0x06);
    assert_eq!(rejected(&mut auth, &[0x04]), 0x06);
    assert_eq!(
        auth.resolve(first.id + 1, Decision::Deny, 1),
        Err(ResolveError::NoSuchPrompt)
    );
    assert_eq!(auth.pending(), Some(&first));

    auth.resolve(first.id, Decision::Deny, 1).unwrap();
    assert_eq!(
        auth.resolve(first.id, APPROVE, 2),
        Err(ResolveError::NoSuchPrompt)
    );
    assert_ne!(prompt(&mut auth, &rk(2), 3).id, first.id);
}

#[test]
fn exclude_list_match_is_reported_after_approval() {
    let mut auth = authenticator();
    let id = verify_attestation(&register(&mut auth, &rk(1)), &rk(1)).credential_id;
    let again = MakeCredentialRequest {
        exclude: vec![vec![9; 16], id],
        ..rk(2)
    };

    let prompt = prompt(&mut auth, &again, 0);
    assert_eq!(prompt.kind, PromptKind::ExcludedMatch);
    assert_eq!(auth.resolve(prompt.id, APPROVE, 1).unwrap(), [0x19]);
    assert_eq!(device_count(&auth), 1);
}

#[test]
fn exclude_list_covers_vault_passkeys_of_the_same_relying_party_only() {
    let mut auth = authenticator();
    register(&mut auth, &rk(1));
    let mut vault = auth.credentials().device().list().next().unwrap().clone();
    vault.credential_id = vec![7; 20];
    auth.set_vault_passkeys(vec![vault]);
    let excluding = |rp: &str| MakeCredentialRequest {
        exclude: vec![vec![7; 20]],
        ..MakeCredentialRequest::new(rp, &[2])
    };

    let matched = prompt(&mut auth, &excluding(RP), 0);
    assert_eq!(matched.kind, PromptKind::ExcludedMatch);
    auth.resolve(matched.id, Decision::Deny, 1).unwrap();
    let other = prompt(&mut auth, &excluding("other.test"), 2);
    assert_eq!(other.kind, PromptKind::Register);
}

#[test]
fn full_store_prompts_then_reports_key_store_full() {
    let mut auth = authenticator();
    fill(&mut auth);

    let prompt = prompt(&mut auth, &rk(200), 0);
    assert_eq!(prompt.kind, PromptKind::StorageFull);
    assert_eq!(auth.resolve(prompt.id, APPROVE, 1).unwrap(), [0x28]);
    assert_eq!(device_count(&auth), CAPACITY);
}

#[test]
fn full_store_still_allows_a_replacement() {
    let mut auth = authenticator();
    fill(&mut auth);

    let prompt = prompt(&mut auth, &rk(3), 0);
    assert_eq!(prompt.kind, PromptKind::RegisterReplacesExisting);
    assert_eq!(auth.resolve(prompt.id, APPROVE, 1).unwrap()[0], 0);
    assert_eq!(device_count(&auth), CAPACITY);
}

#[test]
fn rk_replace_keeps_one_credential() {
    let mut auth = authenticator();
    let first = verify_attestation(&register(&mut auth, &rk(1)), &rk(1));

    let prompt = prompt(&mut auth, &rk(1), 0);
    assert_eq!(prompt.kind, PromptKind::RegisterReplacesExisting);
    let response = auth.resolve(prompt.id, APPROVE, 1).unwrap();
    let second = verify_attestation(&response, &rk(1));

    assert_ne!(first.credential_id, second.credential_id);
    assert_eq!(device_count(&auth), 1);
    let stored = auth.credentials().device().list().next().unwrap();
    assert_eq!(stored.credential_id, second.credential_id);
}

#[test]
fn uv_without_a_pin_is_unsupported() {
    let mut auth = authenticator();
    let request = MakeCredentialRequest {
        uv: Some(true),
        ..rk(1)
    };
    assert_eq!(rejected(&mut auth, &request.to_bytes()), 0x2B);
    assert_eq!(auth.pending(), None);
}

#[test]
fn uv_needs_the_pin_and_sets_the_flag() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    let request = MakeCredentialRequest {
        uv: Some(true),
        ..rk(1)
    };
    let pending = prompt(&mut auth, &request, 0);
    assert!(pending.needs_pin);
    assert_eq!(
        auth.resolve(pending.id, APPROVE, 1),
        Err(ResolveError::PinRequired)
    );
    assert_eq!(auth.pending(), Some(&pending));
    assert_eq!(device_count(&auth), 0);

    auth.verify_pin(PIN, 2).unwrap();
    let approve = Decision::Approve {
        account: None,
        pin_ok: true,
    };
    let response = auth.resolve(pending.id, approve, 3).unwrap();
    assert_eq!(
        verify_attestation(&response, &request).flags,
        FLAG_UP_AT | FLAG_UV
    );
}

#[test]
fn open_pin_window_verifies_without_entering_the_pin_again() {
    let mut auth = authenticator();
    auth.set_pin(PIN).unwrap();
    auth.verify_pin(PIN, 0).unwrap();
    let request = MakeCredentialRequest {
        uv: Some(true),
        ..rk(1)
    };
    let pending = prompt(&mut auth, &request, 1);
    assert!(!pending.needs_pin);
    let response = auth.resolve(pending.id, APPROVE, 2).unwrap();
    assert_eq!(
        verify_attestation(&response, &request).flags,
        FLAG_UP_AT | FLAG_UV
    );

    // Not requested, so not claimed, even with the window open.
    let response = register(&mut auth, &rk(2));
    assert_eq!(verify_attestation(&response, &rk(2)).flags, FLAG_UP_AT);

    // Sleep ends the window.
    auth.lock_pin();
    assert!(prompt(&mut auth, &request, 3).needs_pin);
}

#[test]
fn long_names_are_truncated_on_a_char_boundary() {
    let mut auth = authenticator();
    let long = "é".repeat(40);
    let odd = format!("a{long}");
    let request = MakeCredentialRequest {
        rp_name: Some(long.clone()),
        user_name: Some(odd),
        user_display_name: Some(long),
        ..rk(1)
    };

    let pending = prompt(&mut auth, &request, 0);
    let cut = "é".repeat(32);
    assert_eq!(cut.len(), MAX_NAME_LEN);
    assert_eq!(pending.user_display_name.as_ref(), Some(&cut));
    auth.resolve(pending.id, APPROVE, 1).unwrap();

    let stored = auth.credentials().device().list().next().unwrap();
    assert_eq!(stored.rp_name.as_ref(), Some(&cut));
    assert_eq!(stored.user_display_name.as_ref(), Some(&cut));
    assert_eq!(stored.user_name, Some(format!("a{}", "é".repeat(31))));
}

#[test]
fn storage_failure_is_an_error_and_stores_nothing() {
    let storage = MemStore {
        fail: true,
        ..MemStore::default()
    };
    let mut auth = Authenticator::new(storage, TestRng(1), 0);
    assert_eq!(register(&mut auth, &rk(1)), [0x7F]);
    assert_eq!(device_count(&auth), 0);
}

#[test]
fn unacceptable_requests_are_rejected_without_a_prompt() {
    let mut auth = authenticator();
    let cases = [
        (
            MakeCredentialRequest {
                algorithms: vec![-257, -8],
                ..rk(1)
            },
            0x26,
        ),
        (
            MakeCredentialRequest {
                up: Some(false),
                ..rk(1)
            },
            0x2C,
        ),
        (MakeCredentialRequest::new("", &[1]), 0x03),
        (MakeCredentialRequest::new(&"a".repeat(254), &[1]), 0x03),
        (MakeCredentialRequest::new(RP, &[]), 0x03),
        (MakeCredentialRequest::new(RP, &[1; 65]), 0x03),
    ];
    for (request, status) in cases {
        assert_eq!(rejected(&mut auth, &request.to_bytes()), status);
    }
}

#[test]
fn es256_is_found_among_other_algorithms() {
    let mut auth = authenticator();
    let request = MakeCredentialRequest {
        algorithms: vec![-257, -7],
        ..rk(1)
    };
    prompt(&mut auth, &request, 0);
}

#[test]
fn malformed_messages_are_rejected() {
    let mut auth = authenticator();
    let mut trailing = rk(1).to_bytes();
    trailing.push(0);
    let mut nested = vec![0x01];
    nested.extend([0x81; 1000]);
    nested.push(0);
    for (message, status) in [
        (vec![], 0x03),
        (vec![0x06], 0x01),       // clientPin
        (vec![0x01], 0x12),       // no parameters
        (vec![0x01, 0xA1], 0x12), // cut short
        (vec![0x01, 0x80], 0x11), // not a map
        (vec![0x01, 0xA0], 0x14), // empty map
        (vec![0x01, 0xA1, 0x01, 0x00], 0x11),
        (trailing, 0x12),
        (nested, 0x12),
        (vec![0x01; 1201], 0x39),
    ] {
        assert_eq!(rejected(&mut auth, &message), status, "{message:02x?}");
    }
    assert_eq!(auth.pending(), None);
}

#[test]
fn get_info_reports_whether_a_pin_is_set() {
    let mut auth = authenticator();
    let info = |auth: &mut Auth| match auth.begin(&[0x04], Transport::Nfc, 0) {
        Outcome::Done(response) => response,
        Outcome::Pending(prompt) => panic!("prompted: {prompt:?}"),
    };
    let expected = |pin_set| [&[0u8], crate::info::get_info(pin_set).unwrap().as_slice()].concat();
    assert_eq!(info(&mut auth), expected(false));
    auth.set_pin(PIN).unwrap();
    assert_eq!(info(&mut auth), expected(true));
}

fn register_probe() -> Vec<u8> {
    MakeCredentialRequest {
        pin_uv_auth_param: Some(Vec::new()),
        ..rk(1)
    }
    .to_bytes()
}

fn sign_in_probe() -> Vec<u8> {
    GetAssertionRequest {
        pin_uv_auth_param: Some(Vec::new()),
        ..GetAssertionRequest::new(RP)
    }
    .to_bytes()
}

#[test]
fn zero_length_pin_auth_asks_for_a_touch_and_stores_or_signs_nothing() {
    for pin_set in [false, true] {
        let mut auth = authenticator();
        register(&mut auth, &rk(9));
        if pin_set {
            auth.set_pin(PIN).unwrap();
        }
        let status = if pin_set { 0x31 } else { 0x35 };
        let before: Vec<_> = auth.credentials().device().list().cloned().collect();
        for message in [register_probe(), sign_in_probe()] {
            let Outcome::Pending(prompt) = auth.begin(&message, Transport::Usb, 0) else {
                panic!("no prompt");
            };
            assert_eq!(prompt.kind, PromptKind::Selection);
            assert_eq!(prompt.rp_id, "");
            assert!(!prompt.needs_pin);
            assert_eq!(auth.resolve(prompt.id, APPROVE, 1).unwrap(), [status]);
        }
        let after: Vec<_> = auth.credentials().device().list().cloned().collect();
        assert_eq!(after, before);
    }
}

#[test]
fn an_unanswered_probe_ends_like_any_prompt() {
    for (decision, status) in [
        (Decision::Deny, 0x27),
        (Decision::Timeout, 0x2F),
        (Decision::Cancel, 0x2D),
    ] {
        let mut auth = authenticator();
        let Outcome::Pending(prompt) = auth.begin(&register_probe(), Transport::Usb, 0) else {
            panic!("no prompt");
        };
        assert_eq!(auth.resolve(prompt.id, decision, 1).unwrap(), [status]);
        assert_eq!(device_count(&auth), 0);
    }
}

#[test]
fn a_non_empty_pin_auth_is_rejected_without_a_prompt() {
    let mut auth = authenticator();
    register(&mut auth, &rk(9));
    for (protocol, status) in [(None, 0x14), (Some(1), 0x02), (Some(2), 0x02)] {
        let make = MakeCredentialRequest {
            pin_uv_auth_param: Some(vec![0; 16]),
            pin_uv_auth_protocol: protocol,
            ..rk(1)
        };
        let get = GetAssertionRequest {
            pin_uv_auth_param: Some(vec![0; 16]),
            pin_uv_auth_protocol: protocol,
            ..GetAssertionRequest::new(RP)
        };
        assert_eq!(rejected(&mut auth, &make.to_bytes()), status);
        assert_eq!(rejected(&mut auth, &get.to_bytes()), status);
    }
    assert_eq!(auth.pending(), None);
    assert_eq!(device_count(&auth), 1);
}

#[test]
fn only_a_stored_on_leaves_nfc_on() {
    for (value, enabled) in [(None, true), (Some(1), true), (Some(0), false), (Some(0xFF), false)] {
        let mut store = MemStore::default();
        if let Some(byte) = value {
            store.map.insert("nfc".to_owned(), vec![byte]);
        }
        let auth = Authenticator::new(store, TestRng(1), 0);
        assert_eq!(auth.nfc_enabled(), enabled, "{value:?}");
    }
}

#[test]
fn refused_vault_passkeys_stay_out() {
    let mut auth = Authenticator::new(MemStore::default(), TestRng(1), 0);
    auth.refuse_vault_passkeys();
    let vault = CredentialRecord {
        source: Source::Vault { item_id: None },
        credential_id: vec![1; 16],
        rp_id: "example.com".to_owned(),
        rp_id_hash: rp_id_hash("example.com"),
        user_handle: vec![1],
        user_name: None,
        user_display_name: None,
        rp_name: None,
        private_key: PrivateKey::from_pkcs8_der(vec![1]),
        algorithm: Algorithm::Es256,
        discoverable: true,
        counter: 0,
        created_seq: 0,
        creation_date: None,
    };
    auth.set_vault_passkeys(vec![vault]);
    assert_eq!(auth.list_credentials().len(), 0);
}
