//! Host-side CLI half of the agent verify-seam over serial (WS5, bead
//! `ai-bitwarden-hw-key-2ox.5`): opens a real T-Embed's USB-Serial-JTAG
//! device path as a plain byte stream and speaks the same
//! `device_link`-framed `Ping`/`InputInject`/`FramebufferRequest`/
//! `FramebufferData` messages the firmware's `remote-verify` cargo feature
//! does, so an agent (or a human) can drive the on-device UI and pull a
//! screenshot without any GUI tooling -- the real-hardware counterpart to
//! `emulator`'s own headless-over-HTTP protocol
//! (`emulator::desktop::http_server`).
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
//! against real hardware (see bead `ai-bitwarden-hw-key-2ox.5`'s VERIFY
//! notes) -- there is no host-only test for them. What IS host-tested is
//! everything this binary is built from: `device-link`'s framing/chunking
//! (its own crate tests) and `emulator::platform::remote_verify_png`'s
//! byte-to-PNG conversion (this crate's tests) -- this binary is just
//! those two pieces wired to a real serial device.
//!
//! # Usage
//!
//! ```text
//! remote_verify_cli <port> ping
//! remote_verify_cli <port> inject <next|prev|activate|back|nextn:N>
//! remote_verify_cli <port> screenshot <output.png>
//! ```

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use device_link::{
    chunk::Reassembler, decoder::Decoder, encode_frame, from_cbor, to_cbor, DeviceDescriptor,
    Frame, FramebufferHeader, MessageType, WireIntent,
};

/// How long `ping`/`inject` wait for a reply before giving up. Real
/// hardware over USB-Serial-JTAG replies within milliseconds; this is
/// generous headroom, not a tuned minimum.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `screenshot` waits for the full (possibly ~100-chunk)
/// `FramebufferData` sequence to arrive. Deliberately longer than
/// `REPLY_TIMEOUT`: comfortably above the firmware's own
/// `CAPTURE_WRITE_DEADLINE` (10s, see `board::remote_verify::capture_handler`),
/// so a slow-but-eventually-successful transfer isn't cut off by the CLI
/// before the device itself gives up.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);

fn usage() -> ! {
    eprintln!(
        "usage:\n  remote_verify_cli <port> ping\n  remote_verify_cli <port> inject <next|prev|activate|back|nextn:N>\n  remote_verify_cli <port> screenshot <output.png>"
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

fn run_screenshot(io: &mut PortIo, out_path: &str) -> ExitCode {
    let request = encode_frame(MessageType::FramebufferRequest, 0, &[])
        .expect("empty FramebufferRequest payload never exceeds MAX_PAYLOAD_LEN");
    if let Err(e) = io.write_frame(&request) {
        eprintln!("write failed: {e}");
        return ExitCode::FAILURE;
    }

    let mut decoder = Decoder::new();
    let mut reassembler = Reassembler::new();
    let mut header: Option<FramebufferHeader> = None;
    let deadline = Instant::now() + SCREENSHOT_TIMEOUT;

    loop {
        let Some(frame) = io.recv_frame_until(&mut decoder, deadline) else {
            eprintln!("timed out waiting for FramebufferData");
            return ExitCode::FAILURE;
        };
        if frame.msg_type == MessageType::Log {
            // Surface the device's own framed log lines live -- lets a
            // human/agent watching this command see capture_handler's
            // progress markers (bead ai-bitwarden-hw-key-2ox.5) if a
            // transfer stalls, instead of only a bare timeout.
            eprintln!("[device] {}", String::from_utf8_lossy(&frame.payload));
            continue;
        }
        if frame.msg_type != MessageType::FramebufferData {
            continue;
        }

        let pixel_bytes = if header.is_some() {
            // Header already captured from the first FramebufferData frame
            // -- every continuation frame is raw pixel bytes only.
            frame.payload.as_slice()
        } else {
            match FramebufferHeader::decode(&frame.payload) {
                Ok((decoded_header, rest)) => {
                    header = Some(decoded_header);
                    rest
                }
                Err(e) => {
                    eprintln!("malformed FramebufferHeader: {e:?}");
                    return ExitCode::FAILURE;
                }
            }
        };
        let more = frame.more();
        reassembler.push(pixel_bytes, more);
        if reassembler.is_done() {
            break;
        }
    }

    let header = header.expect("set on the first FramebufferData frame before is_done() can be true");
    let pixels = reassembler.finish().expect("is_done() was just checked true");

    match emulator::platform::framebuffer_bytes_to_png(header.width, header.height, &pixels) {
        Ok(png) => match std::fs::write(out_path, png) {
            Ok(()) => {
                println!("wrote {out_path} ({}x{})", header.width, header.height);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("failed to write {out_path}: {e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("bad framebuffer payload: {e:?}");
            ExitCode::FAILURE
        }
    }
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
        "screenshot" => {
            let Some(out_path) = args.get(3) else { usage() };
            run_screenshot(&mut io, out_path)
        }
        _ => usage(),
    }
}
