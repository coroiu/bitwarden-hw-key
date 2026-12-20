//! [`SerialSyncReceiver`]: the pure, synchronous, byte-fed device-side sync
//! state machine. See the crate root docs for the full picture.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use device_link::{
    chunk::Reassembler, decoder::Decoder, frame::encode_frame, from_cbor, to_cbor,
    DeviceDescriptor, MessageType, SyncBegin, SyncEnd, SyncNack,
};
use push_protocol::{Credential, SyncRequest, SyncResponse};

/// Hard cap on the total size of one reassembled sync blob (the CBOR
/// `SyncRequest`, before chunking/after reassembly), in bytes. Rejected via
/// [`SyncReply::Nack`] before any bytes are buffered for it, and re-checked
/// as chunks accumulate in case a misbehaving/malicious host understates
/// `SyncBegin.total_bytes` and then overruns it. 256 KiB is generous
/// headroom over any realistic credential set's CBOR size (the `device_link`
/// integration test's 25-credential fixture encodes to well under 4 KiB)
/// while still bounding worst-case on-device memory use for this bead's
/// purposes; firmware (WS3) is free to construct a receiver with a tighter
/// cap via [`SerialSyncReceiver::with_config`] once real on-device memory
/// constraints are measured.
pub const DEFAULT_MAX_SYNC_BLOB_LEN: u32 = 256 * 1024;

/// How long an in-flight `SyncBegin` -> `SyncChunk*` -> `SyncEnd` sequence
/// has to complete, measured from the caller-supplied `now` at `SyncBegin`
/// time. Mirrors `web-companion`'s `PUSH_REPLY_TIMEOUT` (`transport.rs`):
/// long enough for a real device to decode CBOR and update its UI, short
/// enough that a host that vanishes mid-transfer doesn't wedge the receiver
/// forever waiting for chunks that will never arrive.
pub const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(10);

/// Machine-readable [`SyncNack::code`] values this receiver emits. Not part
/// of the wire contract in the sense of needing to be shared with the host
/// (the host only needs `SyncNack::message`, which is human-readable), but
/// keeping them as a real enum (rather than magic `u16` literals scattered
/// through `receiver.rs`) makes every call site self-documenting and the
/// unit tests below able to assert on `.code` without a comment explaining
/// what the number means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
enum NackCode {
    /// `SyncBegin.total_bytes` (or the reassembled blob overrunning it)
    /// exceeded the receiver's configured size cap.
    TooLarge = 1,
    /// The in-flight transfer's deadline passed before `SyncEnd` arrived.
    Timeout = 2,
    /// `SyncEnd.crc32_of_whole_blob` didn't match the reassembled blob's
    /// actual CRC32.
    CrcMismatch = 3,
    /// The reassembled blob's length didn't match the `total_bytes`
    /// announced in `SyncBegin`.
    SizeMismatch = 4,
    /// A structured payload (`SyncBegin`, `SyncEnd`) failed to CBOR-decode,
    /// or the reassembled blob failed to CBOR-decode as a `SyncRequest`.
    BadCbor = 5,
    /// A message arrived out of the expected protocol sequence (e.g.
    /// `SyncEnd` with no terminal chunk ever pushed).
    Protocol = 6,
}

/// One reply [`SerialSyncReceiver::feed`] can produce. Framed onto the wire
/// via [`encode_reply`].
///
/// Deliberately no `Clone`/`PartialEq` derive: `push_protocol::SyncResponse`
/// (the `Ack` payload) implements neither (it's a foreign wire type this
/// crate doesn't own), so callers/tests compare via `matches!`/pattern
/// matching on the decoded fields instead of whole-value equality.
#[derive(Debug)]
pub enum SyncReply {
    /// A sync completed successfully; the shared vault handle has been
    /// swapped to the newly-synced credentials.
    Ack(SyncResponse),
    /// A sync (or a bare `Ping`-less message) failed; the shared vault
    /// handle was NOT touched.
    Nack(SyncNack),
    /// Reply to a `Ping`.
    Pong(DeviceDescriptor),
}

/// Frames a [`SyncReply`] onto the wire via `device_link::encode_frame`, so
/// firmware (WS3) and any host-side test harness (WS6/WS6a) share exactly
/// one reply encoding.
///
/// # Panics
///
/// Panics if the CBOR-encoded reply payload exceeds
/// `device_link::MAX_PAYLOAD_LEN` (8 KiB). Every `SyncReply` this crate
/// constructs is small and fixed-shape (a `status`/`synced`/`total_bytes` triple,
/// a short code + message, or a device descriptor) -- there is no code path
/// in this crate that could produce a reply anywhere near that cap, so this
/// is treated as a broken invariant, not a runtime error callers need to
/// handle.
#[must_use]
pub fn encode_reply(reply: &SyncReply) -> Vec<u8> {
    let (msg_type, payload) = match reply {
        SyncReply::Ack(response) => (
            MessageType::SyncAck,
            to_cbor(response).expect("SyncResponse is always CBOR-encodable"),
        ),
        SyncReply::Nack(nack) => (
            MessageType::SyncNack,
            to_cbor(nack).expect("SyncNack is always CBOR-encodable"),
        ),
        SyncReply::Pong(descriptor) => (
            MessageType::Pong,
            to_cbor(descriptor).expect("DeviceDescriptor is always CBOR-encodable"),
        ),
    };
    encode_frame(msg_type, 0, &payload).expect(
        "SyncReply payloads are small, fixed-shape structs -- never near MAX_PAYLOAD_LEN",
    )
}

fn nack(code: NackCode, message: impl Into<String>) -> SyncNack {
    SyncNack { code: code as u16, message: message.into() }
}

/// Protocol state. `Idle` between transfers; `Receiving` from a verified
/// `SyncBegin` until the sequence resolves (success, failure, or timeout).
#[derive(Debug, Clone, Copy)]
enum State {
    Idle,
    Receiving {
        total_bytes: u32,
        /// Absolute deadline (in the caller's injected time base) by which
        /// `SyncEnd` must have arrived.
        deadline: Instant,
    },
}

/// The pure, synchronous, byte-fed device-side sync state machine. See the
/// crate root docs for the full picture; in short: [`Self::feed`] is the
/// only way bytes go in, and it never reads a clock -- `now` is always
/// supplied by the caller.
pub struct SerialSyncReceiver {
    decoder: Decoder,
    reassembler: Reassembler,
    state: State,
    vault: Arc<Mutex<Vec<Credential>>>,
    descriptor: DeviceDescriptor,
    max_blob_len: u32,
    timeout: Duration,
}

impl SerialSyncReceiver {
    /// Constructs a receiver with [`DEFAULT_MAX_SYNC_BLOB_LEN`] and
    /// [`DEFAULT_SYNC_TIMEOUT`]. `descriptor` is what this receiver replies
    /// with to a `Ping` (see [`SyncReply::Pong`]).
    #[must_use]
    pub fn new(descriptor: DeviceDescriptor) -> Self {
        Self::with_config(descriptor, DEFAULT_MAX_SYNC_BLOB_LEN, DEFAULT_SYNC_TIMEOUT)
    }

    /// Constructs a receiver with an explicit size cap and timeout --
    /// mainly for tests that want to exercise the cap/timeout paths without
    /// either allocating a huge blob or advancing time by a realistic
    /// production timeout.
    #[must_use]
    pub fn with_config(descriptor: DeviceDescriptor, max_blob_len: u32, timeout: Duration) -> Self {
        Self {
            decoder: Decoder::new(),
            reassembler: Reassembler::new(),
            state: State::Idle,
            vault: Arc::new(Mutex::new(Vec::new())),
            descriptor,
            max_blob_len,
            timeout,
        }
    }

    /// Hands out a clone of the shared vault handle this receiver swaps on
    /// a successful sync. Build a `serial_sync::SerialSyncSource` from this
    /// so the app core always sees the last-known-good synced credentials --
    /// exactly the `SyncServer::get_credentials_ref()` /
    /// `PushSyncSource::new()` pattern `emulator` already uses.
    #[must_use]
    pub fn vault_ref(&self) -> Arc<Mutex<Vec<Credential>>> {
        self.vault.clone()
    }

    /// Overwrites the shared vault handle with `credentials`, without
    /// going through the wire protocol at all. Added for bead
    /// `ai-bitwarden-hw-key-dh9`: firmware's `main` calls this right
    /// after construction, seeding a freshly-built receiver with a
    /// vault loaded from `bhk_core::vault_persistence` (NVS) *before*
    /// building a `SerialSyncSource` from [`Self::vault_ref`] -- so a
    /// cold boot's very first `SyncSource::sync()` (and thus `App::new`'s
    /// `initial_items`) reflects last-known-good, persisted data instead
    /// of always starting empty. See `bhk_core::vault_persistence`'s
    /// module doc ("Boot-seeding, not just `App::new`'s `initial_items`")
    /// for why seeding here, rather than only passing loaded items to
    /// `App::new`, is required for correctness.
    ///
    /// Nothing prevents calling this after wire traffic has already
    /// landed (the `Mutex` makes it safe regardless), but doing so would
    /// just discard that real sync's result -- the only sequencing that
    /// makes sense is calling this once, before any bytes are fed to
    /// [`Self::feed`].
    pub fn seed_vault(&mut self, credentials: Vec<Credential>) {
        *self.vault.lock().unwrap() = credentials;
    }

    /// Feeds newly-received bytes into the decoder and returns every reply
    /// this call produced (zero, one, or more -- a single `feed` can, for
    /// example, both complete a stalled transfer's timeout check and decode
    /// a fresh `Ping` that arrived right after).
    ///
    /// `now` is the caller's current time, used only to detect an in-flight
    /// transfer's deadline passing; this method never reads a clock itself.
    /// If a transfer is in flight and `now` is at or past its deadline, that
    /// transfer is aborted (`Nack`, reset to `Idle`, vault untouched) BEFORE
    /// `bytes` is decoded -- so bytes that arrive "too late" for a dead
    /// transfer are never appended to it; they start fresh against `Idle`
    /// (e.g. a `SyncBegin` retry, or a `Ping`).
    ///
    /// Frame-level decode errors (CRC mismatch, unknown message type,
    /// magic-word resync noise) are silently absorbed -- `device_link::
    /// Decoder` already knows how to resync past those (see its module
    /// docs); they are not reported as a `SyncReply` because they are below
    /// the message layer, exactly as `web-companion::transport::read_until`
    /// treats them.
    pub fn feed(&mut self, bytes: &[u8], now: Instant) -> Vec<SyncReply> {
        let mut replies = Vec::new();

        if let Some(reply) = self.tick(now) {
            replies.push(reply);
        }

        self.decoder.feed(bytes);
        while let Some(result) = self.decoder.poll() {
            if let Ok(frame) = result {
                if let Some(reply) = self.handle_frame(&frame, now) {
                    replies.push(reply);
                }
            }
            // Decode errors (CRC mismatch / oversized len / unknown type):
            // framing-layer noise the decoder already resyncs past on its
            // own; nothing to reply with at this layer.
        }

        replies
    }

    /// Checks whether an in-flight `SyncBegin` -> ... transfer's deadline
    /// has passed as of `now`, aborting it (`Nack`, reset to `Idle`, vault
    /// untouched) if so. `now` at or past the deadline is the only
    /// condition that produces a reply here; otherwise returns `None`.
    ///
    /// Extracted out of [`Self::feed`] (WS5, bead ai-bitwarden-hw-key-2ox.5:
    /// the agent verify-seam's RX thread needs to drive this timeout check
    /// once per loop iteration while owning its own `device_link::Decoder`
    /// to route `InputInject`/`FramebufferRequest` frames alongside sync
    /// frames, without decoding through a second `Decoder` instance) —
    /// `feed` itself is unchanged in behavior: it now calls `tick` first,
    /// then decodes `bytes` and dispatches each frame to [`Self::handle_frame`],
    /// exactly as it always has, so every existing `feed`-based test and
    /// caller keeps working byte-for-byte identically.
    pub fn tick(&mut self, now: Instant) -> Option<SyncReply> {
        if let State::Receiving { deadline, .. } = self.state {
            if now >= deadline {
                self.reset();
                return Some(SyncReply::Nack(nack(NackCode::Timeout, "sync timed out")));
            }
        }
        None
    }

    /// Handles one already-decoded [`device_link::Frame`], producing a
    /// reply for a sync-protocol message type (`Ping`/`SyncBegin`/
    /// `SyncChunk`/`SyncEnd`) or `None` for anything else.
    ///
    /// Made `pub` (WS5, bead ai-bitwarden-hw-key-2ox.5) so a caller that
    /// owns its own `device_link::Decoder` — the agent verify-seam's RX
    /// thread, which must also route `InputInject`/`FramebufferRequest`
    /// frames the sync state machine doesn't own — can hand sync-protocol
    /// frames to this receiver directly instead of going through [`Self::feed`]'s
    /// (and therefore this receiver's own internal `Decoder`'s)
    /// byte-level decode loop. Body and the `_ => None` fallback arm are
    /// unchanged; this is a visibility change only.
    pub fn handle_frame(&mut self, frame: &device_link::Frame, now: Instant) -> Option<SyncReply> {
        match frame.msg_type {
            MessageType::Ping => Some(SyncReply::Pong(self.descriptor.clone())),
            MessageType::SyncBegin => self.handle_sync_begin(&frame.payload, now),
            MessageType::SyncChunk => self.handle_sync_chunk(&frame.payload, frame.more()),
            MessageType::SyncEnd => self.handle_sync_end(&frame.payload),
            // InputInject/FramebufferRequest/Log and the Device->Host-only
            // types are out of scope for WS3a's sync state machine (WS5's
            // agent verify-seam and this crate's later firmware wiring, WS3,
            // own those); nothing to reply with here.
            _ => None,
        }
    }

    fn handle_sync_begin(&mut self, payload: &[u8], now: Instant) -> Option<SyncReply> {
        let Ok(begin) = from_cbor::<SyncBegin>(payload) else {
            self.reset();
            return Some(SyncReply::Nack(nack(NackCode::BadCbor, "malformed SyncBegin")));
        };

        if begin.total_bytes > self.max_blob_len {
            self.reset();
            return Some(SyncReply::Nack(nack(
                NackCode::TooLarge,
                format!(
                    "sync blob of {} bytes exceeds device capacity of {} bytes",
                    begin.total_bytes, self.max_blob_len
                ),
            )));
        }

        self.reassembler = Reassembler::new();
        self.state = State::Receiving { total_bytes: begin.total_bytes, deadline: now + self.timeout };
        None
    }

    fn handle_sync_chunk(&mut self, payload: &[u8], more: bool) -> Option<SyncReply> {
        let State::Receiving { total_bytes, .. } = self.state else {
            // A chunk with no active transfer (never started, or already
            // aborted) -- nothing to reply with; the host will learn the
            // transfer is dead when its own `SyncEnd` (or timeout) resolves.
            return None;
        };

        self.reassembler.push(payload, more);

        if self.reassembler.partial().len() > total_bytes as usize {
            let reply = SyncReply::Nack(nack(
                NackCode::TooLarge,
                "reassembled sync blob exceeded its own declared total_bytes",
            ));
            self.reset();
            return Some(reply);
        }

        None
    }

    fn handle_sync_end(&mut self, payload: &[u8]) -> Option<SyncReply> {
        let State::Receiving { total_bytes, .. } = self.state else {
            // SyncEnd with no active transfer -- nothing to reply with.
            return None;
        };

        let reply = self.finish_sync(payload, total_bytes);
        self.reset();
        Some(reply)
    }

    /// Verifies and (on success) applies a completed transfer: whole-blob
    /// CRC32, declared-vs-actual length, CBOR decode as `SyncRequest`, and
    /// only then the atomic vault swap. Does NOT reset `self.state` --
    /// callers do that (see `handle_sync_end`) so this method's only job is
    /// producing the right reply.
    fn finish_sync(&mut self, end_payload: &[u8], declared_total_bytes: u32) -> SyncReply {
        let Ok(end) = from_cbor::<SyncEnd>(end_payload) else {
            return SyncReply::Nack(nack(NackCode::BadCbor, "malformed SyncEnd"));
        };

        let reassembler = std::mem::take(&mut self.reassembler);
        let Some(blob) = reassembler.finish() else {
            return SyncReply::Nack(nack(
                NackCode::Protocol,
                "SyncEnd arrived before a terminal (non-MORE) SyncChunk",
            ));
        };

        // Safe: `handle_sync_chunk` already Nacks and resets the moment the
        // reassembled length would exceed `declared_total_bytes` (a `u32`),
        // so by the time a terminal chunk is reached, `blob.len() <=
        // declared_total_bytes <= u32::MAX` always holds here.
        #[allow(clippy::cast_possible_truncation)]
        let actual_len = blob.len() as u32;
        if actual_len != declared_total_bytes {
            return SyncReply::Nack(nack(
                NackCode::SizeMismatch,
                format!(
                    "reassembled {} bytes but SyncBegin declared {}",
                    blob.len(),
                    declared_total_bytes
                ),
            ));
        }

        let actual_crc = device_link::crc32(&blob);
        if actual_crc != end.crc32_of_whole_blob {
            return SyncReply::Nack(nack(
                NackCode::CrcMismatch,
                "whole-blob CRC32 mismatch",
            ));
        }

        let Ok(request) = from_cbor::<SyncRequest>(&blob) else {
            return SyncReply::Nack(nack(
                NackCode::BadCbor,
                "reassembled blob did not CBOR-decode as a SyncRequest",
            ));
        };

        let synced = request.credentials.len();
        let total_bytes = blob.len();
        // The atomic swap: last-known-good is only ever replaced here, once
        // every check above has passed. `Mutex` makes this a single atomic
        // observation point for `SerialSyncSource::sync` -- any reader sees
        // either the fully-old or fully-new `Vec`, never a partial one.
        *self.vault.lock().unwrap() = request.credentials;

        SyncReply::Ack(SyncResponse { status: "ok".to_string(), synced, total_bytes })
    }

    fn reset(&mut self) {
        self.state = State::Idle;
        self.reassembler = Reassembler::new();
    }
}

#[cfg(test)]
// Test fixture sizes are small and known in-range; casting them to u32 for
// the wire-format fields is never a real truncation risk here (mirrors
// device-link/tests/sync_flow.rs's own test-module-level allow).
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use device_link::chunk::encode_chunks;
    use uuid::Uuid;

    fn descriptor() -> DeviceDescriptor {
        DeviceDescriptor {
            name: "Test T-Embed".to_string(),
            fw_version: "0.0.0-test".to_string(),
            panel_w: 320,
            panel_h: 170,
            ..Default::default()
        }
    }

    fn sample_request(n: usize) -> SyncRequest {
        SyncRequest {
            credentials: (0..n)
                .map(|i| Credential {
                    id: Uuid::new_v4(),
                    name: format!("Service {i}"),
                    username: format!("user{i}@example.com"),
                    password: format!("hunter{i}"),
                    uri: Some(format!("https://service{i}.example.com")),
                    notes: None,
                    passkeys: Vec::new(),
                })
                .collect(),
        }
    }

    /// Builds the full `SyncBegin` -> `SyncChunk*` -> `SyncEnd` wire bytes
    /// for `request`, mirroring `web-companion::transport::
    /// encode_push_frames` (this crate deliberately doesn't depend on
    /// web-companion, so it has its own small test-only equivalent, built
    /// from the same `device_link` chunk/frame helpers).
    #[allow(clippy::cast_possible_truncation)]
    fn encode_sync_wire(request: &SyncRequest, chunk_len: usize) -> (Vec<u8>, Vec<u8>) {
        let blob = to_cbor(request).unwrap();
        let begin = SyncBegin { total_bytes: blob.len() as u32, item_count: request.credentials.len() as u32 };
        let mut wire = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();
        for chunk_frame in encode_chunks(MessageType::SyncChunk, &blob, chunk_len).unwrap() {
            wire.extend_from_slice(&chunk_frame);
        }
        let end = SyncEnd { crc32_of_whole_blob: device_link::crc32(&blob) };
        wire.extend_from_slice(&encode_frame(MessageType::SyncEnd, 0, &to_cbor(&end).unwrap()).unwrap());
        (wire, blob)
    }

    #[test]
    fn seed_vault_makes_credentials_visible_via_vault_ref_without_any_wire_traffic() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        assert!(receiver.vault_ref().lock().unwrap().is_empty());

        let seeded = vec![Credential {
            id: Uuid::new_v4(),
            name: "Persisted".to_string(),
            username: "user@example.com".to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }];
        receiver.seed_vault(seeded.clone());

        let vault = receiver.vault_ref();
        let credentials = vault.lock().unwrap();
        assert_eq!(credentials.len(), 1);
        assert_eq!(credentials[0].name, "Persisted");
    }

    #[test]
    fn a_real_sync_after_seeding_replaces_the_seeded_credentials() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        receiver.seed_vault(vec![Credential {
            id: Uuid::new_v4(),
            name: "Seeded".to_string(),
            username: "user@example.com".to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }]);

        let request = sample_request(2);
        let (wire, _blob) = encode_sync_wire(&request, 32);
        let replies = receiver.feed(&wire, Instant::now());

        assert!(matches!(replies[0], SyncReply::Ack(_)));
        let vault = receiver.vault_ref();
        let credentials = vault.lock().unwrap();
        assert_eq!(credentials.len(), 2, "a real sync must fully replace the seeded placeholder data");
        assert_eq!(credentials[0].name, "Service 0");
    }

    #[test]
    fn ping_replies_with_pong_and_leaves_vault_untouched() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let ping = encode_frame(MessageType::Ping, 0, &[]).unwrap();

        let replies = receiver.feed(&ping, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Pong(d) => assert_eq!(d.name, "Test T-Embed"),
            other => panic!("expected Pong, got {other:?}"),
        }
        assert!(receiver.vault_ref().lock().unwrap().is_empty());
    }

    #[test]
    fn happy_path_full_round_trip_acks_and_populates_vault() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let request = sample_request(5);
        // Deliberately tiny chunk size so a small request still produces
        // several SyncChunk frames, exercising MORE-flag linking.
        let (wire, blob) = encode_sync_wire(&request, 16);

        let replies = receiver.feed(&wire, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Ack(resp) => {
                assert_eq!(resp.status, "ok");
                assert_eq!(resp.synced, 5);
                assert_eq!(resp.total_bytes, blob.len());
            }
            other => panic!("expected Ack, got {other:?}"),
        }

        let vault = receiver.vault_ref();
        let credentials = vault.lock().unwrap();
        assert_eq!(credentials.len(), 5);
        assert_eq!(credentials[0].name, "Service 0");
    }

    #[test]
    fn byte_by_byte_feed_still_reassembles_and_acks() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let request = sample_request(3);
        let (wire, _blob) = encode_sync_wire(&request, 8);

        let mut all_replies = Vec::new();
        for byte in &wire {
            all_replies.extend(receiver.feed(std::slice::from_ref(byte), Instant::now()));
        }

        assert_eq!(all_replies.len(), 1);
        assert!(matches!(all_replies[0], SyncReply::Ack(_)));
        assert_eq!(receiver.vault_ref().lock().unwrap().len(), 3);
    }

    #[test]
    fn split_across_many_small_feeds_still_reassembles_and_acks() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let request = sample_request(4);
        let (wire, _blob) = encode_sync_wire(&request, 24);

        let mut all_replies = Vec::new();
        for split in wire.chunks(5) {
            all_replies.extend(receiver.feed(split, Instant::now()));
        }

        assert_eq!(all_replies.len(), 1);
        assert!(matches!(all_replies[0], SyncReply::Ack(_)));
        assert_eq!(receiver.vault_ref().lock().unwrap().len(), 4);
    }

    #[test]
    fn whole_blob_crc_mismatch_nacks_and_leaves_vault_untouched() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let request = sample_request(2);
        let blob = to_cbor(&request).unwrap();

        let mut wire = Vec::new();
        let begin = SyncBegin { total_bytes: blob.len() as u32, item_count: 2 };
        wire.extend_from_slice(&encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap());
        for f in encode_chunks(MessageType::SyncChunk, &blob, 16).unwrap() {
            wire.extend_from_slice(&f);
        }
        // Deliberately wrong CRC.
        let end = SyncEnd { crc32_of_whole_blob: device_link::crc32(&blob) ^ 0xFFFF_FFFF };
        wire.extend_from_slice(&encode_frame(MessageType::SyncEnd, 0, &to_cbor(&end).unwrap()).unwrap());

        let replies = receiver.feed(&wire, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Nack(nack) => assert_eq!(nack.code, NackCode::CrcMismatch as u16),
            other => panic!("expected Nack, got {other:?}"),
        }
        assert!(receiver.vault_ref().lock().unwrap().is_empty());
    }

    #[test]
    fn cbor_undecodable_blob_nacks_and_leaves_vault_untouched() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        // Not valid CBOR for a SyncRequest at all.
        let blob = vec![0xFFu8; 10];

        let mut wire = Vec::new();
        let begin = SyncBegin { total_bytes: blob.len() as u32, item_count: 0 };
        wire.extend_from_slice(&encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap());
        for f in encode_chunks(MessageType::SyncChunk, &blob, 16).unwrap() {
            wire.extend_from_slice(&f);
        }
        let end = SyncEnd { crc32_of_whole_blob: device_link::crc32(&blob) };
        wire.extend_from_slice(&encode_frame(MessageType::SyncEnd, 0, &to_cbor(&end).unwrap()).unwrap());

        let replies = receiver.feed(&wire, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Nack(nack) => assert_eq!(nack.code, NackCode::BadCbor as u16),
            other => panic!("expected Nack, got {other:?}"),
        }
        assert!(receiver.vault_ref().lock().unwrap().is_empty());
    }

    #[test]
    fn oversized_sync_begin_is_nacked_without_buffering_anything() {
        let mut receiver =
            SerialSyncReceiver::with_config(descriptor(), 64, DEFAULT_SYNC_TIMEOUT);
        let begin = SyncBegin { total_bytes: 65, item_count: 1 };
        let wire = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();

        let replies = receiver.feed(&wire, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Nack(nack) => assert_eq!(nack.code, NackCode::TooLarge as u16),
            other => panic!("expected Nack, got {other:?}"),
        }
        // A subsequent SyncChunk for this never-started transfer should be
        // ignored (no active transfer), not panic or resurrect it.
        let chunk = encode_frame(MessageType::SyncChunk, 0, b"anything").unwrap();
        assert!(receiver.feed(&chunk, Instant::now()).is_empty());
    }

    #[test]
    fn chunk_stream_overrunning_declared_total_bytes_is_nacked() {
        let mut receiver =
            SerialSyncReceiver::with_config(descriptor(), 1024, DEFAULT_SYNC_TIMEOUT);
        // SyncBegin under-declares the size, then the chunk stream sends
        // more than that -- must be caught incrementally, not just at
        // SyncBegin time.
        let begin = SyncBegin { total_bytes: 4, item_count: 1 };
        let mut wire = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();
        wire.extend_from_slice(&encode_frame(MessageType::SyncChunk, 0, b"way more than four bytes").unwrap());

        let replies = receiver.feed(&wire, Instant::now());

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Nack(nack) => assert_eq!(nack.code, NackCode::TooLarge as u16),
            other => panic!("expected Nack, got {other:?}"),
        }
        assert!(receiver.vault_ref().lock().unwrap().is_empty());
    }

    #[test]
    fn timeout_mid_transfer_nacks_and_resets() {
        let timeout = Duration::from_secs(5);
        let mut receiver = SerialSyncReceiver::with_config(descriptor(), 1024, timeout);
        let t0 = Instant::now();

        let begin = SyncBegin { total_bytes: 100, item_count: 1 };
        let begin_wire = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();
        assert!(receiver.feed(&begin_wire, t0).is_empty());

        // Advance well past the deadline without ever sending the rest of
        // the transfer, then feed an empty/no-op tick.
        let later = t0 + timeout + Duration::from_secs(1);
        let replies = receiver.feed(&[], later);

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Nack(nack) => assert_eq!(nack.code, NackCode::Timeout as u16),
            other => panic!("expected Nack, got {other:?}"),
        }
        assert!(receiver.vault_ref().lock().unwrap().is_empty());

        // The receiver must be usable again after a timeout (state reset to
        // Idle), not permanently wedged.
        let ping = encode_frame(MessageType::Ping, 0, &[]).unwrap();
        let ping_replies = receiver.feed(&ping, later);
        assert_eq!(ping_replies.len(), 1);
        assert!(matches!(ping_replies[0], SyncReply::Pong(_)));
    }

    #[test]
    fn timeout_check_runs_before_new_bytes_so_a_fresh_sync_begin_after_timeout_starts_clean() {
        let timeout = Duration::from_secs(5);
        let mut receiver = SerialSyncReceiver::with_config(descriptor(), 1024, timeout);
        let t0 = Instant::now();

        let stale_begin = SyncBegin { total_bytes: 100, item_count: 1 };
        let stale_wire = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&stale_begin).unwrap()).unwrap();
        assert!(receiver.feed(&stale_wire, t0).is_empty());

        let later = t0 + timeout + Duration::from_secs(1);
        let request = sample_request(1);
        let (fresh_wire, _blob) = encode_sync_wire(&request, 1024);

        // A single feed call: the timeout for the stale transfer must fire
        // first, and the fresh SyncBegin/.../SyncEnd bytes in this same
        // call must be parsed against a clean Idle state, not appended to
        // the dead transfer's reassembler.
        let replies = receiver.feed(&fresh_wire, later);

        assert_eq!(replies.len(), 2, "expected the stale timeout Nack AND the fresh sync's Ack");
        assert!(matches!(replies[0], SyncReply::Nack(_)));
        match &replies[1] {
            SyncReply::Ack(resp) => assert_eq!(resp.synced, 1),
            other => panic!("expected Ack for the fresh sync, got {other:?}"),
        }
    }

    #[test]
    fn last_known_good_is_preserved_across_a_subsequent_failed_sync() {
        let mut receiver = SerialSyncReceiver::new(descriptor());

        let good_request = sample_request(3);
        let (good_wire, _blob) = encode_sync_wire(&good_request, 32);
        let good_replies = receiver.feed(&good_wire, Instant::now());
        assert!(matches!(good_replies[0], SyncReply::Ack(_)));
        assert_eq!(receiver.vault_ref().lock().unwrap().len(), 3);

        // Now a failed sync: CRC mismatch.
        let bad_request = sample_request(1);
        let bad_blob = to_cbor(&bad_request).unwrap();
        let mut bad_wire = Vec::new();
        let bad_begin = SyncBegin { total_bytes: bad_blob.len() as u32, item_count: 1 };
        bad_wire.extend_from_slice(
            &encode_frame(MessageType::SyncBegin, 0, &to_cbor(&bad_begin).unwrap()).unwrap(),
        );
        for f in encode_chunks(MessageType::SyncChunk, &bad_blob, 16).unwrap() {
            bad_wire.extend_from_slice(&f);
        }
        let bad_end = SyncEnd { crc32_of_whole_blob: device_link::crc32(&bad_blob) ^ 0xDEAD_BEEF };
        bad_wire
            .extend_from_slice(&encode_frame(MessageType::SyncEnd, 0, &to_cbor(&bad_end).unwrap()).unwrap());

        let bad_replies = receiver.feed(&bad_wire, Instant::now());
        assert!(matches!(bad_replies[0], SyncReply::Nack(_)));

        // The first (good) sync's credentials must still be exactly there.
        let vault = receiver.vault_ref();
        let credentials = vault.lock().unwrap();
        assert_eq!(credentials.len(), 3);
        assert_eq!(credentials[0].name, good_request.credentials[0].name);
        assert_eq!(credentials[1].name, good_request.credentials[1].name);
        assert_eq!(credentials[2].name, good_request.credentials[2].name);
    }

    #[test]
    fn encode_reply_round_trips_through_the_decoder_for_every_variant() {
        let ack = SyncReply::Ack(SyncResponse { status: "ok".to_string(), synced: 2, total_bytes: 42 });
        let nack_reply = SyncReply::Nack(nack(NackCode::Timeout, "sync timed out"));
        let pong = SyncReply::Pong(descriptor());

        for reply in [ack, nack_reply, pong] {
            let wire = encode_reply(&reply);
            let mut frame_decoder = Decoder::new();
            frame_decoder.feed(&wire);
            let frame = frame_decoder.poll().unwrap().unwrap();
            match (&reply, frame.msg_type) {
                (SyncReply::Ack(_), MessageType::SyncAck) => {
                    let payload: SyncResponse = from_cbor(&frame.payload).unwrap();
                    assert_eq!(payload.synced, 2);
                }
                (SyncReply::Nack(_), MessageType::SyncNack) => {
                    let payload: SyncNack = from_cbor(&frame.payload).unwrap();
                    assert_eq!(payload.code, NackCode::Timeout as u16);
                }
    (SyncReply::Pong(_), MessageType::Pong) => {
                    let payload: DeviceDescriptor = from_cbor(&frame.payload).unwrap();
                    assert_eq!(payload.name, "Test T-Embed");
                }
                (reply, msg_type) => panic!("mismatched reply/frame: {reply:?} / {msg_type:?}"),
            }
        }
    }

    // WS5 (bead ai-bitwarden-hw-key-2ox.5): tests for the newly-public
    // `tick`/`handle_frame` API, proving a caller can drive them directly
    // (as the agent verify-seam's RX thread does, owning its own
    // `device_link::Decoder`) without going through `feed`'s byte-level
    // decode loop. All of the pre-existing tests above exercise the same
    // behavior indirectly through `feed` and are left untouched.

    #[test]
    fn tick_before_deadline_returns_none_and_leaves_state_receiving() {
        let timeout = Duration::from_secs(5);
        let mut receiver = SerialSyncReceiver::with_config(descriptor(), 1024, timeout);
        let t0 = Instant::now();

        let begin = SyncBegin { total_bytes: 100, item_count: 1 };
        let frame = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();
        assert!(receiver.feed(&frame, t0).is_empty());

        assert!(receiver.tick(t0 + Duration::from_secs(1)).is_none());

        // Still receiving: a chunk now should be accepted (not silently
        // dropped as "no active transfer"), proving `tick` alone didn't
        // reset anything.
        let end = SyncEnd { crc32_of_whole_blob: 0 };
        let bad_end_wire = encode_frame(MessageType::SyncEnd, 0, &to_cbor(&end).unwrap()).unwrap();
        let replies = receiver.feed(&bad_end_wire, t0 + Duration::from_secs(1));
        // No terminal chunk was ever pushed, so this is a Protocol Nack --
        // proof the state was still `Receiving`, not silently reset to
        // `Idle` by `tick`.
        assert_eq!(replies.len(), 1);
        assert!(matches!(replies[0], SyncReply::Nack(_)));
    }

    #[test]
    fn tick_at_or_past_deadline_nacks_and_resets_to_idle() {
        let timeout = Duration::from_secs(5);
        let mut receiver = SerialSyncReceiver::with_config(descriptor(), 1024, timeout);
        let t0 = Instant::now();

        let begin = SyncBegin { total_bytes: 100, item_count: 1 };
        let frame = encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).unwrap();
        assert!(receiver.feed(&frame, t0).is_empty());

        let reply = receiver.tick(t0 + timeout + Duration::from_secs(1));
        match reply {
            Some(SyncReply::Nack(nack)) => assert_eq!(nack.code, NackCode::Timeout as u16),
            other => panic!("expected Some(Nack), got {other:?}"),
        }

        // Reset to Idle: a fresh Ping now replies normally rather than
        // whatever a still-`Receiving` state would do.
        let ping = encode_frame(MessageType::Ping, 0, &[]).unwrap();
        let ping_replies = receiver.feed(&ping, t0 + timeout + Duration::from_secs(1));
        assert_eq!(ping_replies.len(), 1);
        assert!(matches!(ping_replies[0], SyncReply::Pong(_)));
    }

    #[test]
    fn tick_when_idle_is_always_none() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        assert!(receiver.tick(Instant::now()).is_none());
        assert!(receiver.tick(Instant::now() + Duration::from_secs(3600)).is_none());
    }

    #[test]
    fn handle_frame_called_directly_replies_to_a_ping_like_feed_does() {
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let mut decoder = Decoder::new();
        decoder.feed(&encode_frame(MessageType::Ping, 0, &[]).unwrap());
        let frame = decoder.poll().unwrap().unwrap();

        let reply = receiver.handle_frame(&frame, Instant::now());

        match reply {
            Some(SyncReply::Pong(d)) => assert_eq!(d.name, "Test T-Embed"),
            other => panic!("expected Some(Pong), got {other:?}"),
        }
    }

    #[test]
    fn handle_frame_called_directly_for_a_full_sync_sequence_matches_feed() {
        // Drives `tick` + `handle_frame` directly (the shape WS5's RX
        // thread uses, decoding frames itself) and confirms it produces
        // the exact same Ack + vault mutation `feed` would for identical
        // wire bytes.
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let request = sample_request(3);
        let (wire, blob) = encode_sync_wire(&request, 16);

        let mut decoder = Decoder::new();
        decoder.feed(&wire);
        let mut replies = Vec::new();
        let now = Instant::now();
        if let Some(reply) = receiver.tick(now) {
            replies.push(reply);
        }
        while let Some(Ok(frame)) = decoder.poll() {
            if let Some(reply) = receiver.handle_frame(&frame, now) {
                replies.push(reply);
            }
        }

        assert_eq!(replies.len(), 1);
        match &replies[0] {
            SyncReply::Ack(resp) => {
                assert_eq!(resp.status, "ok");
                assert_eq!(resp.synced, 3);
                assert_eq!(resp.total_bytes, blob.len());
            }
            other => panic!("expected Ack, got {other:?}"),
        }
        assert_eq!(receiver.vault_ref().lock().unwrap().len(), 3);
    }

    #[test]
    fn handle_frame_ignores_non_sync_message_types() {
        // InputInject/FramebufferRequest (WS5's own agent verify-seam
        // message types) are out of scope for the sync state machine --
        // `handle_frame`'s `_ => None` fallback must ignore them, exactly
        // like it already ignores anything else that isn't
        // Ping/SyncBegin/SyncChunk/SyncEnd.
        let mut receiver = SerialSyncReceiver::new(descriptor());
        let mut decoder = Decoder::new();
        decoder.feed(&encode_frame(MessageType::InputInject, 0, &[]).unwrap());
        let frame = decoder.poll().unwrap().unwrap();

        assert!(receiver.handle_frame(&frame, Instant::now()).is_none());
        assert!(receiver.vault_ref().lock().unwrap().is_empty());
    }
}
