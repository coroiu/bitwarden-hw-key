use p256::ecdsa::VerifyingKey;
use p256::pkcs8::EncodePrivateKey;

use super::*;
use crate::authenticator::{NfcNotice, NfcOperation, NfcOutcome};
use crate::credential::{rp_id_hash, Algorithm, CredentialRecord, PrivateKey, Source};
use crate::rng::{self, tests::TestRng};
use crate::test_client::{
    verify_assertion, verify_attestation, GetAssertionRequest, MakeCredentialRequest, MemStore,
};

const PIN: &str = "1234";
const DENIED: [u8; 3] = [0x27, 0x90, 0x00];

fn select(aid: &[u8]) -> Vec<u8> {
    let lc = u8::try_from(aid.len()).unwrap();
    [&[0x00, 0xA4, 0x04, 0x00, lc][..], aid, &[0x00]].concat()
}

/// `NFCCTAP_MSG` as a reader sends it: chained parts, then the last one.
fn message(p1: u8, payload: &[u8]) -> Vec<Vec<u8>> {
    let parts: Vec<&[u8]> = payload.chunks(250).collect();
    let last = parts.len() - 1;
    let apdu = |(i, part): (usize, &&[u8])| {
        let cla = if i == last { 0x80 } else { 0x90 };
        let lc = u8::try_from(part.len()).unwrap();
        let mut apdu = [&[cla, 0x10, p1, 0x00, lc][..], part].concat();
        if i == last {
            apdu.push(0x00);
        }
        apdu
    };
    parts.iter().enumerate().map(apdu).collect()
}

/// An extended length command APDU asking for up to 65536 bytes.
fn extended(header: [u8; 4], data: &[u8]) -> Vec<u8> {
    let lc = u16::try_from(data.len()).unwrap().to_be_bytes();
    [&header[..], &[0x00], &lc, data, &[0x00, 0x00]].concat()
}

/// `NFCCTAP_GETRESPONSE`, which is not supported.
fn poll_apdu(p1: u8) -> [u8; 5] {
    [0x80, 0x11, p1, 0x00, 0x00]
}

struct Tag {
    auth: Authenticator<MemStore, TestRng>,
    nfc: Nfc,
}

impl Tag {
    fn new() -> Self {
        let mut tag = Self {
            auth: Authenticator::new(MemStore::default(), TestRng(1), 0),
            nfc: Nfc::new(),
        };
        tag.tap(0);
        tag
    }

    /// A tag whose user set a PIN and started NFC mode.
    fn in_mode() -> Self {
        let mut tag = Self::new();
        tag.start_mode(0);
        tag
    }

    fn start_mode(&mut self, now_ms: u64) {
        if !self.auth.pin().is_set() {
            self.auth.set_pin(PIN).unwrap();
        }
        self.auth.start_nfc_mode(PIN, now_ms).unwrap();
    }

    fn apdu(&mut self, command: &[u8], now_ms: u64) -> Vec<u8> {
        let response = self.nfc.apdu(&mut self.auth, command, now_ms);
        assert!(command.len() <= 261 && response.len() <= 258);
        response
    }

    /// Brings the tag into the field and selects the application.
    fn tap(&mut self, now_ms: u64) {
        let response = self.apdu(&select(&AID), now_ms);
        assert_eq!(response, b"FIDO_2_0\x90\x00");
    }

    fn field_off(&mut self, _now_ms: u64) {
        self.nfc.field_off();
    }

    /// Sends a whole request; returns the answer to its last part.
    fn send(&mut self, p1: u8, payload: &[u8], now_ms: u64) -> Vec<u8> {
        let mut parts = message(p1, payload);
        let last = parts.pop().unwrap();
        for part in parts {
            assert_eq!(self.apdu(&part, now_ms), [0x90, 0x00]);
        }
        self.apdu(&last, now_ms)
    }

    /// Fetches the rest of a response; returns it whole with the frame sizes.
    fn drain(&mut self, mut response: Vec<u8>, now_ms: u64) -> (Vec<u8>, Vec<usize>) {
        let mut data = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let sw = response.split_off(response.len() - 2);
            sizes.push(response.len());
            data.extend(response);
            if sw == [0x90, 0x00] {
                return (data, sizes);
            }
            assert_eq!(sw[0], 0x61, "status word {sw:02X?}");
            response = self.apdu(&[0x00, 0xC0, 0x00, 0x00, sw[1]], now_ms);
        }
    }

    /// Adds a discoverable vault passkey with a credential ID of `id_len`
    /// bytes, returning its public key.
    fn vault_passkey(&mut self, id_len: usize) -> VerifyingKey {
        let key = rng::signing_key(&mut TestRng(9));
        let der = p256::SecretKey::from(&key).to_pkcs8_der().unwrap();
        self.auth.set_vault_passkeys(vec![CredentialRecord {
            source: Source::Vault {
                item_id: Some("item".to_owned()),
            },
            credential_id: vec![0x5A; id_len],
            rp_id_hash: rp_id_hash("example.com"),
            rp_id: "example.com".to_owned(),
            user_handle: vec![1],
            user_name: None,
            user_display_name: None,
            rp_name: None,
            private_key: PrivateKey::from_pkcs8_der(der.as_bytes().to_vec()),
            algorithm: Algorithm::Es256,
            discoverable: true,
            counter: 0,
            created_seq: 0,
            creation_date: None,
        }]);
        VerifyingKey::from(&key)
    }
}

fn registration() -> MakeCredentialRequest {
    MakeCredentialRequest::new("example.com", &[1])
}

#[test]
fn select_answers_the_version_only_for_the_fido_aid() {
    let mut tag = Tag::new();
    tag.field_off(0);
    let ndef = [0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01];
    assert_eq!(tag.apdu(&select(&ndef), 0), [0x6A, 0x82]);
    assert_eq!(tag.apdu(&select(&AID[..7]), 0), [0x6A, 0x82]);
    // Nothing is selected, so there is no application to talk to.
    assert_eq!(tag.send(0x00, &[0x04], 0), [0x69, 0x85]);
    tag.tap(0);
    let info = tag.send(0x00, &[0x04], 0);
    assert_eq!(info[0], 0x00);
    assert_eq!(info[info.len() - 2..], [0x90, 0x00]);
}

#[test]
fn a_chained_600_byte_registration_completes_in_nfc_mode() {
    let mut tag = Tag::in_mode();
    let mut request = registration();
    request.rp_name = Some("x".repeat(480));
    let bytes = request.to_bytes();
    assert!(bytes.len() >= 600, "{}", bytes.len());
    assert_eq!(message(0x00, &bytes).len(), 3);

    let first = tag.send(0x00, &bytes, 0);
    let (response, _) = tag.drain(first, 0);
    let attestation = verify_attestation(&response, &request);
    assert_eq!(attestation.flags & 0x04, 0x04, "the PIN was verified: UV");
    assert_eq!(tag.auth.credentials().device().list().count(), 1);
    assert!(!tag.auth.is_nfc_mode(0), "one operation");
}

#[test]
fn a_900_byte_response_is_fetched_with_get_response() {
    for (max_frame, expected) in [(None, 240), (Some(1000), 256), (Some(100), 100)] {
        let mut tag = Tag::in_mode();
        if let Some(bytes) = max_frame {
            tag.nfc.set_max_frame(bytes);
        }
        let public_key = tag.vault_passkey(780);
        let request = GetAssertionRequest::new("example.com");
        let first = tag.send(0x80, &request.to_bytes(), 100);
        let (response, sizes) = tag.drain(first, 200);
        assert!(response.len() >= 900, "{}", response.len());
        let (last, full) = sizes.split_last().unwrap();
        assert!(full.iter().all(|&s| s == expected), "{sizes:?}");
        assert!(*last <= expected);
        let _ = verify_assertion(&response, &request, &public_key);
        // Nothing is left to fetch.
        assert_eq!(tag.apdu(&[0x00, 0xC0, 0, 0, 0], 200), [0x69, 0x85]);
    }
}

#[test]
fn status_words_count_down_and_another_command_drops_the_rest() {
    let mut tag = Tag::new();
    tag.nfc.set_max_frame(10);
    let get_response = [0x00, 0xC0, 0x00, 0x00, 0x04];
    let first = tag.send(0x00, &[0x04], 0);
    let total = first.len() - 2 + usize::from(first[11]);
    assert_eq!(first[10], 0x61);
    // The reader's `Le` limits a frame too.
    let second = tag.apdu(&get_response, 0);
    assert_eq!(second.len(), 6);
    assert_eq!(usize::from(second[5]), total - 14);
    tag.tap(0);
    assert_eq!(tag.apdu(&get_response, 0), [0x69, 0x85]);
}

#[test]
fn unknown_and_malformed_commands_are_refused() {
    let mut tag = Tag::new();
    assert_eq!(tag.apdu(&[0x00, 0x01, 0x00, 0x00], 0), [0x6D, 0x00]);
    assert_eq!(tag.apdu(&[0x80, 0x12, 0x00, 0x00], 0), [0x6D, 0x00]);
    assert_eq!(tag.apdu(&[0xB0, 0x10, 0x00, 0x00], 0), [0x6E, 0x00]);
    assert_eq!(tag.apdu(&[0x10, 0xA4, 0x04, 0x00], 0), [0x68, 0x84]);
    assert_eq!(tag.apdu(&[0x00, 0xA4, 0x00, 0x00], 0), [0x6A, 0x86]);
    for bad in [
        &[0x80, 0x10, 0x00][..],
        &[0x80, 0x10, 0x00, 0x00, 0x05, 0x04],
        &[0x80, 0x10, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00],
        // Extended length: a truncated field, short data, an empty `Lc` and a
        // one byte `Le`.
        &[0x80, 0x10, 0x00, 0x00, 0x00, 0x00],
        &[0x80, 0x10, 0x00, 0x00, 0x00, 0x00, 0x02, 0x04],
        &[0x80, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04],
        &[0x80, 0x10, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00],
    ] {
        assert_eq!(tag.apdu(bad, 0), [0x67, 0x00], "{bad:02X?}");
    }
    assert_eq!(tag.apdu(&poll_apdu(0x00), 0), [0x6D, 0x00]);
}

#[test]
fn a_chain_is_capped_at_the_message_size() {
    let mut tag = Tag::new();
    let part = [&[0x90, 0x10, 0x00, 0x00, 240][..], &[0; 240]].concat();
    for _ in 0..5 {
        assert_eq!(tag.apdu(&part, 0), [0x90, 0x00]);
    }
    assert_eq!(tag.apdu(&part, 0), [0x67, 0x00]);
    // The chain is gone: the next command stands alone.
    assert_eq!(tag.send(0x00, &[0x04], 0)[0], 0x00);
}

#[test]
fn field_off_and_other_commands_drop_a_half_sent_request() {
    for interrupt in [true, false] {
        let mut tag = Tag::new();
        let part = [0x90, 0x10, 0x00, 0x00, 0x01, 0xFF];
        assert_eq!(tag.apdu(&part, 0), [0x90, 0x00]);
        if interrupt {
            tag.field_off(0);
        }
        tag.tap(0);
        assert_eq!(tag.send(0x00, &[0x04], 0)[0], 0x00);
    }
}

#[test]
fn a_tap_that_needs_the_user_is_refused_outside_nfc_mode() {
    let mut tag = Tag::new();
    let request = registration();
    assert_eq!(tag.send(0x00, &request.to_bytes(), 0), DENIED);
    assert_eq!(tag.auth.pending(), None, "nothing is left to approve");
    assert_eq!(tag.auth.credentials().device().list().count(), 0);
    assert_eq!(
        tag.auth.take_nfc_notice(),
        Some(NfcNotice::NeedsNfcMode {
            rp_id: "example.com".to_owned()
        })
    );
    // Starting the mode afterwards does not revive the refused request.
    tag.start_mode(10);
    assert_eq!(tag.auth.credentials().device().list().count(), 0);
    assert_eq!(tag.auth.take_nfc_notice(), None);
}

#[test]
fn nfc_mode_carries_out_one_operation_then_ends() {
    let mut tag = Tag::in_mode();
    let request = registration();
    let bytes = request.to_bytes();
    let first = tag.send(0x00, &bytes, 1_000);
    let (response, _) = tag.drain(first, 1_000);
    let _ = verify_attestation(&response, &request);
    assert_eq!(
        tag.auth.take_nfc_notice(),
        Some(NfcNotice::Done {
            operation: NfcOperation::Register,
            outcome: NfcOutcome::Succeeded,
            rp_id: "example.com".to_owned(),
            account: request.user_name.clone(),
            client_chooses: false,
        })
    );
    // The same request again is a tap that needs the user, outside the mode.
    assert_eq!(tag.send(0x00, &bytes, 1_001), DENIED);
}

#[test]
fn what_android_sends_first_does_not_use_the_mode_up() {
    let mut tag = Tag::in_mode();
    let probe = MakeCredentialRequest {
        pin_uv_auth_param: Some(Vec::new()),
        ..registration()
    }
    .to_bytes();
    // getInfo, the zero-length pinUvAuthParam touch probe, and
    // authenticatorSelection, which is answered in the mode.
    assert_eq!(tag.send(0x80, &[0x04], 1)[0], 0x00);
    assert_eq!(tag.send(0x80, &probe, 2), [0x31, 0x90, 0x00]);
    assert_eq!(tag.send(0x80, &[0x0B], 3), [0x00, 0x90, 0x00]);
    // An unprompted up=false pre-flight for a credential that is not here,
    // and a sign-in with nothing to sign in with.
    let nothing = GetAssertionRequest::new("example.com").to_bytes();
    assert_eq!(tag.send(0x80, &nothing, 4), [0x2E, 0x90, 0x00]);
    assert!(tag.auth.is_nfc_mode(5));
    assert_eq!(tag.auth.take_nfc_notice(), None);
    // Dropping out of the field and tapping again does not end it either.
    tag.field_off(6);
    tag.tap(7);
    assert!(tag.auth.is_nfc_mode(8));
    let request = registration();
    let first = tag.send(0x00, &request.to_bytes(), 8);
    let _ = verify_attestation(&tag.drain(first, 8).0, &request);
}

#[test]
fn nfc_mode_ends_on_its_timeout_and_a_selection_outside_it_is_refused() {
    let mut tag = Tag::in_mode();
    assert_eq!(tag.send(0x80, &[0x0B], 59_999), [0x00, 0x90, 0x00]);
    assert_eq!(tag.send(0x80, &[0x0B], 60_000), DENIED);
}

#[test]
fn a_sign_in_claims_uv_and_no_pick() {
    let mut tag = Tag::in_mode();
    let public_key = tag.vault_passkey(16);
    let request = GetAssertionRequest::new("example.com");
    let first = tag.send(0x80, &request.to_bytes(), 1);
    let (response, _) = tag.drain(first, 1);
    let assertion = verify_assertion(&response, &request, &public_key);
    assert_eq!(assertion.flags & 0x04, 0x04, "UV");
    assert!(!assertion.user_selected, "nobody picked it on the device");
    assert!(matches!(
        tag.auth.take_nfc_notice(),
        Some(NfcNotice::Done {
            operation: NfcOperation::SignIn,
            outcome: NfcOutcome::Succeeded,
            ..
        })
    ));
}

#[test]
fn an_extended_length_select_and_get_info_are_answered() {
    let mut tag = Tag::new();
    tag.field_off(0);
    // The bytes Android sends first. Refusing them makes it fall back to U2F.
    let select = [
        0x00, 0xA4, 0x04, 0x00, 0x00, 0x00, 0x08, 0xA0, 0x00, 0x00, 0x06, 0x47, 0x2F, 0x00, 0x01,
        0x00, 0x00,
    ];
    assert_eq!(tag.nfc.apdu(&mut tag.auth, &select, 0), b"FIDO_2_0\x90\x00");
    let get_info = [0x80, 0x10, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00];
    let info = tag.nfc.apdu(&mut tag.auth, &get_info, 0);
    assert_eq!(info[0], 0x00);
    assert_eq!(info[info.len() - 2..], [0x90, 0x00]);
}

#[test]
fn an_extended_length_request_is_answered_in_one_response() {
    let mut tag = Tag::in_mode();
    let public_key = tag.vault_passkey(780);
    let request = GetAssertionRequest::new("example.com");
    let apdu = extended([0x80, 0x10, 0x00, 0x00], &request.to_bytes());
    let mut response = tag.nfc.apdu(&mut tag.auth, &apdu, 0);
    assert_eq!(response.split_off(response.len() - 2), [0x90, 0x00]);
    assert!(response.len() >= 900, "{}", response.len());
    let _ = verify_assertion(&response, &request, &public_key);
}

#[test]
fn an_extended_le_still_limits_the_response() {
    let mut tag = Tag::new();
    let apdu = [0x80, 0x10, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x14];
    let first = tag.nfc.apdu(&mut tag.auth, &apdu, 0);
    assert_eq!(first.len(), 22);
    assert_eq!(first[20], 0x61);
}

#[test]
fn the_accounts_are_listed_within_one_activation_only() {
    let mut tag = Tag::new();
    for user in [1, 2] {
        tag.start_mode(0);
        let request = MakeCredentialRequest {
            rk: Some(true),
            ..MakeCredentialRequest::new("example.com", &[user])
        };
        let response = tag.send(0x00, &request.to_bytes(), 1);
        assert_eq!(tag.drain(response, 1).0[0], 0);
    }
    let request = GetAssertionRequest::new("example.com").to_bytes();
    let next = message(0x00, &[0x08]).remove(0);
    let sign_in = |tag: &mut Tag| {
        tag.start_mode(2);
        let response = tag.send(0x00, &request, 3);
        assert_eq!(tag.drain(response, 3).0[0], 0);
    };

    // Fetching a chained response is not another command.
    sign_in(&mut tag);
    let response = tag.apdu(&next, 4);
    assert_eq!(tag.drain(response, 4).0[0], 0);

    sign_in(&mut tag);
    tag.field_off(4);
    assert_eq!(tag.apdu(&next, 4), [0x69, 0x85]);
    tag.tap(5);
    assert_eq!(tag.apdu(&next, 5), [0x30, 0x90, 0x00]);

    sign_in(&mut tag);
    tag.tap(6);
    assert_eq!(tag.apdu(&next, 6), [0x30, 0x90, 0x00]);
}
