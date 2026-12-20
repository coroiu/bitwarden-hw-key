//! Host-side CLI half of the agent verify-seam over serial (WS5, bead
//! `ai-bitwarden-hw-key-2ox.5`): opens a real T-Embed's USB-Serial-JTAG
//! device path as a plain byte stream and speaks the same
//! `device_link`-framed `Ping`/`InputInject` messages the firmware's
//! `remote-verify` cargo feature does, so an agent (or a human) can drive
//! the on-device UI without any GUI tooling.
//!
//! # Why a plain file, not a dedicated serial-port crate
//!
//! Opened via `OpenOptions::read(true).write(true)`, not through a
//! dedicated serial crate: a USB-CDC (USB-Serial-JTAG) device node behaves
//! like any other byte-stream character device for a virtual serial port
//! where baud rate is meaningless -- there is no line-discipline/termios
//! configuration this tool depends on. Avoiding a new external dependency
//! keeps this to plain `std`.
//!
//! # Hardware-only; not host-tested here
//!
//! This binary's own `open`/`read`/`write` calls are only ever exercised
//! against real hardware -- there is no host-only test for them. What IS
//! host-tested is everything this binary is built from: `device-link`'s
//! framing (its own crate tests).
//!
//! # Screenshot capture: DEFERRED (bead `ai-bitwarden-hw-key-zmu`)
//!
//! An earlier revision of this tool also had a `screenshot` subcommand,
//! sending `FramebufferRequest` and reassembling the `FramebufferData`
//! reply into a PNG (via `emulator::platform::remote_verify_png`, still
//! present and still tested -- only this CLI's use of it was removed).
//! The on-device handler for that request reboot-looped a real T-Embed
//! CC1101 and was descoped (see `board::remote_verify`'s module doc);
//! this CLI's firmware counterpart now answers `FramebufferRequest` with
//! nothing at all (a safe no-op), so a `screenshot` subcommand would just
//! time out. [`run_screenshot`] is kept as a clear stub rather than
//! removed, both to document this and as a starting point for bead
//! `zmu`'s follow-up.
//!
//! # Usage
//!
//! ```text
//! remote_verify_cli <port> ping
//! remote_verify_cli <port> inject <next|prev|activate|back|nextn:N>
//! remote_verify_cli <port> sync-smoke-test
//! ```
//!
//! `sync-smoke-test` drives a real `SyncBegin`/`SyncChunk`/`SyncEnd`
//! sequence for one throwaway credential and prints the `SyncAck`/
//! `SyncNack` reply -- a minimal real-hardware regression check for the
//! sync path (WS2/WS3b), independent of the agent verify-seam this
//! binary otherwise exercises. Added for bead `ai-bitwarden-hw-key-2ox.5`'s
//! hardware smoke test after the framed-logger safety fix, reusing the
//! same `device_link`/`push_protocol` wire types
//! `serial_sync_core::receiver`'s own tests build from.

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use device_link::{
    chunk::encode_chunks, crc32, decoder::Decoder, encode_frame, from_cbor, to_cbor, DeviceDescriptor, Frame,
    MessageType, SyncBegin, SyncEnd, SyncNack, WireIntent,
};
use push_protocol::{Credential, SyncRequest, SyncResponse};

/// How long `ping`/`inject`/`sync-smoke-test` wait for a reply before
/// giving up. Real hardware over USB-Serial-JTAG replies within
/// milliseconds; this is generous headroom, not a tuned minimum.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

fn usage() -> ! {
    eprintln!(
        "usage:\n  remote_verify_cli <port> ping\n  remote_verify_cli <port> inject <next|prev|activate|back|nextn:N>\n  remote_verify_cli <port> sync-smoke-test\n  remote_verify_cli <port> framebuffer-request-safety-check\n\nNote: screenshot capture is deferred, see bead ai-bitwarden-hw-key-zmu."
    );
    std::process::exit(2);
}

fn parse_intent(arg: &str) -> WireIntent {
    let lower = arg.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix("nextn:") {
        let Ok(n) = n.parse::<u16>() else { usage() };
        return WireIntent::NextN(n);
    }
    match lower.as_str() {
        "next" => WireIntent::Next,
        "prev" => WireIntent::Prev,
        "activate" => WireIntent::Activate,
        "back" => WireIntent::Back,
        _ => usage(),
    }
}

/// A serial port opened for both writing (directly) and reading (via a
/// background thread forwarding bytes into `rx`, since `std::fs::File`
/// has no portable read-with-timeout). `write_handle` and the reader
/// thread's handle are two independent `File`s over the same open file
/// description (`try_clone`), matching how two ends of a duplex byte
/// stream are meant to be used concurrently.
struct PortIo {
    write_handle: File,
    rx: Receiver<u8>,
}

impl PortIo {
    fn open(path: &str) -> std::io::Result<Self> {
        let write_handle = OpenOptions::new().read(true).write(true).open(path)?;
        let mut read_handle = write_handle.try_clone()?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match read_handle.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        for &byte in &buf[..n] {
                            if tx.send(byte).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });
        Ok(Self { write_handle, rx })
    }

    fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.write_handle.write_all(frame)
    }

    /// Feeds bytes from the background reader into `decoder` until it
    /// yields a decoded frame or `deadline` passes. Decode errors
    /// (framing-layer noise the decoder already resyncs past on its own)
    /// are silently skipped, matching every other `Decoder` consumer in
    /// this codebase.
    fn recv_frame_until(&self, decoder: &mut Decoder, deadline: Instant) -> Option<Frame> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let byte = self.rx.recv_timeout(remaining).ok()?;
            decoder.feed(&[byte]);
            if let Some(Ok(frame)) = decoder.poll() {
                return Some(frame);
            }
        }
    }
}

fn run_ping(io: &mut PortIo) -> ExitCode {
    let frame = encode_frame(MessageType::Ping, 0, &[]).expect("empty Ping payload never exceeds MAX_PAYLOAD_LEN");
    if let Err(e) = io.write_frame(&frame) {
        eprintln!("write failed: {e}");
        return ExitCode::FAILURE;
    }

    let mut decoder = Decoder::new();
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let Some(frame) = io.recv_frame_until(&mut decoder, deadline) else {
            eprintln!("timed out waiting for Pong");
            return ExitCode::FAILURE;
        };
        if frame.msg_type != MessageType::Pong {
            // Interleaved Log/SyncAck/etc. frames on the same wire -- keep
            // waiting for the reply we actually asked for.
            continue;
        }
        return match from_cbor::<DeviceDescriptor>(&frame.payload) {
            Ok(d) => {
                println!("Pong: {} fw={} panel={}x{}", d.name, d.fw_version, d.panel_w, d.panel_h);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("malformed Pong payload: {e}");
                ExitCode::FAILURE
            }
        };
    }
}

fn run_inject(io: &mut PortIo, intent: WireIntent) -> ExitCode {
    let payload = to_cbor(&intent).expect("WireIntent is always CBOR-encodable");
    let frame = encode_frame(MessageType::InputInject, 0, &payload)
        .expect("a WireIntent's CBOR encoding never exceeds MAX_PAYLOAD_LEN");
    match io.write_frame(&frame) {
        Ok(()) => {
            println!("injected {intent:?}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("write failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Drives one real `SyncBegin` -> `SyncChunk*` -> `SyncEnd` sequence for a
/// single throwaway credential and reports the `SyncAck`/`SyncNack`
/// reply -- a minimal regression check that the WS2/WS3b sync path still
/// works on real hardware, independent of the agent verify-seam. Mirrors
/// `serial_sync_core::receiver`'s own test helper (`encode_sync_wire`),
/// just writing to a real port instead of an in-memory `Decoder`.
fn run_sync_smoke_test(io: &mut PortIo) -> ExitCode {
    let request = SyncRequest {
        credentials: vec![Credential {
            id: uuid::Uuid::new_v4(),
            name: "WS5 smoke test".to_string(),
            username: "smoke-test@example.com".to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }],
    };
    let blob = to_cbor(&request).expect("SyncRequest is always CBOR-encodable");

    // A 1-credential blob is nowhere near u32::MAX.
    #[allow(clippy::cast_possible_truncation)]
    let begin = SyncBegin { total_bytes: blob.len() as u32, item_count: 1 };
    let begin_frame =
        encode_frame(MessageType::SyncBegin, 0, &to_cbor(&begin).unwrap()).expect("SyncBegin payload is tiny");
    if let Err(e) = io.write_frame(&begin_frame) {
        eprintln!("write failed (SyncBegin): {e}");
        return ExitCode::FAILURE;
    }

    let chunk_frames = match encode_chunks(MessageType::SyncChunk, &blob, 1024) {
        Ok(frames) => frames,
        Err(e) => {
            eprintln!("failed to chunk sync blob: {e:?}");
            return ExitCode::FAILURE;
        }
    };
    for frame in chunk_frames {
        if let Err(e) = io.write_frame(&frame) {
            eprintln!("write failed (SyncChunk): {e}");
            return ExitCode::FAILURE;
        }
    }

    let end = SyncEnd { crc32_of_whole_blob: crc32(&blob) };
    let end_frame = encode_frame(MessageType::SyncEnd, 0, &to_cbor(&end).unwrap()).expect("SyncEnd payload is tiny");
    if let Err(e) = io.write_frame(&end_frame) {
        eprintln!("write failed (SyncEnd): {e}");
        return ExitCode::FAILURE;
    }

    let mut decoder = Decoder::new();
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let Some(frame) = io.recv_frame_until(&mut decoder, deadline) else {
            eprintln!("timed out waiting for SyncAck/SyncNack");
            return ExitCode::FAILURE;
        };
        match frame.msg_type {
            MessageType::SyncAck => {
                return match from_cbor::<SyncResponse>(&frame.payload) {
                    Ok(resp) => {
                        println!("SyncAck: status={} synced={} total_bytes={}", resp.status, resp.synced, resp.total_bytes);
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("malformed SyncAck payload: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            MessageType::SyncNack => {
                let nack = from_cbor::<SyncNack>(&frame.payload);
                eprintln!("SyncNack received: {nack:?}");
                return ExitCode::FAILURE;
            }
            _ => {}
        }
    }
}

/// Stub -- screenshot capture is DEFERRED, see this file's module doc and
/// bead `ai-bitwarden-hw-key-zmu`. The firmware side no longer replies to
/// `FramebufferRequest` at all (a deliberate no-op, see
/// `board::remote_verify`'s module doc), so sending one here would just
/// time out; this returns immediately instead of doing that pointlessly.
fn run_screenshot(_io: &mut PortIo, _out_path: &str) -> ExitCode {
    eprintln!(
        "screenshot capture is deferred (bead ai-bitwarden-hw-key-zmu): the firmware's FramebufferRequest handler was reboot-looping real hardware and was disabled. Use the emulator's headless HTTP screenshot endpoint (GET /api/screenshot) for now."
    );
    ExitCode::FAILURE
}

/// Sends a raw `FramebufferRequest` (expecting no reply -- see
/// `board::remote_verify`'s module doc: it's now a logged no-op) and then
/// immediately reuses [`run_ping`] on the same connection to confirm the
/// device is still alive and answering afterward. A dedicated regression
/// check for the exact failure this bead found on real hardware (a
/// `FramebufferRequest` reboot-looping the device) -- distinct from
/// `screenshot`, which no longer talks to the device at all.
fn run_framebuffer_request_safety_check(io: &mut PortIo) -> ExitCode {
    let request = encode_frame(MessageType::FramebufferRequest, 0, &[])
        .expect("empty FramebufferRequest payload never exceeds MAX_PAYLOAD_LEN");
    if let Err(e) = io.write_frame(&request) {
        eprintln!("write failed: {e}");
        return ExitCode::FAILURE;
    }
    println!("FramebufferRequest sent (no reply expected); confirming the device is still alive via Ping...");
    run_ping(io)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        usage();
    }
    let port = &args[1];
    let command = args[2].as_str();

    let mut io = match PortIo::open(port) {
        Ok(io) => io,
        Err(e) => {
            eprintln!("failed to open {port}: {e}");
            return ExitCode::FAILURE;
        }
    };

    match command {
        "ping" => run_ping(&mut io),
        "inject" => {
            let Some(intent_arg) = args.get(3) else { usage() };
            run_inject(&mut io, parse_intent(intent_arg))
        }
        "sync-smoke-test" => run_sync_smoke_test(&mut io),
        "framebuffer-request-safety-check" => run_framebuffer_request_safety_check(&mut io),
        "screenshot" => {
            let Some(out_path) = args.get(3) else { usage() };
            run_screenshot(&mut io, out_path)
        }
        _ => usage(),
    }
}
