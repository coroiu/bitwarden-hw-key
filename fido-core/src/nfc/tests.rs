use p256::ecdsa::VerifyingKey;
use p256::pkcs8::EncodePrivateKey;

use super::*;
use crate::authenticator::{NfcConsent, PROMPT_TIMEOUT_MS};
use crate::credential::{rp_id_hash, Algorithm, CredentialRecord, PrivateKey, Source};
use crate::rng::{self, tests::TestRng};
use crate::test_client::{
    verify_assertion, verify_attestation, GetAssertionRequest, MakeCredentialRequest, MemStore,
};

const APPROVE: Decision = Decision::Approve {
    account: None,
    pin_ok: false,
};

/// The keepalive asking for user presence.
const WAITING: [u8; 3] = [0x02, 0x91, 0x00];
const DENIED: [u8; 3] = [0x27, 0x90, 0x00];
const CANCELLED: [u8; 3] = [0x2D, 0x90, 0x00];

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

    fn held() -> Self {
        let mut tag = Self::new();
        tag.auth.set_nfc_consent(NfcConsent::HeldTap);
        tag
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

    fn field_off(&mut self, now_ms: u64) {
        self.nfc.field_off(&mut self.auth, now_ms);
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

    fn approve(&mut self, now_ms: u64) -> Vec<u8> {
        let id = self.auth.pending().expect("a prompt").id;
        self.auth.resolve(id, APPROVE, now_ms).unwrap()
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
fn a_chained_600_byte_registration_completes_on_the_second_tap() {
    let mut tag = Tag::new();
    let mut request = registration();
    request.rp_name = Some("x".repeat(480));
    let bytes = request.to_bytes();
    assert!(bytes.len() >= 600, "{}", bytes.len());
    assert_eq!(message(0x00, &bytes).len(), 3);

    assert_eq!(tag.send(0x00, &bytes, 0), DENIED);
    tag.field_off(10);
    assert_eq!(tag.approve(1_000), Vec::<u8>::new());
    tag.field_off(1_500);
    assert!(tag.auth.is_armed(2_000), "the arm outlives the field");

    tag.tap(2_000);
    let first = tag.send(0x00, &bytes, 2_000);
    let (response, _) = tag.drain(first, 2_000);
    let _ = verify_attestation(&response, &request);
}

#[test]
fn a_900_byte_response_is_fetched_with_get_response() {
    for (max_frame, expected) in [(None, 240), (Some(1000), 256), (Some(100), 100)] {
        let mut tag = Tag::held();
        if let Some(bytes) = max_frame {
            tag.nfc.set_max_frame(bytes);
        }
        let public_key = tag.vault_passkey(780);
        let request = GetAssertionRequest::new("example.com");
        assert_eq!(tag.send(0x80, &request.to_bytes(), 0), WAITING);
        let resolved = tag.approve(100);
        assert!(resolved.len() >= 900, "{}", resolved.len());

        let first = tag.apdu(&poll_apdu(0x00), 200);
        let (response, sizes) = tag.drain(first, 200);
        assert_eq!(response, resolved);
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
    assert_eq!(tag.apdu(&poll_apdu(0x00), 0), [0x69, 0x85]);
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
fn a_held_tap_is_polled_until_the_user_answers() {
    let mut tag = Tag::held();
    let request = registration();
    assert_eq!(tag.send(0x80, &request.to_bytes(), 0), WAITING);
    assert!(!tag.auth.pending().unwrap().arm_only);
    for now in [100, 200, 5_000] {
        assert_eq!(tag.apdu(&poll_apdu(0x00), now), WAITING);
    }
    tag.approve(6_000);
    let first = tag.apdu(&poll_apdu(0x00), 6_100);
    let (response, _) = tag.drain(first, 6_100);
    let _ = verify_attestation(&response, &request);
    assert_eq!(tag.apdu(&poll_apdu(0x00), 6_200), [0x69, 0x85]);
}

#[test]
fn a_held_tap_ends_on_deny_timeout_and_cancel() {
    let bytes = registration().to_bytes();

    let mut tag = Tag::held();
    tag.send(0x80, &bytes, 0);
    let id = tag.auth.pending().unwrap().id;
    tag.auth.resolve(id, Decision::Deny, 10).unwrap();
    assert_eq!(tag.apdu(&poll_apdu(0x00), 20), DENIED);

    tag.send(0x80, &bytes, 100);
    let timeout = tag.apdu(&poll_apdu(0x00), 100 + PROMPT_TIMEOUT_MS);
    assert_eq!(timeout, [0x2F, 0x90, 0x00]);

    tag.send(0x80, &bytes, 40_000);
    assert_eq!(tag.apdu(&poll_apdu(0x11), 40_100), CANCELLED);
    assert_eq!(tag.auth.pending(), None);
}

#[test]
fn losing_a_held_tap_withdraws_the_request() {
    let bytes = registration().to_bytes();
    for reselect in [false, true] {
        let mut tag = Tag::held();
        assert_eq!(tag.send(0x80, &bytes, 0), WAITING);
        if reselect {
            tag.tap(10);
        } else {
            tag.field_off(10);
        }
        assert_eq!(tag.auth.pending(), None);
        assert_eq!(tag.auth.credentials().device().list().count(), 0);
        tag.tap(20);
        assert_eq!(tag.send(0x80, &bytes, 20), WAITING);
    }
}

#[test]
fn a_reader_that_cannot_poll_gets_two_taps_even_under_held_tap() {
    let mut tag = Tag::held();
    let request = registration();
    let bytes = request.to_bytes();
    assert_eq!(tag.send(0x00, &bytes, 0), DENIED);
    assert!(tag.auth.pending().unwrap().arm_only);
    tag.approve(100);
    tag.field_off(200);
    tag.tap(300);
    let first = tag.send(0x00, &bytes, 300);
    let (response, _) = tag.drain(first, 300);
    let _ = verify_attestation(&response, &request);
    // The configured mode is still in force for a reader that can.
    assert_eq!(tag.send(0x80, &bytes, 400), WAITING);
}

#[test]
fn the_touch_probe_is_answered_by_the_tap_and_leaves_no_prompt() {
    let probe = MakeCredentialRequest {
        pin_uv_auth_param: Some(Vec::new()),
        ..registration()
    }
    .to_bytes();
    for mut tag in [Tag::new(), Tag::held()] {
        tag.tap(0);
        assert_eq!(tag.send(0x80, &probe, 0), [0x35, 0x90, 0x00]);
        assert_eq!(tag.auth.pending(), None);
        assert_eq!(tag.auth.credentials().device().list().count(), 0);
    }
}

#[test]
fn the_touch_probe_neither_blocks_nor_spends_a_two_tap_approval() {
    let mut tag = Tag::new();
    let request = registration().to_bytes();
    let probe = MakeCredentialRequest {
        pin_uv_auth_param: Some(Vec::new()),
        ..registration()
    }
    .to_bytes();
    assert_eq!(tag.send(0x80, &request, 0), DENIED);
    // While the prompt is up, and after it is approved.
    assert_eq!(tag.send(0x80, &probe, 1), [0x35, 0x90, 0x00]);
    tag.approve(2);
    tag.field_off(3);
    tag.tap(4);
    assert_eq!(tag.send(0x80, &probe, 4), [0x35, 0x90, 0x00]);
    assert!(tag.auth.is_armed(4));
    let response = tag.send(0x80, &request, 4);
    assert_eq!(tag.drain(response, 4).0[0], 0x00);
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
    let mut tag = Tag::held();
    let public_key = tag.vault_passkey(780);
    let request = GetAssertionRequest::new("example.com");
    let apdu = extended([0x80, 0x10, 0x80, 0x00], &request.to_bytes());
    assert_eq!(tag.nfc.apdu(&mut tag.auth, &apdu, 0), WAITING);
    let resolved = tag.approve(100);
    let poll = [0x80, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00];
    let mut response = tag.nfc.apdu(&mut tag.auth, &poll, 200);
    assert_eq!(response.split_off(response.len() - 2), [0x90, 0x00]);
    assert_eq!(response, resolved);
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
