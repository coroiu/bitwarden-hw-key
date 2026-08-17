//! `serial-sync-core`: the bhk-core-FREE device-side sync *state machine*
//! for the host<->T-Embed USB-Serial/JTAG link (M1.5 Phase 2,
//! `ai-bitwarden-hw-key-2ox`).
//!
//! Split out of `serial-sync` (`WS3a`, `ai-bitwarden-hw-key-2ox.7`) for
//! `WS6a` (`ai-bitwarden-hw-key-2ox.8`): `serial-sync`'s `SerialSyncSource`
//! (the `bhk_core::SyncSource` impl) needs `bhk-core`, which transitively
//! pulls in embedded-graphics/u8g2-fonts -- fine for firmware/emulator, but
//! never something a web server (`web-companion`) should link. This crate
//! holds exactly the half of `serial-sync` that never needed `bhk-core` in
//! the first place, so `web-companion`'s `WS6a` host-duplex harness can run
//! the REAL receiver with zero render-stack pollution.
//!
//! # Architecture
//!
//! - [`SerialSyncReceiver`]: a pure, synchronous, byte-fed state machine.
//!   No I/O, no async. It owns a `device_link::Decoder` +
//!   `device_link::chunk::Reassembler` and the `Idle`/`Receiving` protocol
//!   state, and never reads a clock itself -- every "now" it reasons about
//!   (for timeout detection) is passed in by the caller to
//!   [`SerialSyncReceiver::feed`], so timeout behavior is deterministic and
//!   testable without any real wall-clock waiting.
//! - [`SyncReply`] / [`encode_reply`]: the receiver's replies (`Ack`/
//!   `Nack`/`Pong`) and the one shared helper for framing them via
//!   `device_link::encode_frame`, so firmware (WS3) and any host-side test
//!   harness (WS6/WS6a) can never drift on how a reply is put on the wire.
//!
//! [`SerialSyncReceiver::vault_ref`] hands out a shared
//! `Arc<Mutex<Vec<push_protocol::Credential>>>` handle that a caller can
//! either read directly (as `web-companion`'s `WS6a` harness does, to assert
//! a push landed) or wrap in `serial_sync::SerialSyncSource` (the
//! `bhk_core::SyncSource` adapter, which stays in the sibling `serial-sync`
//! crate precisely because it needs `bhk-core`) -- exactly the
//! `SyncServer::get_credentials_ref()` / `PushSyncSource::new()` pattern
//! `emulator` already uses, just with the receiver playing the
//! `SyncServer` role.
//!
//! # Failure posture: last-known-good is preserved
//!
//! [`SerialSyncReceiver::feed`] only swaps the shared vault handle on a
//! *fully verified* sync: `SyncBegin` -> chunks reassembled -> `SyncEnd`
//! whole-blob CRC32 matches -> the reassembled length matches the
//! announced `total_bytes` -> the blob CBOR-decodes as a
//! `push_protocol::SyncRequest`. Any failure at any step (size cap
//! exceeded, CRC/length mismatch, malformed CBOR, or a timeout via the
//! injected `now` crossing the in-flight transfer's deadline) emits a
//! [`SyncReply::Nack`], resets to `Idle`, and never touches the shared
//! vault -- so a bad or interrupted sync can never clobber the last good
//! one.

mod receiver;

pub use receiver::{encode_reply, SerialSyncReceiver, SyncReply, DEFAULT_MAX_SYNC_BLOB_LEN, DEFAULT_SYNC_TIMEOUT};
