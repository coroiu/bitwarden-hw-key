//! Device transport abstraction: pushing a `push_protocol::SyncRequest`
//! (server -> device, CBOR over HTTP for Phase 1) to whatever hardware key
//! is currently reachable.
//!
//! Two traits do the work:
//!
//! - `DeviceTransport` -- a single connected/addressable device that can
//!   accept a credential push (`push`) and describe itself (`descriptor`).
//! - `TransportProvider` -- enumerates devices reachable over one medium
//!   (`list_targets`, no network needed) and opens a `DeviceTransport` for
//!   a chosen one (`connect`, fallible -- the id may be stale/unknown).
//!
//! Phase 1 (this bead, ai-bitwarden-hw-key-eml.5) implements exactly one
//! medium: `HttpEmulatorTransport` / `EmulatorTransportProvider`, talking to
//! the desktop emulator's `/api/sync` (`emulator/src/desktop/http_server.rs`,
//! UNCHANGED by this crate) over plain HTTP + CBOR -- the async port of the
//! retired `companion::push_to_device` (`ureq` -> `reqwest`). BLE/USB
//! providers are Phase 2 (the T-Embed hardware migration); see `DeviceKind`.
//!
//! See `crate::state::TransportRegistry` for how multiple providers (future
//! BLE/USB) would union under one `list_all_targets`/`connect` surface, and
//! `crate::transport_routes` for the HTTP surface built on top of this
//! module.
//!
//! ## Security posture
//!
//! `TransportError` is deliberately opaque to HTTP callers -- same posture
//! as `crate::vault::VaultSyncError`: never forwarded verbatim over HTTP,
//! only logged server-side (see `crate::transport_routes::log_transport_error`).
//! Neither `DeviceDescriptor` nor `TransportError` ever carries credential
//! data; the plaintext password only ever appears in the CBOR body built
//! inside `HttpEmulatorTransport::push`.

use std::fmt;
use std::sync::Once;
use std::time::{Duration, Instant};

use device_link::usb::{COMPOSITE_PID, ESPRESSIF_VID, SAFE_MODE_TOUCH_BAUD, USJ_PID};
use device_link::{
    encode_chunks, encode_frame, DeviceDescriptor as LinkDeviceDescriptor,
    MessageType, SyncBegin, SyncEnd, SyncNack,
};
use push_protocol::{SyncRequest, SyncResponse};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_serial::{SerialPortBuilderExt, SerialPortInfo, SerialPortType, SerialStream};

/// Installs the process-wide rustls `CryptoProvider` exactly once. See the
/// `rustls` dependency comment in `Cargo.toml` for the full "why": reqwest
/// 0.13's resolved feature set here (`rustls-no-provider`) does not
/// auto-install a default provider the way its `rustls` meta-feature would,
/// so `reqwest::Client::new()` panics at construction time until this runs.
/// Idempotent -- `install_default` returning `Err` (already installed,
/// e.g. by some other crate in the process) is not a bug and is ignored.
fn ensure_crypto_provider_installed() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Default base URL for the desktop emulator's HTTP sync server (see
/// `emulator/src/desktop/http_server.rs`). Overridable via the `EMULATOR_URL`
/// env var, resolved once in `main.rs` (see `state::TransportRegistry::with_emulator`
/// callers) -- this constant is only the documented fallback, not something
/// `transport.rs` itself reads from the environment.
pub const DEFAULT_EMULATOR_URL: &str = "http://127.0.0.1:8080";

/// Fixed id for the (currently sole) emulator target. Both
/// `EmulatorTransportProvider::connect` and the descriptor builder key off
/// this constant so the id used to list a device and the id used to
/// address it can't drift apart.
const EMULATOR_DEVICE_ID: &str = "emulator";

/// Distinguishes the physical/logical medium a `DeviceTransport` talks
/// over. `Emulator` is Phase 1 (HTTP+CBOR to the desktop emulator);
/// `UsbSerial` is Phase 2 (WS4, `ai-bitwarden-hw-key-2ox.4`) -- the
/// USB-Serial/JTAG link to a physical T-Embed, framed via `device_link`. BLE
/// is a still-unimplemented future addition. `#[non_exhaustive]` so adding
/// that variant later isn't a breaking change for any match arm outside
/// this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeviceKind {
    Emulator,
    UsbSerial,
}

/// Browser-facing device descriptor. No credential data of any kind -- safe
/// to serialize directly into an HTTP response body (see
/// `crate::transport_routes::list_devices`).
#[derive(Debug, Clone, Serialize)]
pub struct DeviceDescriptor {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
}

fn emulator_descriptor() -> DeviceDescriptor {
    DeviceDescriptor {
        id: EMULATOR_DEVICE_ID.to_string(),
        name: "Desktop Emulator".to_string(),
        kind: DeviceKind::Emulator,
    }
}

/// Errors from a `DeviceTransport`/`TransportProvider`. Deliberately opaque
/// to HTTP callers -- see module docs.
#[derive(Debug)]
pub enum TransportError {
    /// The device could not be reached at all (connection refused, DNS
    /// failure, timeout, etc.) -- a network-level failure, not a protocol
    /// one.
    Unreachable(String),
    /// The device was reached but its response could not be parsed as a
    /// valid `SyncResponse`, or it reported a non-success HTTP status, or
    /// the outbound request itself could not be encoded.
    Protocol(String),
    /// `TransportProvider::connect` (or `TransportRegistry::connect`) was
    /// asked for a device id that no registered provider recognizes.
    UnknownDevice(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Unreachable(msg) => write!(f, "device unreachable: {msg}"),
            TransportError::Protocol(msg) => write!(f, "device protocol error: {msg}"),
            TransportError::UnknownDevice(id) => write!(f, "unknown device: {id}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// A connected/addressable device that can accept a credential push.
/// Obtained via `TransportProvider::connect`.
#[async_trait::async_trait]
pub trait DeviceTransport: Send + Sync {
    /// Pushes `request` to the device and returns its typed reply. Never
    /// logs or otherwise leaks `request` (which carries plaintext
    /// passwords) outside of the wire payload itself.
    async fn push(&self, request: &SyncRequest) -> Result<SyncResponse, TransportError>;

    /// The descriptor for the device this transport is connected to.
    fn descriptor(&self) -> DeviceDescriptor;
}

/// Enumerates and connects to devices reachable over one medium (e.g. "the
/// emulator over HTTP", later "BLE scan results", "USB serial ports").
#[async_trait::async_trait]
pub trait TransportProvider: Send + Sync {
    /// Lists every device this provider currently sees. No network access
    /// required -- for `EmulatorTransportProvider` this is a fixed,
    /// statically-known single entry; a future BLE provider would return
    /// the results of its last scan.
    fn list_targets(&self) -> Vec<DeviceDescriptor>;

    /// Opens a `DeviceTransport` for `id`. Fails with
    /// `TransportError::UnknownDevice` if this provider doesn't recognize
    /// `id` (e.g. it belongs to a different provider, or the device is
    /// gone) -- `crate::state::TransportRegistry::connect` relies on this
    /// specific variant to know when to try the next provider.
    async fn connect(&self, id: &str) -> Result<Box<dyn DeviceTransport>, TransportError>;
}

/// `DeviceTransport` that pushes to the desktop emulator's `/api/sync` over
/// plain HTTP + CBOR. This is the async port of the retired
/// `companion::push_to_device` (`ureq::post` -> `reqwest::Client::post`),
/// including decoding the JSON `SyncResponse` reply (the retired CLI
/// discarded it; this returns it typed).
///
/// Holds a `reqwest::Client` rather than constructing one per call --
/// `reqwest::Client` is designed to be built once and reused/cheaply cloned
/// (it wraps a connection pool internally).
pub struct HttpEmulatorTransport {
    base_url: String,
    client: reqwest::Client,
}

impl HttpEmulatorTransport {
    #[must_use]
    pub fn new(base_url: String) -> Self {
        ensure_crypto_provider_installed();
        Self {
            base_url,
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait::async_trait]
impl DeviceTransport for HttpEmulatorTransport {
    async fn push(&self, request: &SyncRequest) -> Result<SyncResponse, TransportError> {
        let mut cbor_body = Vec::new();
        ciborium::into_writer(request, &mut cbor_body)
            .map_err(|err| TransportError::Protocol(format!("failed to encode CBOR: {err}")))?;

        let url = format!("{}/api/sync", self.base_url);
        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/cbor")
            .body(cbor_body)
            .send()
            .await
            .map_err(|err| TransportError::Unreachable(err.to_string()))?;

        if !response.status().is_success() {
            return Err(TransportError::Protocol(format!(
                "device responded with status {}",
                response.status()
            )));
        }

        response
            .json::<SyncResponse>()
            .await
            .map_err(|err| TransportError::Protocol(format!("failed to decode response: {err}")))
    }

    fn descriptor(&self) -> DeviceDescriptor {
        emulator_descriptor()
    }
}

/// `TransportProvider` for the single desktop-emulator target. Phase 1's
/// only provider.
pub struct EmulatorTransportProvider {
    base_url: String,
}

impl EmulatorTransportProvider {
    #[must_use]
    pub fn new(base_url: String) -> Self {
        Self { base_url }
    }
}

#[async_trait::async_trait]
impl TransportProvider for EmulatorTransportProvider {
    fn list_targets(&self) -> Vec<DeviceDescriptor> {
        // Built without constructing a `HttpEmulatorTransport` (and thus
        // without allocating a `reqwest::Client`) -- listing targets should
        // not require standing up a connection pool. See `emulator_descriptor`.
        vec![emulator_descriptor()]
    }

    async fn connect(&self, id: &str) -> Result<Box<dyn DeviceTransport>, TransportError> {
        if id == EMULATOR_DEVICE_ID {
            Ok(Box::new(HttpEmulatorTransport::new(self.base_url.clone())))
        } else {
            Err(TransportError::UnknownDevice(id.to_string()))
        }
    }
}

// ---------------------------------------------------------------------
// USB-serial transport (WS4, `ai-bitwarden-hw-key-2ox.4`)
// ---------------------------------------------------------------------
//
// `DeviceTransport`/`TransportProvider` pair that talks to a physical
// T-Embed over its USB-Serial/JTAG port, framing every message with
// `device_link` (WS1, merged). This crate does not touch the firmware side
// (WS2/WS3) at all -- it only opens a host OS serial port and speaks the
// same wire protocol `device_link`'s doctest documents.
//
// True end-to-end (a real T-Embed, or WS6's PTY device-simulator) is out of
// scope here; see the `usb_serial` test submodule below for what IS proven
// on this host, with no hardware: the wire-encoding logic
// (`encode_push_frames`) and the generic frame-reading loop (`read_until`)
// against an in-memory `tokio::io::duplex` stream standing in for a real
// serial port.

/// Interface numbers of the composite device's CDC-ACM function: 0 is the
/// communication interface (what Linux and Windows report for its serial
/// port), 1 the data interface (what macOS reports). The order is fixed by the
/// firmware's `bhk_usb.c` descriptor.
const COMPOSITE_CDC_INTERFACES: [u8; 2] = [0, 1];

/// Baud rate passed to `tokio_serial::new`. USB-Serial/JTAG is a native USB
/// virtual serial port -- there is no real baud negotiation over USB, but
/// `tokio_serial`'s builder API requires *a* value. Picked a conventional
/// number purely so connection logs/tooling don't show something stranger
/// like `0`.
const USB_SERIAL_BAUD_RATE: u32 = 115_200;
const _: () = assert!(USB_SERIAL_BAUD_RATE != SAFE_MODE_TOUCH_BAUD);

/// Wire chunk size for `SyncChunk` frames. Comfortably under
/// `device_link::MAX_PAYLOAD_LEN` (8 KiB) to leave framing headroom, and
/// small enough that the firmware's USB-CDC receive path (embedded,
/// memory-constrained) never needs to hold more than one chunk in flight.
/// 1 KiB is a balance point: large enough to keep the per-credential-set
/// frame count low, small enough to stay well clear of any embedded RX
/// buffer limit.
const SYNC_CHUNK_LEN: usize = 1024;

/// How many bytes `UsbSerialTransport::push` writes per OS-level write
/// call before pausing [`PACING_INTER_PIECE_DELAY`] -- see that write
/// loop's doc comment for the real-hardware byte loss this pacing was
/// added to fix (ai-bitwarden-hw-key-1u9). Deliberately smaller than
/// `SYNC_CHUNK_LEN` itself: pacing needs to break up bursts within a
/// single chunk's bytes too, not just between chunks.
const PACING_PIECE_LEN: usize = 512;

/// Pause between each [`PACING_PIECE_LEN`]-byte piece `push` writes.
/// Comfortably longer than the firmware's 10ms RX poll tick
/// (`main.rs::serial_sync_rx_loop`), giving the device a real chance to
/// drain what was just written before more arrives.
const PACING_INTER_PIECE_DELAY: Duration = Duration::from_millis(15);

/// How long `UsbSerialTransportProvider::connect`'s Ping/Pong handshake
/// waits for a `Pong` before giving up. A Ping/Pong round trip only proves
/// the link layer is alive and does no real work on the device side, so
/// this is short.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long `UsbSerialTransport::push` waits for a `SyncAck`/`SyncNack`
/// after writing the full `SyncBegin`/`SyncChunk*`/`SyncEnd` sequence.
/// Longer than `HANDSHAKE_TIMEOUT` because the device may need to decode
/// CBOR, persist to NVS, and update its UI before replying.
///
/// # Must stay strictly greater than the device's own sync timeout
///
/// The firmware's `serial_sync_core::SerialSyncReceiver` aborts a
/// stalled/corrupted in-flight transfer and replies with a
/// `SyncNack(Timeout)` after its own `DEFAULT_SYNC_TIMEOUT` (`serial-sync-
/// core/src/receiver.rs`, currently 10s). This constant used to also be
/// exactly 10s (found investigating `ai-bitwarden-hw-key-1u9`): a
/// well-behaved device that correctly detects a stall and starts writing
/// its Timeout `SyncNack` right at the 10s mark has no guaranteed way to
/// get that reply back to the host before the host's OWN 10s deadline
/// elapses -- the host would then report a generic "timed out waiting for
/// device reply" (`TransportError::Unreachable`) instead of the device's
/// real, more actionable reason (`TransportError::Protocol`), even though
/// `read_until` already handles `SyncNack` correctly (see its doc comment)
/// -- there was simply no Nack to see yet. Kept at double the device's
/// timeout (not just "+1s") so this margin survives comfortably even if
/// `DEFAULT_SYNC_TIMEOUT` or scheduling jitter changes later; see
/// `push_reply_timeout_has_margin_over_device_sync_timeout` for the
/// regression test pinning this relationship.
const PUSH_REPLY_TIMEOUT: Duration = Duration::from_secs(20);

/// CRC32 (CRC-32/ISO-HDLC) of the whole CBOR `SyncRequest` blob, for
/// `device_link::SyncEnd::crc32_of_whole_blob`. Was a hand-rolled
/// `crc::Crc::<u32>::new(&CRC_32_ISO_HDLC)` call (this crate's own `crc` dep,
/// separate from `device_link`'s internal per-frame CRC32, which is
/// `pub(crate)` to that crate). Now delegates to `device_link::crc32`
/// (ai-bitwarden-hw-key-2ox.7 / `WS3a`), which exposes exactly the same
/// whole-blob CRC32 at the crate root so this and the `serial-sync`
/// receiver's `SyncEnd` verification can never silently disagree about
/// which CRC32 variant is in play.
fn crc32_of(blob: &[u8]) -> u32 {
    device_link::crc32(blob)
}

/// Pure filter: narrows a raw serial-port enumeration (as returned by
/// `tokio_serial::available_ports`) down to the ports the sync protocol can be
/// spoken on. Factored out of `UsbSerialTransportProvider::list_targets`/
/// `connect` so it is unit-testable without any real hardware or OS-level port
/// enumeration -- see the `usb_serial` test submodule.
///
/// The device shows up in one of two ways (see `device_link::usb`): as the
/// ESP32-S3's built-in USB-Serial/JTAG controller, or as the composite
/// CDC-ACM + FIDO HID device, of which only the CDC port is accepted.
///
/// macOS lists each port twice, as `/dev/cu.*` and `/dev/tty.*`; only the
/// former is kept, so one board is one entry.
///
/// The returned `DeviceDescriptor::id` is the OS port name (e.g.
/// `/dev/cu.usbmodemXXXX`, `COM3`) -- the same string `connect` receives
/// back and must be able to open.
fn usb_serial_targets(ports: &[SerialPortInfo]) -> Vec<DeviceDescriptor> {
    ports
        .iter()
        .filter(|port| !port.port_name.starts_with("/dev/tty."))
        .filter_map(|port| {
            let SerialPortType::UsbPort(usb) = &port.port_type else {
                return None;
            };
            if usb.vid != ESPRESSIF_VID {
                return None;
            }
            let fallback_name = match usb.pid {
                USJ_PID => "T-Embed (USB Serial/JTAG)",
                // An unknown interface number is accepted: the composite
                // device has only the one serial port.
                COMPOSITE_PID
                    if usb
                        .interface
                        .is_none_or(|n| COMPOSITE_CDC_INTERFACES.contains(&n)) =>
                {
                    "T-Embed (USB)"
                }
                _ => return None,
            };
            Some(DeviceDescriptor {
                id: port.port_name.clone(),
                name: usb
                    .product
                    .clone()
                    .unwrap_or_else(|| fallback_name.to_string()),
                kind: DeviceKind::UsbSerial,
            })
        })
        .collect()
}

/// Builds the wire bytes for one `push`: `SyncBegin`, then chunked
/// `SyncChunk` frames carrying the CBOR `SyncRequest` blob, then `SyncEnd`
/// (with the whole-blob CRC32). Pure (no I/O) so it's directly unit
/// testable -- see `usb_serial::push_frames_roundtrip_through_decoder_and_reassembler`.
///
/// # Errors
///
/// Returns `TransportError::Protocol` if `request` cannot be CBOR-encoded,
/// if the blob is too large to fit `total_bytes`/`item_count`'s `u32`
/// fields (would require an unrealistic ~4 billion bytes or credentials),
/// or if `device_link` itself rejects the framing (shouldn't happen given
/// `SYNC_CHUNK_LEN`'s clamp, but propagated rather than unwrapped).
fn encode_push_frames(request: &SyncRequest, chunk_len: usize) -> Result<Vec<u8>, TransportError> {
    let blob = device_link::to_cbor(request)
        .map_err(|err| TransportError::Protocol(format!("failed to encode SyncRequest: {err}")))?;

    let total_bytes = u32::try_from(blob.len())
        .map_err(|_| TransportError::Protocol("sync blob too large to encode".to_string()))?;
    let item_count = u32::try_from(request.credentials.len())
        .map_err(|_| TransportError::Protocol("too many credentials to encode".to_string()))?;

    let begin_payload = device_link::to_cbor(&SyncBegin { total_bytes, item_count })
        .map_err(|err| TransportError::Protocol(format!("failed to encode SyncBegin: {err}")))?;
    let mut wire = encode_frame(MessageType::SyncBegin, 0, &begin_payload)
        .map_err(|err| TransportError::Protocol(format!("failed to frame SyncBegin: {err}")))?;

    for chunk_frame in encode_chunks(MessageType::SyncChunk, &blob, chunk_len)
        .map_err(|err| TransportError::Protocol(format!("failed to chunk sync blob: {err}")))?
    {
        wire.extend_from_slice(&chunk_frame);
    }

    let end_payload = device_link::to_cbor(&SyncEnd { crc32_of_whole_blob: crc32_of(&blob) })
        .map_err(|err| TransportError::Protocol(format!("failed to encode SyncEnd: {err}")))?;
    let end_frame = encode_frame(MessageType::SyncEnd, 0, &end_payload)
        .map_err(|err| TransportError::Protocol(format!("failed to frame SyncEnd: {err}")))?;
    wire.extend_from_slice(&end_frame);

    Ok(wire)
}

/// Reads frames from `port` until `handle` returns `Some(value)` for one of
/// them, or `overall_timeout` elapses since the call started.
///
/// Every decoded frame is checked against two universal cases before being
/// handed to `handle`:
/// - `MessageType::Log`: forwarded to `tracing::info!` (never to `handle`)
///   -- the firmware may emit diagnostic log lines at any point, and they
///   are never the reply a caller is waiting for.
/// - `MessageType::SyncNack`: mapped straight to
///   `TransportError::Protocol` with the device's own message -- a device
///   that has decided to reject a sync should never be mistaken for one
///   that simply hasn't replied yet.
///
/// Frame-level decode errors (CRC mismatch, unknown type, magic-word resync
/// noise) are logged at `debug` and skipped, not treated as fatal --
/// `device_link::decoder::Decoder` already knows how to resync past those;
/// see its module docs.
///
/// Generic over `R: AsyncRead` (not tied to `SerialStream`) specifically so
/// tests can drive this against an in-memory `tokio::io::duplex` half
/// instead of a real serial port -- see the `usb_serial` test submodule.
///
/// # Errors
///
/// Returns `TransportError::Unreachable` if `overall_timeout` elapses, the
/// underlying read errors, or the port reports EOF (0 bytes read) before
/// `handle` is satisfied. Returns `TransportError::Protocol` if a
/// `SyncNack` frame arrives, or if a structured payload `handle` itself
/// tries to decode is malformed.
async fn read_until<R, T, F>(
    port: &mut R,
    overall_timeout: Duration,
    mut handle: F,
) -> Result<T, TransportError>
where
    R: AsyncRead + Unpin,
    F: FnMut(&device_link::Frame) -> Result<Option<T>, TransportError>,
{
    let deadline = Instant::now() + overall_timeout;
    let mut decoder = device_link::Decoder::new();
    let mut buf = [0u8; 1024];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TransportError::Unreachable(
                "timed out waiting for device reply".to_string(),
            ));
        }

        let read = tokio::time::timeout(remaining, port.read(&mut buf))
            .await
            .map_err(|_elapsed| {
                TransportError::Unreachable("timed out waiting for device reply".to_string())
            })?
            .map_err(|err| TransportError::Unreachable(format!("serial read error: {err}")))?;

        if read == 0 {
            return Err(TransportError::Unreachable(
                "device closed the connection".to_string(),
            ));
        }

        decoder.feed(&buf[..read]);
        while let Some(result) = decoder.poll() {
            match result {
                Ok(frame) => {
                    if frame.msg_type == MessageType::Log {
                        if let Ok(text) = std::str::from_utf8(&frame.payload) {
                            tracing::info!(target: "device", "{text}");
                        }
                        continue;
                    }
                    if frame.msg_type == MessageType::SyncNack {
                        let nack: SyncNack = device_link::from_cbor(&frame.payload).map_err(
                            |err| TransportError::Protocol(format!("bad SyncNack payload: {err}")),
                        )?;
                        return Err(TransportError::Protocol(nack.message));
                    }
                    if let Some(value) = handle(&frame)? {
                        return Ok(value);
                    }
                }
                Err(decode_err) => {
                    tracing::debug!(
                        "frame decode error while waiting for device reply: {decode_err:?}"
                    );
                }
            }
        }
    }
}

/// `DeviceTransport` that talks to a T-Embed over USB-Serial/JTAG, framing
/// every message with `device_link`. Holds the open stream behind a
/// `tokio::sync::Mutex` because `DeviceTransport::push` takes `&self`
/// (shared, not exclusive) yet reading/writing a serial port needs `&mut`
/// access -- the same shape `HttpEmulatorTransport` sidesteps by holding a
/// cheaply-cloneable `reqwest::Client` instead.
///
/// Generic over the stream type `S` (defaulting to the real
/// `tokio_serial::SerialStream` so every pre-existing signature naming
/// `UsbSerialTransport` unqualified -- `Box<dyn DeviceTransport>` from
/// `handshake`/`connect`, doc comments, etc. -- keeps compiling unchanged).
/// `ai-bitwarden-hw-key-2ox.7` (`WS3a`) added this generic parameter plus
/// [`UsbSerialTransport::from_stream`] purely as a seam: `WS6a`'s host duplex
/// device-simulator harness needs to construct a transport over an
/// in-memory `tokio::io::duplex` half (paired with a `serial_sync`
/// receiver on the other end) without going through real OS serial-port
/// enumeration. The `connect`/`push` behavior against a real port is
/// unchanged.
pub struct UsbSerialTransport<S = SerialStream> {
    port: Mutex<S>,
    descriptor: DeviceDescriptor,
}

impl<S> UsbSerialTransport<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    /// Constructs a transport directly over an already-open stream,
    /// bypassing the VID/PID port enumeration (`UsbSerialTransportProvider::
    /// connect`) *and* the `Ping`/`Pong` handshake (`Self::handshake`) --
    /// this is a raw construction seam, not a policy decision that a real
    /// connection is alive. Callers that want the handshake proof can still
    /// run their own `Ping`/`Pong` exchange over `stream` before or after
    /// calling this, if a given test needs it.
    ///
    /// Added for `ai-bitwarden-hw-key-2ox.7` (`WS3a`) as the prerequisite for
    /// `WS6a`'s host duplex device-simulator harness: it pairs a
    /// `tokio::io::duplex` with a `serial_sync::SerialSyncReceiver` on the
    /// other end to exercise a full push round trip with no real hardware
    /// and no real port.
    #[must_use]
    pub fn from_stream(stream: S, descriptor: DeviceDescriptor) -> Self {
        Self {
            port: Mutex::new(stream),
            descriptor,
        }
    }

    /// Sends a `Ping` over `port` and waits for a `Pong` (bounded by
    /// `HANDSHAKE_TIMEOUT`), mapping the device's own
    /// `device_link::DeviceDescriptor` into the browser-facing
    /// `DeviceDescriptor` (`id` is the OS port name the caller already
    /// resolved, not anything the device reports about itself).
    ///
    /// # Errors
    ///
    /// Returns `TransportError::Unreachable` if the `Ping` can't be
    /// written, or no `Pong` arrives before the handshake times out /the
    /// port disconnects. Returns `TransportError::Protocol` if a `Pong`
    /// arrives but its payload isn't a valid `device_link::DeviceDescriptor`.
    async fn handshake(mut port: S, id: String) -> Result<Box<dyn DeviceTransport>, TransportError> {
        let ping = encode_frame(MessageType::Ping, 0, &[])
            .map_err(|err| TransportError::Protocol(format!("failed to encode Ping: {err}")))?;
        port.write_all(&ping)
            .await
            .map_err(|err| TransportError::Unreachable(format!("failed to write Ping: {err}")))?;

        let link_descriptor: LinkDeviceDescriptor =
            read_until(&mut port, HANDSHAKE_TIMEOUT, |frame| {
                if frame.msg_type == MessageType::Pong {
                    let descriptor = device_link::from_cbor(&frame.payload).map_err(|err| {
                        TransportError::Protocol(format!("bad Pong payload: {err}"))
                    })?;
                    Ok(Some(descriptor))
                } else {
                    Ok(None)
                }
            })
            .await?;

        let descriptor = DeviceDescriptor {
            id,
            name: link_descriptor.name,
            kind: DeviceKind::UsbSerial,
        };
        Ok(Box::new(UsbSerialTransport {
            port: Mutex::new(port),
            descriptor,
        }))
    }
}

#[async_trait::async_trait]
impl<S> DeviceTransport for UsbSerialTransport<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    async fn push(&self, request: &SyncRequest) -> Result<SyncResponse, TransportError> {
        let wire = encode_push_frames(request, SYNC_CHUNK_LEN)?;

        let mut port = self.port.lock().await;
        // Paced write, NOT a single `write_all(&wire)` -- confirmed on real
        // T-Embed CC1101 hardware (ai-bitwarden-hw-key-1u9): an unpaced
        // write_all of a multi-chunk sync (tens of KB) reliably reassembled
        // short on the device side (e.g. "reassembled 5607 bytes but
        // SyncBegin declared 7655", a loss of exactly one local-read-
        // buffer's worth of bytes), even after widening the device's
        // USB-Serial-JTAG RX ring buffer -- the OS-level USB write from
        // this host simply outruns whatever the device can absorb between
        // its 10ms poll ticks. Writing in small `PACING_PIECE_LEN` pieces
        // with a `PACING_INTER_PIECE_DELAY` pause between each -- rather
        // than one unpaced burst -- eliminated the loss in repeated
        // real-hardware runs at both 30 and 60 credentials (the sizes that
        // previously lost bytes). This does NOT fix every real-hardware
        // failure mode found investigating this bead: a sync large enough
        // to make the device exhaust heap while reassembling/decoding the
        // blob crashes and reboots it regardless of write pacing (see the
        // bead's comments and the follow-up this finding produced) --
        // pacing only addresses the transport-level byte-loss failure
        // mode, not a device-side memory ceiling.
        for chunk in wire.chunks(PACING_PIECE_LEN) {
            port.write_all(chunk).await.map_err(|err| {
                TransportError::Unreachable(format!("failed to write sync frames: {err}"))
            })?;
            tokio::time::sleep(PACING_INTER_PIECE_DELAY).await;
        }

        read_until(&mut *port, PUSH_REPLY_TIMEOUT, |frame| {
            if frame.msg_type == MessageType::SyncAck {
                let response = device_link::from_cbor(&frame.payload).map_err(|err| {
                    TransportError::Protocol(format!("bad SyncAck payload: {err}"))
                })?;
                Ok(Some(response))
            } else {
                Ok(None)
            }
        })
        .await
    }

    fn descriptor(&self) -> DeviceDescriptor {
        self.descriptor.clone()
    }
}

/// `TransportProvider` for physical T-Embed devices reachable over
/// USB-Serial/JTAG. Unlike `EmulatorTransportProvider` (one fixed target),
/// this scans the host's serial ports fresh on every `list_targets`/
/// `connect` call -- a T-Embed can be plugged in or unplugged between
/// browser polls, and there is no cheaper "last known scan" to cache
/// (`tokio_serial::available_ports` is a fast local OS call, not a network
/// round trip).
#[derive(Debug, Default, Clone, Copy)]
pub struct UsbSerialTransportProvider;

impl UsbSerialTransportProvider {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl TransportProvider for UsbSerialTransportProvider {
    fn list_targets(&self) -> Vec<DeviceDescriptor> {
        match tokio_serial::available_ports() {
            Ok(ports) => usb_serial_targets(&ports),
            Err(err) => {
                tracing::debug!("failed to enumerate serial ports: {err}");
                Vec::new()
            }
        }
    }

    async fn connect(&self, id: &str) -> Result<Box<dyn DeviceTransport>, TransportError> {
        let ports = tokio_serial::available_ports().map_err(|err| {
            TransportError::Unreachable(format!("failed to enumerate serial ports: {err}"))
        })?;
        if !usb_serial_targets(&ports).iter().any(|d| d.id == id) {
            return Err(TransportError::UnknownDevice(id.to_string()));
        }

        let port = tokio_serial::new(id, USB_SERIAL_BAUD_RATE)
            .open_native_async()
            .map_err(|err| {
                TransportError::Unreachable(format!("failed to open serial port {id}: {err}"))
            })?;

        UsbSerialTransport::handshake(port, id.to_string()).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use push_protocol::Credential;
    use uuid::Uuid;

    use super::*;

    fn sample_sync_request() -> SyncRequest {
        SyncRequest {
            credentials: vec![Credential {
                id: Uuid::new_v4(),
                name: "GitHub".to_string(),
                username: "octocat".to_string(),
                password: "hunter2".to_string(),
                uri: Some("https://github.com".to_string()),
                notes: None,
                passkeys: Vec::new(),
            }],
        }
    }

    /// Real wire-format proof, matching the retired `companion` crate's
    /// `sync_request_round_trips_through_cbor` test: encode via
    /// `ciborium::into_writer`, decode via `ciborium::from_reader`, using
    /// the REAL `push_protocol` types -- not a hand-rolled stand-in for the
    /// wire format.
    #[test]
    fn sync_request_round_trips_through_cbor() {
        let request = sample_sync_request();

        let mut bytes = Vec::new();
        ciborium::into_writer(&request, &mut bytes).expect("encode should succeed");

        let decoded: SyncRequest =
            ciborium::from_reader(bytes.as_slice()).expect("decode should succeed");

        assert_eq!(decoded.credentials.len(), 1);
        assert_eq!(decoded.credentials[0].id, request.credentials[0].id);
        assert_eq!(decoded.credentials[0].password, "hunter2");
    }

    #[test]
    fn emulator_provider_lists_exactly_one_emulator_target() {
        let provider = EmulatorTransportProvider::new(DEFAULT_EMULATOR_URL.to_string());
        let targets = provider.list_targets();

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "emulator");
        assert_eq!(targets[0].kind, DeviceKind::Emulator);
    }

    #[tokio::test]
    async fn connect_to_unknown_id_is_a_clean_error() {
        let provider = EmulatorTransportProvider::new(DEFAULT_EMULATOR_URL.to_string());
        let result = provider.connect("some-other-device").await;

        assert!(matches!(result, Err(TransportError::UnknownDevice(_))));
    }

    #[tokio::test]
    async fn connect_to_known_id_succeeds() {
        let provider = EmulatorTransportProvider::new(DEFAULT_EMULATOR_URL.to_string());
        let result = provider.connect("emulator").await;

        assert!(result.is_ok());
    }

    /// Proves the "device unreachable" path maps cleanly to
    /// `TransportError::Unreachable` rather than panicking, without needing
    /// the real emulator binary running: binds a `TcpListener` to get a
    /// free loopback port, then immediately drops it so nothing is
    /// listening there anymore before the push is attempted.
    #[tokio::test]
    async fn push_to_unreachable_device_is_a_clean_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
        let addr = listener.local_addr().expect("read local addr");
        drop(listener);

        let transport = HttpEmulatorTransport::new(format!("http://{addr}"));
        let result = transport.push(&sample_sync_request()).await;

        assert!(matches!(result, Err(TransportError::Unreachable(_))));
    }

    /// Tests for the USB-serial transport (WS4). None of these touch real
    /// hardware or an OS serial port:
    ///
    /// - `encode_push_frames`/`crc32_of`/`usb_serial_targets` are pure
    ///   functions, tested directly.
    /// - `read_until` (the handshake/reply-read loop) is generic over any
    ///   `AsyncRead`, so it's tested against an in-memory
    ///   `tokio::io::duplex` half standing in for a serial port.
    /// - `UsbSerialTransportProvider::connect` against a real (but
    ///   guaranteed-absent-in-CI) fake port id, proving the
    ///   `UnknownDevice` mapping without needing a device plugged in.
    ///
    /// True end-to-end against a real T-Embed or a PTY-backed device
    /// simulator is WS6's job, not this bead's -- see the bead's
    /// completion report for what remains explicitly unverified.
    mod usb_serial {
        use tokio::io::AsyncWriteExt;
        use tokio_serial::UsbPortInfo;

        use super::*;

        fn sample_link_descriptor() -> LinkDeviceDescriptor {
            LinkDeviceDescriptor {
                name: "T-Embed CC1101".to_string(),
                fw_version: "0.1.0".to_string(),
                panel_w: 320,
                panel_h: 170,
                ..Default::default()
            }
        }

        fn usb_port(port_name: &str, vid: u16, pid: u16, interface: Option<u8>) -> SerialPortInfo {
            SerialPortInfo {
                port_name: port_name.to_string(),
                port_type: SerialPortType::UsbPort(UsbPortInfo {
                    vid,
                    pid,
                    serial_number: None,
                    manufacturer: None,
                    product: None,
                    interface,
                }),
            }
        }

        fn target_ids(ports: &[SerialPortInfo]) -> Vec<String> {
            usb_serial_targets(ports)
                .into_iter()
                .map(|d| d.id)
                .collect()
        }

        #[test]
        fn usb_serial_targets_includes_the_usb_serial_jtag_port() {
            let ports = [usb_port(
                "/dev/cu.usbmodem1101",
                ESPRESSIF_VID,
                USJ_PID,
                None,
            )];

            let targets = usb_serial_targets(&ports);

            assert_eq!(targets.len(), 1);
            assert_eq!(targets[0].id, "/dev/cu.usbmodem1101");
            assert_eq!(targets[0].name, "T-Embed (USB Serial/JTAG)");
            assert_eq!(targets[0].kind, DeviceKind::UsbSerial);
        }

        #[test]
        fn usb_serial_targets_includes_the_composite_cdc_port() {
            // 1 is what macOS reports, 0 Linux/Windows.
            for interface in [Some(0), Some(1), None] {
                let ports = [usb_port("COM3", ESPRESSIF_VID, COMPOSITE_PID, interface)];

                let targets = usb_serial_targets(&ports);

                assert_eq!(targets.len(), 1, "interface {interface:?}");
                assert_eq!(targets[0].name, "T-Embed (USB)");
            }
        }

        #[test]
        fn usb_serial_targets_excludes_other_composite_interfaces() {
            let ports = [usb_port("COM4", ESPRESSIF_VID, COMPOSITE_PID, Some(2))];

            assert!(usb_serial_targets(&ports).is_empty());
        }

        #[test]
        fn usb_serial_targets_prefers_the_usb_product_string() {
            let mut port = usb_port("COM3", ESPRESSIF_VID, COMPOSITE_PID, Some(0));
            let SerialPortType::UsbPort(usb) = &mut port.port_type else {
                unreachable!("usb_port builds a USB port");
            };
            usb.product = Some("Bitwarden Key".to_string());

            assert_eq!(usb_serial_targets(&[port])[0].name, "Bitwarden Key");
        }

        #[test]
        fn usb_serial_targets_drops_tty_duplicates() {
            for pid in [USJ_PID, COMPOSITE_PID] {
                let ports = [
                    usb_port("/dev/cu.usbmodem1101", ESPRESSIF_VID, pid, Some(1)),
                    usb_port("/dev/tty.usbmodem1101", ESPRESSIF_VID, pid, Some(1)),
                ];

                assert_eq!(
                    target_ids(&ports),
                    ["/dev/cu.usbmodem1101"],
                    "pid {pid:#06x}"
                );
            }
        }

        #[test]
        fn usb_serial_targets_keeps_linux_tty_nodes() {
            let ports = [usb_port(
                "/dev/ttyACM0",
                ESPRESSIF_VID,
                COMPOSITE_PID,
                Some(0),
            )];

            assert_eq!(target_ids(&ports), ["/dev/ttyACM0"]);
        }

        #[test]
        fn usb_serial_targets_excludes_non_espressif_and_non_usb_ports() {
            let ports = [
                usb_port("/dev/cu.usbserial-other", 0x1234, 0x5678, None),
                // Right product IDs, wrong vendor.
                usb_port("/dev/cu.usbmodem1", 0x1234, USJ_PID, None),
                usb_port("/dev/cu.usbmodem2", 0x1234, COMPOSITE_PID, Some(1)),
                // Right vendor, unknown product.
                usb_port("/dev/cu.usbmodem3", ESPRESSIF_VID, 0x0002, None),
                SerialPortInfo {
                    port_name: "/dev/cu.Bluetooth-Incoming-Port".to_string(),
                    port_type: SerialPortType::Unknown,
                },
            ];

            assert!(usb_serial_targets(&ports).is_empty());
        }

        #[test]
        fn push_frames_roundtrip_through_decoder_and_reassembler() {
            let request = sample_sync_request();

            // Deliberately tiny chunk size so a small test blob still
            // produces multiple SyncChunk frames, exercising the MORE-flag
            // linking, not just the single-chunk case.
            let wire = encode_push_frames(&request, 8).expect("encode should succeed");

            let mut decoder = device_link::Decoder::new();
            decoder.feed(&wire);

            let mut begin = None;
            let mut end = None;
            let mut reassembler = device_link::Reassembler::new();
            while let Some(result) = decoder.poll() {
                let frame = result.expect("every frame in `wire` should be well-formed");
                match frame.msg_type {
                    MessageType::SyncBegin => {
                        begin = Some(
                            device_link::from_cbor::<SyncBegin>(&frame.payload)
                                .expect("SyncBegin payload should decode"),
                        );
                    }
                    MessageType::SyncChunk => reassembler.push(&frame.payload, frame.more()),
                    MessageType::SyncEnd => {
                        end = Some(
                            device_link::from_cbor::<SyncEnd>(&frame.payload)
                                .expect("SyncEnd payload should decode"),
                        );
                    }
                    other => panic!("unexpected frame type in push wire bytes: {other:?}"),
                }
            }

            let blob = reassembler
                .finish()
                .expect("reassembler should see a terminal (non-MORE) SyncChunk frame");
            let reassembled_request: SyncRequest =
                device_link::from_cbor(&blob).expect("reassembled blob should decode as SyncRequest");

            assert_eq!(reassembled_request.credentials.len(), request.credentials.len());
            assert_eq!(reassembled_request.credentials[0].id, request.credentials[0].id);
            assert_eq!(
                reassembled_request.credentials[0].password,
                request.credentials[0].password
            );

            let begin = begin.expect("SyncBegin frame should have been present");
            assert_eq!(begin.total_bytes as usize, blob.len());
            assert_eq!(begin.item_count as usize, request.credentials.len());

            let end = end.expect("SyncEnd frame should have been present");
            assert_eq!(end.crc32_of_whole_blob, crc32_of(&blob));
        }

        #[tokio::test]
        async fn read_until_finds_pong_and_maps_to_device_descriptor() {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let link_descriptor = sample_link_descriptor();
            let pong_payload = device_link::to_cbor(&link_descriptor).unwrap();
            let pong = encode_frame(MessageType::Pong, 0, &pong_payload).unwrap();
            server.write_all(&pong).await.unwrap();

            let decoded: LinkDeviceDescriptor =
                read_until(&mut client, Duration::from_secs(1), |frame| {
                    if frame.msg_type == MessageType::Pong {
                        Ok(Some(device_link::from_cbor(&frame.payload).unwrap()))
                    } else {
                        Ok(None)
                    }
                })
                .await
                .expect("should find the Pong frame");

            assert_eq!(decoded, link_descriptor);
        }

        #[tokio::test]
        async fn read_until_forwards_log_frames_and_keeps_reading() {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let log = encode_frame(MessageType::Log, 0, b"booting up").unwrap();
            let link_descriptor = sample_link_descriptor();
            let pong_payload = device_link::to_cbor(&link_descriptor).unwrap();
            let pong = encode_frame(MessageType::Pong, 0, &pong_payload).unwrap();

            let mut wire = log;
            wire.extend_from_slice(&pong);
            server.write_all(&wire).await.unwrap();

            let decoded: LinkDeviceDescriptor =
                read_until(&mut client, Duration::from_secs(1), |frame| {
                    if frame.msg_type == MessageType::Pong {
                        Ok(Some(device_link::from_cbor(&frame.payload).unwrap()))
                    } else {
                        Ok(None)
                    }
                })
                .await
                .expect("Log frame should be skipped, not fatal");

            assert_eq!(decoded, link_descriptor);
        }

        #[tokio::test]
        async fn read_until_sync_nack_maps_to_protocol_error() {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let nack = SyncNack {
                code: 7,
                message: "vault too large for device storage".to_string(),
            };
            let nack_payload = device_link::to_cbor(&nack).unwrap();
            let frame = encode_frame(MessageType::SyncNack, 0, &nack_payload).unwrap();
            server.write_all(&frame).await.unwrap();

            let result: Result<SyncResponse, TransportError> =
                read_until(&mut client, Duration::from_secs(1), |frame| {
                    if frame.msg_type == MessageType::SyncAck {
                        Ok(Some(device_link::from_cbor(&frame.payload).unwrap()))
                    } else {
                        Ok(None)
                    }
                })
                .await;

            match result {
                Err(TransportError::Protocol(msg)) => {
                    assert!(msg.contains("vault too large for device storage"));
                }
                other => panic!("expected TransportError::Protocol, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn read_until_disconnect_before_reply_is_unreachable() {
            let (mut client, server) = tokio::io::duplex(4096);
            drop(server); // EOF as soon as `client` tries to read.

            let result: Result<LinkDeviceDescriptor, TransportError> =
                read_until(&mut client, Duration::from_secs(1), |frame| {
                    if frame.msg_type == MessageType::Pong {
                        Ok(Some(device_link::from_cbor(&frame.payload).unwrap()))
                    } else {
                        Ok(None)
                    }
                })
                .await;

            assert!(matches!(result, Err(TransportError::Unreachable(_))));
        }

        #[tokio::test]
        async fn read_until_garbage_with_no_valid_frame_times_out_as_unreachable() {
            let (mut client, mut server) = tokio::io::duplex(4096);
            server.write_all(b"not a real frame at all").await.unwrap();
            // Deliberately NOT dropping `server` here: this exercises the
            // timeout path (bytes arrive but never form a valid frame),
            // distinct from the immediate-EOF case above.

            let result: Result<LinkDeviceDescriptor, TransportError> =
                read_until(&mut client, Duration::from_millis(100), |frame| {
                    if frame.msg_type == MessageType::Pong {
                        Ok(Some(device_link::from_cbor(&frame.payload).unwrap()))
                    } else {
                        Ok(None)
                    }
                })
                .await;

            assert!(matches!(result, Err(TransportError::Unreachable(_))));
        }

        #[tokio::test]
        async fn connect_to_unknown_id_is_a_clean_error() {
            // No real device is plugged in during this test run, so this
            // id cannot match anything `tokio_serial::available_ports`
            // returns on any host -- proving the `UnknownDevice` mapping
            // without needing hardware.
            let provider = UsbSerialTransportProvider::new();
            let result = provider.connect("definitely-not-a-real-serial-port").await;

            assert!(matches!(result, Err(TransportError::UnknownDevice(_))));
        }

        /// Proves the `from_stream` seam (WS3a): a transport can be built
        /// directly over an in-memory duplex half and used exactly like a
        /// real-port transport, with no VID/PID enumeration and no
        /// `Ping`/`Pong` handshake. This is exactly the shape `WS6a`'s host
        /// duplex device-simulator harness needs -- the other duplex half
        /// stands in for a real T-Embed. The canned `SyncAck` here proves
        /// only that `from_stream` wires the transport up correctly, not
        /// any receiver-side logic (that's `serial-sync`'s job, tested
        /// there).
        #[tokio::test]
        async fn from_stream_transport_pushes_over_an_in_memory_duplex_without_real_hardware() {
            let (client, mut server) = tokio::io::duplex(8192);
            let descriptor = DeviceDescriptor {
                id: "sim".to_string(),
                name: "Simulated T-Embed".to_string(),
                kind: DeviceKind::UsbSerial,
            };
            let transport = UsbSerialTransport::from_stream(client, descriptor.clone());

            let ack = SyncResponse { status: "ok".to_string(), synced: 1, total_bytes: 42 };
            let ack_payload = device_link::to_cbor(&ack).unwrap();
            let ack_frame = encode_frame(MessageType::SyncAck, 0, &ack_payload).unwrap();
            server.write_all(&ack_frame).await.unwrap();

            let response = transport
                .push(&sample_sync_request())
                .await
                .expect("push should succeed against the canned SyncAck");
            assert_eq!(response.status, "ok");
            assert_eq!(response.synced, 1);

            assert_eq!(transport.descriptor().id, descriptor.id);
        }

        /// Regression coverage for `ai-bitwarden-hw-key-1u9`: proves the
        /// `SyncNack` handling in `read_until` (see
        /// `read_until_sync_nack_maps_to_protocol_error` above) actually
        /// reaches callers through the full `DeviceTransport::push` path,
        /// not just the bare `read_until` helper in isolation. Before this
        /// test, `WS6a`'s only push()-level duplex test
        /// (`from_stream_transport_pushes_over_an_in_memory_duplex_without_real_hardware`)
        /// exercised the `SyncAck` success path exclusively -- a real
        /// device's reject reply during `push()` was never proven to
        /// surface as anything other than a raw byte stream `read_until`
        /// happens to also understand.
        #[tokio::test]
        async fn push_surfaces_device_sync_nack_as_protocol_error() {
            let (client, mut server) = tokio::io::duplex(8192);
            let descriptor = DeviceDescriptor {
                id: "sim".to_string(),
                name: "Simulated T-Embed".to_string(),
                kind: DeviceKind::UsbSerial,
            };
            let transport = UsbSerialTransport::from_stream(client, descriptor);

            let nack = SyncNack {
                code: 3,
                message: "sync blob CRC mismatch".to_string(),
            };
            let nack_payload = device_link::to_cbor(&nack).unwrap();
            let nack_frame = encode_frame(MessageType::SyncNack, 0, &nack_payload).unwrap();
            server.write_all(&nack_frame).await.unwrap();

            let result = transport.push(&sample_sync_request()).await;

            match result {
                Err(TransportError::Protocol(msg)) => {
                    assert!(
                        msg.contains("sync blob CRC mismatch"),
                        "expected the device's own Nack message, got: {msg}"
                    );
                }
                other => panic!(
                    "expected TransportError::Protocol carrying the device's Nack reason, got {other:?}"
                ),
            }
        }

        /// Regression coverage for `ai-bitwarden-hw-key-1u9`'s second
        /// finding: even with `SyncNack` handling correct end-to-end
        /// (previous test), the OLD `PUSH_REPLY_TIMEOUT` (10s, identical to
        /// the device's own `DEFAULT_SYNC_TIMEOUT`) raced a well-behaved
        /// device that only starts writing its Timeout `SyncNack` right at
        /// the 10s boundary. Uses `start_paused` virtual time (not a real
        /// ~10s sleep) to simulate the device's reply landing at 10.5s --
        /// after the old timeout, within the new one -- and asserts it
        /// still surfaces as the device's real reason, not a generic
        /// timeout.
        #[tokio::test(start_paused = true)]
        async fn push_reply_timeout_has_margin_over_device_sync_timeout() {
            let (client, mut server) = tokio::io::duplex(8192);
            let descriptor = DeviceDescriptor {
                id: "sim".to_string(),
                name: "Simulated T-Embed".to_string(),
                kind: DeviceKind::UsbSerial,
            };
            let transport = UsbSerialTransport::from_stream(client, descriptor);

            tokio::spawn(async move {
                // Mirrors serial_sync_core::DEFAULT_SYNC_TIMEOUT (10s) plus
                // a little slack for the device to notice, build, and
                // start writing its reply.
                tokio::time::sleep(Duration::from_millis(10_500)).await;
                let nack = SyncNack { code: 2, message: "sync timed out".to_string() };
                let nack_payload = device_link::to_cbor(&nack).unwrap();
                let nack_frame = encode_frame(MessageType::SyncNack, 0, &nack_payload).unwrap();
                server.write_all(&nack_frame).await.unwrap();
            });

            let result = transport.push(&sample_sync_request()).await;

            match result {
                Err(TransportError::Protocol(msg)) => {
                    assert!(msg.contains("sync timed out"), "expected the device's real reason, got: {msg}");
                }
                other => panic!(
                    "expected the device's delayed Timeout SyncNack to still surface as Protocol, got {other:?} -- PUSH_REPLY_TIMEOUT no longer has margin over the device's own timeout"
                ),
            }
        }

        #[test]
        fn usb_serial_provider_list_targets_does_not_panic_with_no_device_attached() {
            // No assertion on contents (this host may or may not have
            // unrelated serial ports attached) -- just proves list_targets
            // never panics/errors out when nothing Espressif-shaped is
            // present.
            let provider = UsbSerialTransportProvider::new();
            let _ = provider.list_targets();
        }

        /// True end-to-end against a REAL T-Embed CC1101 (the gap the doc
        /// comment on this `mod usb_serial` block calls out as WS6's job) --
        /// written while investigating `ai-bitwarden-hw-key-1u9`. Makes a
        /// real Ping/Pong handshake, then a real `push()`, over a real
        /// `/dev/cu.usbmodem*` port. `#[ignore]`d by default (same
        /// convention as `bogus_credentials_login_maps_to_401` in
        /// `src/lib.rs` for the other kind of "needs something outside this
        /// process" test) -- CI has no board plugged in. Run manually with
        /// the board connected and nothing else holding the port:
        /// `SYNC_TEST_PORT=/dev/cu.usbmodem101 cargo test --test-threads=1 -- --ignored real_hardware_push_survives_a_multi_chunk_sync`
        ///
        /// Deliberately generates enough credentials that the encoded CBOR
        /// blob spans several `SYNC_CHUNK_LEN` (1024B) chunks -- a
        /// single-chunk push was never the reported failure mode; this
        /// exercises the actual multi-chunk burst the byte-loss bug this
        /// bead found and fixed (see `push`'s pacing doc comment) was
        /// about. This test proves the device-to-host sync PROTOCOL
        /// round-trips over the real link; it does not (and cannot, from
        /// this crate) drive a real Bitwarden login -- see this bead's
        /// comments for why that's out of scope here, and for the
        /// separate confirmation that the credential list actually
        /// renders on the physical panel afterward.
        ///
        /// Default count (50) is deliberately within the range confirmed
        /// safe on real hardware -- see this bead's comments for a SEPARATE,
        /// unresolved finding: somewhere between 60 and 80 credentials with
        /// these field lengths, the device's own heap allocation fails
        /// ("memory allocation of 32768 bytes failed", captured from a real
        /// boot-log transcript) and it aborts and reboots, regardless of
        /// write pacing. `SYNC_TEST_CRED_COUNT` is overridable (e.g. to `1`
        /// for the single-chunk case, or higher to deliberately reproduce
        /// that crash) for anyone following up on that finding, but running
        /// this test with a value known to cross that threshold WILL reboot
        /// the board.
        #[tokio::test]
        #[ignore = "needs a real T-Embed plugged in; see doc comment for how to run it"]
        async fn real_hardware_push_survives_a_multi_chunk_sync() {
            let port = std::env::var("SYNC_TEST_PORT")
                .unwrap_or_else(|_| "/dev/cu.usbmodem101".to_string());

            let provider = UsbSerialTransportProvider::new();
            let transport = provider
                .connect(&port)
                .await
                .unwrap_or_else(|err| panic!("failed to connect/handshake with {port}: {err}"));

            let cred_count: usize = std::env::var("SYNC_TEST_CRED_COUNT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(50);
            let credentials: Vec<Credential> = (0..cred_count)
                .map(|i| Credential {
                    id: Uuid::new_v4(),
                    name: format!("Test Service {i} - a moderately long display name"),
                    username: format!("user{i}@example.com"),
                    password: format!("Sup3r-S3cr3t-P@ssw0rd-Number-{i}-XyzAbc123"),
                    uri: Some(format!("https://service-{i}.example.com/login")),
                    notes: Some("Some notes text to pad out the payload a bit more.".to_string()),
                    passkeys: Vec::new(),
                })
                .collect();
            let request = SyncRequest { credentials };

            let response = transport
                .push(&request)
                .await
                .unwrap_or_else(|err| panic!("push to real device failed: {err}"));

            assert_eq!(response.synced, cred_count);
            assert_eq!(response.status, "ok");
        }
    }
}
