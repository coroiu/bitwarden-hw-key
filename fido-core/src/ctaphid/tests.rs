use super::*;
use crate::authenticator::{NfcConsent, PROMPT_TIMEOUT_MS};
use crate::rng::tests::TestRng;
use crate::test_client::{
    hid_messages, hid_packets, verify_assertion, verify_attestation, GetAssertionRequest,
    HidMessage, MakeCredentialRequest, MemStore,
};

const PING: u8 = 0x01;
const MSG: u8 = 0x03;
const INIT: u8 = 0x06;
const WINK: u8 = 0x08;
const CBOR: u8 = 0x10;
const CANCEL: u8 = 0x11;
const KEEPALIVE: u8 = 0x3B;
const ERROR: u8 = 0x3F;

const INVALID_CMD: u8 = 0x01;
const INVALID_LEN: u8 = 0x03;
const INVALID_SEQ: u8 = 0x04;
const MSG_TIMEOUT: u8 = 0x05;
const BUSY: u8 = 0x06;
const INVALID_CHANNEL: u8 = 0x0B;

const APPROVE: Decision = Decision::Approve {
    account: None,
    pin_ok: false,
};

struct Device {
    auth: Authenticator<MemStore, TestRng>,
    hid: Ctaphid,
}

impl Device {
    fn new() -> Self {
        Self {
            auth: Authenticator::new(MemStore::default(), TestRng(1), 0),
            hid: Ctaphid::new(),
        }
    }

    fn feed(&mut self, report: &Report, now_ms: u64) {
        self.hid.feed(&mut self.auth, report, now_ms);
    }

    fn tick(&mut self, now_ms: u64) {
        self.hid.tick(&mut self.auth, now_ms);
    }

    fn reports(&mut self) -> Vec<Report> {
        std::iter::from_fn(|| self.hid.poll()).collect()
    }

    fn received(&mut self) -> Vec<HidMessage> {
        hid_messages(&self.reports())
    }

    fn send(&mut self, cid: u32, command: u8, payload: &[u8], now_ms: u64) {
        for packet in hid_packets(cid, command, payload) {
            self.feed(&packet, now_ms);
        }
    }

    fn exchange(&mut self, cid: u32, command: u8, payload: &[u8]) -> Vec<HidMessage> {
        self.send(cid, command, payload, 0);
        self.received()
    }

    /// Opens a channel.
    fn open(&mut self) -> u32 {
        let replies = self.exchange(BROADCAST_CID, INIT, &[7; 8]);
        u32::from_be_bytes(replies[0].payload[8..12].try_into().unwrap())
    }

    /// Sends a registration that waits for the user; returns its prompt ID.
    fn register(&mut self, cid: u32, now_ms: u64) -> u32 {
        let request = MakeCredentialRequest::new("example.com", &[1]);
        self.send(cid, CBOR, &request.to_bytes(), now_ms);
        assert_eq!(self.received(), []);
        self.auth.pending().expect("a prompt").id
    }
}

fn message(cid: u32, command: u8, payload: &[u8]) -> HidMessage {
    HidMessage {
        cid,
        command,
        payload: payload.to_vec(),
    }
}

fn error(cid: u32, code: u8) -> [HidMessage; 1] {
    [message(cid, ERROR, &[code])]
}

#[test]
fn init_allocates_channels_and_echoes_the_nonce_byte_exactly() {
    let mut device = Device::new();
    let mut request = [0; 64];
    request[..15].copy_from_slice(b"\xFF\xFF\xFF\xFF\x86\x00\x0812345678");
    device.feed(&request, 0);

    let mut expected = [0; 64];
    expected[..24].copy_from_slice(
        b"\xFF\xFF\xFF\xFF\x86\x00\x1112345678\x00\x00\x00\x01\x02\x00\x01\x00\x0D",
    );
    assert_eq!(device.reports(), [expected]);
    assert_eq!(device.open(), 2);
}

#[test]
fn init_on_an_open_channel_keeps_it() {
    let mut device = Device::new();
    let cid = device.open();
    let replies = device.exchange(cid, INIT, b"abcdefgh");
    assert_eq!(replies[0].cid, cid);
    assert_eq!(replies[0].payload[..8], *b"abcdefgh");
    assert_eq!(replies[0].payload[8..12], cid.to_be_bytes());
}

#[test]
fn bad_channels_and_init_lengths_are_refused() {
    let mut device = Device::new();
    let cid = device.open();
    for bad in [0, cid + 1] {
        assert_eq!(
            device.exchange(bad, PING, b"x"),
            error(bad, INVALID_CHANNEL)
        );
        assert_eq!(
            device.exchange(bad, INIT, &[0; 8]),
            error(bad, INVALID_CHANNEL)
        );
    }
    assert_eq!(
        device.exchange(BROADCAST_CID, PING, b"x"),
        error(BROADCAST_CID, INVALID_CHANNEL)
    );
    assert_eq!(
        device.exchange(BROADCAST_CID, INIT, &[0; 7]),
        error(BROADCAST_CID, INVALID_LEN)
    );
}

#[test]
fn ping_echoes_every_size_up_to_the_maximum() {
    let mut device = Device::new();
    let cid = device.open();
    for len in [0_u16, 1, 57, 58, 116, 117, MAX_MSG_SIZE] {
        let payload: Vec<u8> = (0..len).map(|i| i.to_le_bytes()[0]).collect();
        assert_eq!(
            device.exchange(cid, PING, &payload),
            [message(cid, PING, &payload)],
            "length {len}"
        );
    }
}

#[test]
fn a_message_over_the_maximum_is_refused_at_its_first_packet() {
    let mut device = Device::new();
    let cid = device.open();
    let packets = hid_packets(cid, PING, &[0; 1201]);
    device.feed(&packets[0], 0);
    assert_eq!(device.received(), error(cid, INVALID_LEN));
    device.feed(&packets[1], 0);
    assert_eq!(device.received(), []);
    assert_eq!(device.exchange(cid, PING, b"ok")[0].command, PING);
}

#[test]
fn wink_is_acknowledged_and_takes_no_data() {
    let mut device = Device::new();
    let cid = device.open();
    assert!(!device.auth.take_wink());
    assert_eq!(device.exchange(cid, WINK, &[]), [message(cid, WINK, &[])]);
    assert!(device.auth.take_wink(), "the UI is asked to flash");
    assert!(!device.auth.take_wink());
    assert_eq!(device.exchange(cid, WINK, &[1]), error(cid, INVALID_LEN));
}

#[test]
fn msg_and_unknown_commands_are_invalid() {
    let mut device = Device::new();
    let cid = device.open();
    for command in [MSG, 0x04, 0x40] {
        assert_eq!(
            device.exchange(cid, command, &[0; 4]),
            error(cid, INVALID_CMD)
        );
    }
    assert_eq!(device.exchange(cid, CBOR, &[]), error(cid, INVALID_LEN));
}

#[test]
fn cbor_round_trips_through_fragmentation() {
    let mut device = Device::new();
    let cid = device.open();

    let make = MakeCredentialRequest::new("example.com", &[1; 64]);
    let request = make.to_bytes();
    assert!(hid_packets(cid, CBOR, &request).len() > 1);
    device.send(cid, CBOR, &request, 0);
    let id = device.auth.pending().unwrap().id;
    device.auth.resolve(id, APPROVE, 1).unwrap();
    device.tick(1);
    let reports = device.reports();
    assert!(reports.len() > 1, "a fragmented response");
    let replies = hid_messages(&reports);
    assert_eq!((replies[0].cid, replies[0].command), (cid, CBOR));
    let attestation = verify_attestation(&replies[0].payload, &make);

    let get = GetAssertionRequest {
        allow: vec![attestation.credential_id.clone()],
        ..GetAssertionRequest::new("example.com")
    };
    device.send(cid, CBOR, &get.to_bytes(), 2);
    let id = device.auth.pending().unwrap().id;
    device.auth.resolve(id, APPROVE, 3).unwrap();
    device.tick(3);
    let replies = device.received();
    assert_eq!(replies.len(), 1, "no keepalive after the answer");
    let _ = verify_assertion(&replies[0].payload, &get, &attestation.public_key);
}

#[test]
fn a_request_needing_no_user_is_answered_at_once() {
    let mut device = Device::new();
    let cid = device.open();
    let replies = device.exchange(cid, CBOR, &[0x04]);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].payload[0], 0);
    device.tick(1000);
    assert_eq!(device.received(), []);
}

#[test]
fn keepalives_come_every_100_ms_while_the_user_decides() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 1000);

    let mut sent_at = Vec::new();
    for now_ms in (1000..=1450).step_by(10) {
        device.tick(now_ms);
        for reply in device.received() {
            assert_eq!(reply, message(cid, KEEPALIVE, &[2]));
            sent_at.push(now_ms);
        }
    }
    assert_eq!(sent_at, [1000, 1100, 1200, 1300, 1400]);
}

#[test]
fn keepalives_do_not_pile_up_when_the_host_does_not_read() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 0);
    for now_ms in (0..5000).step_by(100) {
        device.tick(now_ms);
    }
    assert_eq!(device.reports().len(), 1);
}

#[test]
fn an_unanswered_prompt_times_out() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 0);
    device.tick(PROMPT_TIMEOUT_MS);
    assert_eq!(device.received(), [message(cid, CBOR, &[0x2F])]);
    device.tick(PROMPT_TIMEOUT_MS + 100);
    assert_eq!(device.received(), []);
}

#[test]
fn cancel_mid_prompt_gives_keepalive_cancel() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 0);
    device.tick(0);
    device.reports();

    device.send(cid, CANCEL, &[], 50);
    assert_eq!(device.received(), [message(cid, CBOR, &[0x2D])]);
    assert_eq!(device.auth.pending(), None);
    device.tick(1000);
    assert_eq!(device.received(), []);

    // Nothing left to cancel.
    device.send(cid, CANCEL, &[], 1001);
    assert_eq!(device.received(), []);
}

#[test]
fn a_cancel_after_the_answer_does_not_replace_it() {
    let mut device = Device::new();
    let cid = device.open();
    let id = device.register(cid, 0);
    device.auth.resolve(id, Decision::Deny, 1).unwrap();
    device.send(cid, CANCEL, &[], 2);
    assert_eq!(device.received(), [message(cid, CBOR, &[0x27])]);
}

#[test]
fn a_second_channel_is_busy_and_cannot_disturb_the_first() {
    let mut device = Device::new();
    let first = device.open();
    let second = device.open();
    let id = device.register(first, 0);

    assert_eq!(device.exchange(second, PING, b"x"), error(second, BUSY));
    assert_eq!(device.exchange(second, CBOR, &[0x04]), error(second, BUSY));
    assert_eq!(device.exchange(second, CANCEL, &[]), []);
    // Opening and resynchronizing channels still works.
    assert_eq!(device.open(), 3);
    assert_eq!(device.exchange(second, INIT, &[0; 8])[0].command, INIT);
    assert_eq!(device.auth.pending().map(|p| p.id), Some(id));
    // The waiting channel itself may only cancel or resynchronize.
    assert_eq!(device.exchange(first, PING, b"x"), error(first, BUSY));

    device.auth.resolve(id, Decision::Deny, 1).unwrap();
    device.tick(1);
    assert_eq!(device.received(), [message(first, CBOR, &[0x27])]);
    assert_eq!(device.exchange(second, PING, b"x")[0].command, PING);
}

#[test]
fn a_second_channel_is_busy_while_a_request_is_being_received() {
    let mut device = Device::new();
    let first = device.open();
    let second = device.open();
    let payload = [5; 100];
    let packets = hid_packets(first, PING, &payload);

    device.feed(&packets[0], 0);
    assert_eq!(device.exchange(second, PING, b"x"), error(second, BUSY));
    // A stray continuation of the other channel is ignored.
    device.feed(&hid_packets(second, PING, &payload)[1], 0);
    device.feed(&packets[1], 0);
    assert_eq!(device.received(), [message(first, PING, &payload)]);
}

#[test]
fn a_wrong_sequence_number_aborts_the_message() {
    let mut device = Device::new();
    let cid = device.open();
    let packets = hid_packets(cid, PING, &[5; 200]);

    device.feed(&packets[0], 0);
    device.feed(&packets[2], 0);
    assert_eq!(device.received(), error(cid, INVALID_SEQ));
    device.feed(&packets[1], 0);
    assert_eq!(device.received(), []);
}

#[test]
fn a_new_message_where_a_continuation_was_due_aborts() {
    let mut device = Device::new();
    let cid = device.open();
    device.feed(&hid_packets(cid, PING, &[5; 200])[0], 0);
    assert_eq!(device.exchange(cid, PING, b"x"), error(cid, INVALID_SEQ));
    assert_eq!(device.exchange(cid, PING, b"x")[0].command, PING);
}

#[test]
fn init_drops_a_half_received_message() {
    let mut device = Device::new();
    let cid = device.open();
    let packets = hid_packets(cid, PING, &[5; 100]);
    device.feed(&packets[0], 0);
    assert_eq!(device.exchange(cid, INIT, &[0; 8])[0].command, INIT);
    device.feed(&packets[1], 0);
    device.tick(PACKET_TIMEOUT_MS);
    assert_eq!(device.received(), []);
}

#[test]
fn init_on_the_waiting_channel_cancels_the_prompt_silently() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 0);
    let replies = device.exchange(cid, INIT, &[0; 8]);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].command, INIT);
    assert_eq!(device.auth.pending(), None);
    device.tick(1000);
    assert_eq!(device.received(), []);
}

#[test]
fn a_disconnect_withdraws_the_prompt_and_sends_nothing() {
    let mut device = Device::new();
    let cid = device.open();
    device.register(cid, 0);
    device.tick(0);
    device.hid.disconnect(&mut device.auth, 1);
    assert_eq!(device.auth.pending(), None);
    device.tick(1000);
    assert_eq!(device.received(), []);
}

#[test]
fn a_gap_of_500_ms_between_packets_times_out() {
    let mut device = Device::new();
    let cid = device.open();
    let packets = hid_packets(cid, PING, &[5; 200]);

    // The limit is per packet, not for the whole message.
    device.feed(&packets[0], 0);
    device.feed(&packets[1], 499);
    device.tick(998);
    assert_eq!(device.received(), []);
    device.tick(999);
    assert_eq!(device.received(), error(cid, MSG_TIMEOUT));

    // A late packet is not accepted even if no tick ran in between.
    device.feed(&packets[0], 2000);
    device.feed(&packets[1], 2500);
    assert_eq!(device.received(), error(cid, MSG_TIMEOUT));
}

#[test]
fn a_prompt_of_another_transport_answers_with_channel_busy() {
    let mut device = Device::new();
    let cid = device.open();
    device.auth.set_nfc_consent(NfcConsent::HeldTap);
    let request = MakeCredentialRequest::new("example.com", &[1]).to_bytes();
    device.auth.begin(&request, Transport::Nfc, 0);
    assert_eq!(
        device.exchange(cid, CBOR, &request),
        [message(cid, CBOR, &[0x06])]
    );
}

#[test]
fn a_lost_response_is_still_answered() {
    let mut device = Device::new();
    let cid = device.open();
    let id = device.register(cid, 0);
    device.auth.resolve(id, APPROVE, 1).unwrap();
    device.auth.take_response(id);
    device.tick(2);
    assert_eq!(device.received(), [message(cid, CBOR, &[0x7F])]);
}
