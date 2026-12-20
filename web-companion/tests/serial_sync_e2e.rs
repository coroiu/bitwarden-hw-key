//! `WS6a` (ai-bitwarden-hw-key-2ox.8): host, no-board proof of the Phase 2
//! sync protocol end to end -- the REAL web-companion `UsbSerialTransport`
//! (`WS4`, `crate::transport::UsbSerialTransport::from_stream`) talking to
//! the REAL `serial_sync_core::SerialSyncReceiver` (the bhk-core-free half
//! of `WS3a`'s `serial-sync`, split out by this same bead) over an in-memory
//! `tokio::io::duplex`.
//!
//! Per Ada's design (2026-08-17): a duplex, not a PTY, because
//! `UsbSerialTransportProvider::connect` gates on USB VID/PID that a PTY
//! doesn't have -- `UsbSerialTransport::from_stream` is the seam `WS3a` added
//! specifically so this harness could skip real port enumeration and the
//! `Ping`/`Pong` handshake while still driving the exact same `push` path a
//! real T-Embed connection would.
//!
//! Both halves are the real, shipped implementations:
//! - Host half: `web_companion::transport::UsbSerialTransport` (WS4),
//!   unmodified -- the exact type `UsbSerialTransportProvider::connect`
//!   returns for a real serial port, just constructed via `from_stream`
//!   over one end of the duplex instead of a real `SerialStream`.
//! - Device half: `serial_sync_core::SerialSyncReceiver` (WS3a/WS6a),
//!   unmodified -- the exact state machine WS3 will wire into the
//!   firmware's USB-Serial/JTAG RX thread, here fed bytes read off the
//!   other end of the duplex by [`spawn_device_simulator`] instead of a
//!   real UART ISR.
//!
//! No stubs, no fakes, no protocol reimplementation on either side.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use device_link::DeviceDescriptor as LinkDeviceDescriptor;
use push_protocol::{Credential, SyncRequest};
use serial_sync_core::{encode_reply, SerialSyncReceiver, DEFAULT_SYNC_TIMEOUT};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;
use uuid::Uuid;
use web_companion::transport::{
    DeviceDescriptor, DeviceKind, DeviceTransport, TransportError, UsbSerialTransport,
};

/// Generous duplex buffer -- comfortably larger than any wire encoding this
/// test produces (a handful of credentials CBOR-encodes to well under 4
/// KiB, see `serial-sync-core`'s own `DEFAULT_MAX_SYNC_BLOB_LEN` doc
/// comment), so `write_all` on either side never blocks waiting for the
/// other to drain mid-message.
const DUPLEX_BUF_LEN: usize = 64 * 1024;

fn descriptor() -> LinkDeviceDescriptor {
    LinkDeviceDescriptor {
        name: "Simulated T-Embed".to_string(),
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

/// Spawns the device-simulator task: owns `device_end` (the other half of
/// the duplex from the `UsbSerialTransport` under test) plus a real
/// `receiver`, looping read -> `receiver.feed(bytes, now)` -> for each
/// `SyncReply` produced, `encode_reply(reply)` written back onto
/// `device_end`. This is a byte-shuttling loop only -- `feed` itself
/// already decides Ping->Pong / full SyncBegin-SyncChunk*-SyncEnd->SyncAck
/// / malformed-or-oversized->SyncNack; the simulator never special-cases
/// any of that.
///
/// Returns the receiver's shared vault handle (cloned out via
/// `vault_ref()` before `receiver` moves into the spawned task) so the
/// caller can assert on what the "device" actually persisted, plus the
/// task's `JoinHandle` (ends cleanly on EOF, i.e. once the test drops its
/// `UsbSerialTransport` and the paired duplex half closes).
fn spawn_device_simulator(
    device_end: DuplexStream,
    mut receiver: SerialSyncReceiver,
) -> (Arc<Mutex<Vec<Credential>>>, JoinHandle<()>) {
    let vault = receiver.vault_ref();
    let handle = tokio::spawn(async move {
        let mut device_end = device_end;
        let mut buf = [0u8; 4096];
        loop {
            let read = match device_end.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            for reply in receiver.feed(&buf[..read], Instant::now()) {
                let wire = encode_reply(&reply);
                if device_end.write_all(&wire).await.is_err() {
                    return;
                }
            }
        }
    });
    (vault, handle)
}

fn host_descriptor() -> DeviceDescriptor {
    DeviceDescriptor {
        id: "sim".to_string(),
        name: "Simulated T-Embed".to_string(),
        kind: DeviceKind::UsbSerial,
    }
}

/// The happy path: a real `SyncRequest` pushed through the real
/// `UsbSerialTransport::push` (WS4's chunking/framing/CRC, unmodified)
/// reaches a real `SerialSyncReceiver` (WS3a/WS6a) on the other end of an
/// in-memory duplex, which verifies and applies it, replies `SyncAck`, and
/// -- separately from the `push` return value -- has actually swapped its
/// shared vault to the pushed credentials.
#[tokio::test]
async fn push_over_duplex_with_real_receiver_updates_the_simulated_vault() {
    let (host_end, device_end) = tokio::io::duplex(DUPLEX_BUF_LEN);
    let receiver = SerialSyncReceiver::new(descriptor());
    let (vault, _simulator) = spawn_device_simulator(device_end, receiver);

    let transport = UsbSerialTransport::from_stream(host_end, host_descriptor());
    let request = sample_request(5);

    let response = transport
        .push(&request)
        .await
        .expect("push should succeed against the real receiver");

    assert_eq!(response.status, "ok");
    assert_eq!(response.synced, 5);

    let synced = vault.lock().unwrap();
    assert_eq!(synced.len(), 5);
    assert_eq!(synced[0].name, request.credentials[0].name);
    assert_eq!(synced[4].username, request.credentials[4].username);
}

/// Negative case: the real receiver, configured with a size cap far
/// smaller than the pushed request's encoded size, rejects the transfer
/// with a real `SyncNack` (`NackCode::TooLarge` on the receiver side, not
/// observable here since `serial-sync-core` keeps that enum private -- only
/// the human-readable message crosses the wire). `UsbSerialTransport::push`
/// (via `read_until`, see `transport.rs`) maps any `SyncNack` frame
/// straight to `TransportError::Protocol`, so this proves a device-side
/// rejection surfaces as a clean protocol error on the host, not a hang or
/// a false success -- and that the vault is left untouched.
#[tokio::test]
async fn push_rejected_by_receiver_size_cap_surfaces_as_protocol_error() {
    let (host_end, device_end) = tokio::io::duplex(DUPLEX_BUF_LEN);
    // 16 bytes is far smaller than any real SyncRequest's CBOR encoding
    // (even zero credentials encodes larger than that), so SyncBegin's
    // declared total_bytes always overruns this cap.
    let receiver = SerialSyncReceiver::with_config(descriptor(), 16, DEFAULT_SYNC_TIMEOUT);
    let (vault, _simulator) = spawn_device_simulator(device_end, receiver);

    let transport = UsbSerialTransport::from_stream(host_end, host_descriptor());
    let request = sample_request(3);

    let result = transport.push(&request).await;

    match result {
        Err(TransportError::Protocol(_)) => {}
        other => panic!("expected TransportError::Protocol from the device's SyncNack, got {other:?}"),
    }
    assert!(
        vault.lock().unwrap().is_empty(),
        "a rejected sync must never touch the simulated device's vault"
    );
}
