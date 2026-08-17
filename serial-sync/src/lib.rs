//! `serial-sync`: the transport-agnostic device-side sync layer for the
//! host<->T-Embed USB-Serial/JTAG link (M1.5 Phase 2,
//! `ai-bitwarden-hw-key-2ox`).
//!
//! This is `WS3a` (`ai-bitwarden-hw-key-2ox.7`), the architect-approved
//! re-slice of WS3: the pure state machine + source, fully
//! host-unit-tested now, with zero dependency on WS2 (the firmware
//! USB-Serial/JTAG byte driver) or any real transport. WS3
//! (`ai-bitwarden-hw-key-2ox.3`) is the later bead that wires
//! [`SerialSyncReceiver`] into the firmware's RX thread and feeds it real
//! bytes off the wire; that wiring is explicitly out of scope here.
//!
//! `WS6a` (`ai-bitwarden-hw-key-2ox.8`) split the pure state machine out of
//! this crate into the sibling `serial-sync-core` crate, because this
//! crate's `bhk-core` dependency (needed for [`SerialSyncSource`] below)
//! transitively pulls in embedded-graphics/u8g2-fonts -- something
//! `web-companion` (a web server, `WS6a`'s host-duplex harness) must never
//! link. [`SerialSyncReceiver`], [`SyncReply`], and [`encode_reply`] now
//! live in `serial-sync-core` and are re-exported here unchanged, so
//! existing callers naming `serial_sync::SerialSyncReceiver` etc. keep
//! compiling; `web-companion` depends on `serial-sync-core` directly
//! instead, skipping this crate (and its `bhk-core` dependency) entirely.
//! See `serial-sync-core/src/lib.rs` and `Cargo.toml` for the split's full
//! rationale.
//!
//! # Architecture
//!
//! - [`SerialSyncReceiver`] (from `serial-sync-core`): a pure,
//!   synchronous, byte-fed state machine. No I/O, no async. It owns a
//!   `device_link::Decoder` + `device_link::chunk::Reassembler` and the
//!   `Idle`/`Receiving` protocol state, and never reads a clock itself --
//!   every "now" it reasons about (for timeout detection) is passed in by
//!   the caller to [`SerialSyncReceiver::feed`], so timeout behavior is
//!   deterministic and testable without any real wall-clock waiting.
//! - [`SyncReply`] / [`encode_reply`] (from `serial-sync-core`): the
//!   receiver's replies (`Ack`/`Nack`/`Pong`) and the one shared helper for
//!   framing them via `device_link::encode_frame`, so firmware (WS3) and
//!   any host-side test harness (WS6/WS6a) can never drift on how a reply
//!   is put on the wire.
//! - [`SerialSyncSource`]: a `bhk_core::SyncSource` implementation, a
//!   structural clone of `emulator::desktop::PushSyncSource`. Reads
//!   whatever the receiver most recently swapped into the shared vault
//!   handle and maps `push_protocol::Credential -> bhk_core::VaultItem`.
//!   This is the one piece that stays in THIS crate rather than
//!   `serial-sync-core`, precisely because it needs `bhk-core`.
//!
//! A [`SerialSyncReceiver`] and the [`SerialSyncSource`] built from
//! [`SerialSyncReceiver::vault_ref`] share one `Arc<Mutex<Vec<Credential>>>`
//! handle -- exactly the `SyncServer::get_credentials_ref()` /
//! `PushSyncSource::new()` pattern `emulator` already uses, just with the
//! receiver playing the `SyncServer` role.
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

mod source;

pub use serial_sync_core::{encode_reply, SerialSyncReceiver, SyncReply, DEFAULT_MAX_SYNC_BLOB_LEN, DEFAULT_SYNC_TIMEOUT};
pub use source::SerialSyncSource;
