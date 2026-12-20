//! Agent verify-seam over serial (WS5, bead `ai-bitwarden-hw-key-2ox.5`),
//! gated entirely behind the off-by-default `remote-verify` cargo feature
//! (mirrors `demo-seed`'s "hardware-test aid, never part of `default`"
//! posture -- see `Cargo.toml`'s feature doc comment). Lets an agent drive
//! the real T-Embed's UI (`InputInject`) over the same USB-Serial-JTAG
//! link `WS3b`'s vault sync already uses, exactly like the emulator's
//! headless-over-HTTP protocol drives the desktop build (see
//! `emulator::platform::input::HttpInput`, the template
//! [`CompositeInput`] mirrors).
//!
//! **Vault:** the host can press buttons here, so the feature turns on
//! `fido-test-approve`: the stored vault is never read or written, and a
//! pushed vault is lost at the next reset.
//!
//! **Injection** (active): [`CompositeInput`] wraps the real
//! `RotaryEncoderInput` and drains a shared `VecDeque<NavIntent>` that
//! [`inject_handler`] (called from the RX thread on a decoded
//! `InputInject` frame) pushes onto after mapping the wire `WireIntent`
//! via [`wire_intent_to_nav`].
//!
//! **Capture (DEFERRED, bead `ai-bitwarden-hw-key-zmu`):** an earlier
//! revision of this module also captured the framebuffer
//! ([`CapturingSurface`]/[`capture_handler`], reading it back out on a
//! `FramebufferRequest`). On real T-Embed CC1101 hardware this reboot-
//! looped the device: the fix for the first hang (a `BLOCK`-timeout write
//! held across the shared link lock -- see [`capture_handler`]'s doc
//! comment for the full mechanism) traded an indefinite freeze for a
//! task-watchdog reboot loop, and a follow-up attempt at that fix was
//! never confirmed working before the whole feature was descoped. The
//! RX thread (`main.rs`'s `serial_sync_rx_loop`) no longer calls
//! [`capture_handler`] at all -- a `FramebufferRequest` is now a
//! deliberate no-op (logged and ignored), so it can never crash or
//! reboot-loop the device. [`CapturingSurface`]/[`capture_handler`] are
//! left in place (`#[allow(dead_code)]`) as a starting point for bead
//! `zmu`'s follow-up, not deleted outright -- the injection seam and the
//! write/logger safety fixes below (which fix a real, independent,
//! pre-existing WS2/WS3b bug) are this bead's actual deliverable.
//!
//! `WireIntent <-> NavIntent` mapping lives here, in `firmware`, and
//! nowhere else: Rust's orphan rule forbids `impl From<WireIntent> for
//! NavIntent` in either `device-link` or `bhk-core` (neither crate owns
//! both types), and `firmware` is the one crate that depends on both --
//! the same wire/domain split `push_protocol::Credential <->
//! bhk_core::VaultItem` already establishes (see
//! `emulator::credentials`'s `From<Credential> for VaultItem`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bhk_core::platform::{Rectangle, DisplayPower, DisplaySurface, FrameBuffer565};
use bhk_core::{platform::InputSource, NavIntent};
use device_link::{encode_chunks, from_cbor, FramebufferHeader, MessageType, PixelFormat, WireIntent};
use esp_idf_hal::delay::TickType;

use super::board_config::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
use super::framed_log::SharedUsbLink;
use super::rotary_input::RotaryEncoderInput;

/// Maps the wire representation of a synthetic nav event to the app
/// core's own [`NavIntent`]. `WireIntent` has variant-for-variant parity
/// with `NavIntent` by construction (see `device_link::message::WireIntent`'s
/// doc comment), so this is a straight one-to-one mapping, not a lossy or
/// heuristic one.
#[must_use]
pub fn wire_intent_to_nav(intent: WireIntent) -> NavIntent {
    match intent {
        WireIntent::Next => NavIntent::Next,
        WireIntent::Prev => NavIntent::Prev,
        WireIntent::NextN(n) => NavIntent::NextN(n),
        WireIntent::Activate => NavIntent::Activate,
        WireIntent::Back => NavIntent::Back,
    }
}

/// `InputSource` merging the real rotary encoder with a shared queue of
/// agent-injected `NavIntent`s. `poll()` drains the encoder first, then
/// the injected queue -- mirrors `emulator::platform::input::HttpInput`,
/// just merged with a real hardware source instead of being the only
/// source. Deliberately a standalone composite type wrapping
/// `RotaryEncoderInput`, not a drain bolted onto `RotaryEncoderInput`
/// itself: `RotaryEncoderInput` has no business knowing about the
/// verify-seam at all.
pub struct CompositeInput {
    encoder: RotaryEncoderInput,
    injected: Arc<Mutex<VecDeque<NavIntent>>>,
}

impl CompositeInput {
    #[must_use]
    pub fn new(encoder: RotaryEncoderInput, injected: Arc<Mutex<VecDeque<NavIntent>>>) -> Self {
        Self { encoder, injected }
    }
}

impl InputSource for CompositeInput {
    fn poll(&mut self) -> Vec<NavIntent> {
        let mut intents = self.encoder.poll();
        intents.extend(self.injected.lock().unwrap().drain(..));
        intents
    }

    fn button_held(&self) -> bool {
        self.encoder.button_held()
    }

    fn take_extra_key(&mut self) -> bool {
        self.encoder.take_extra_key()
    }
}

/// `DisplaySurface` decorator retaining a copy of the last flushed frame,
/// already converted to the panel's big-endian Rgb565 wire order via
/// [`FrameBuffer565::write_be_bytes`] -- exactly the bytes a
/// `FramebufferData` sequence's payload needs, with no second conversion
/// at capture time. `last_frame` must be pre-sized by the caller to
/// `width * height * 2` bytes (see `write_be_bytes`'s panic-on-mismatch
/// contract) before the first `flush`.
///
/// **DEFERRED (bead `ai-bitwarden-hw-key-zmu`), not currently constructed
/// anywhere** -- see this module's doc comment. `BoardPlatform`'s
/// `remote-verify` display type is plain `St7789Surface` again, matching
/// `default`; nothing wraps it in this decorator right now.
#[allow(dead_code)]
pub struct CapturingSurface<S: DisplaySurface> {
    inner: S,
    last_frame: Arc<Mutex<Vec<u8>>>,
}

#[allow(dead_code)]
impl<S: DisplaySurface> CapturingSurface<S> {
    #[must_use]
    pub fn new(inner: S, last_frame: Arc<Mutex<Vec<u8>>>) -> Self {
        Self { inner, last_frame }
    }
}

impl<S: DisplaySurface> DisplaySurface for CapturingSurface<S> {
    type Error = S::Error;

    fn flush(&mut self, framebuffer: &FrameBuffer565) -> Result<(), Self::Error> {
        self.inner.flush(framebuffer)?;
        let mut last = self.last_frame.lock().unwrap();
        framebuffer.write_be_bytes(&mut last);
        Ok(())
    }

    fn flush_region(&mut self, framebuffer: &FrameBuffer565, region: Rectangle) -> Result<(), Self::Error> {
        self.inner.flush_region(framebuffer, region)?;
        let mut last = self.last_frame.lock().unwrap();
        framebuffer.write_be_bytes(&mut last);
        Ok(())
    }

    fn set_power(&mut self, power: DisplayPower) -> Result<(), Self::Error> {
        self.inner.set_power(power)
    }
}

/// `MessageType::InputInject` handler: decodes the frame payload as a
/// CBOR [`WireIntent`], maps it to [`NavIntent`] via
/// [`wire_intent_to_nav`], and pushes it onto the shared queue
/// [`CompositeInput`] drains on its next `poll()`. Malformed payloads are
/// logged and dropped -- this is best-effort agent tooling, not a
/// protocol the sync state machine's Nack/Ack contract applies to.
pub fn inject_handler(payload: &[u8], injected: &Arc<Mutex<VecDeque<NavIntent>>>) {
    match from_cbor::<WireIntent>(payload) {
        Ok(wire_intent) => {
            let nav_intent = wire_intent_to_nav(wire_intent);
            log::info!("remote-verify: injecting {nav_intent:?}");
            injected.lock().unwrap().push_back(nav_intent);
        }
        Err(e) => {
            log::error!("remote-verify: malformed InputInject payload: {e:?}");
        }
    }
}

/// Chunk size for a `FramebufferData` sequence's frames. Deliberately far
/// smaller than `device_link::MAX_PAYLOAD_LEN` (8 KiB): the underlying
/// `UsbSerialJtagLink`'s TX ring buffer is a couple KB at most (see
/// `board::usb_serial_link::TX_BUFFER_SIZE`), and a small chunk size
/// paired with the lock-releasing, bounded-timeout write loop below --
/// rather than one giant `BLOCK`-timeout write per chunk -- is what
/// actually fixes the on-hardware hang this bead found. See
/// `UsbSerialJtagLink::write_timeout`'s doc comment for the full story.
const CAPTURE_CHUNK_LEN: usize = 1024;

/// How long a single `write_timeout` attempt waits for TX ring-buffer
/// space before this function releases the `SharedUsbLink` lock and
/// retries. Short enough that the framed logger (a different thread,
/// wanting the same lock) is never starved for more than this long at a
/// time.
const WRITE_ATTEMPT_TIMEOUT_MS: u64 = 50;

/// Overall deadline for writing one complete `FramebufferData` sequence.
/// Each individual write attempt is bounded by [`WRITE_ATTEMPT_TIMEOUT_MS`]
/// (so no single attempt can stall forever); this instead bounds the
/// total number of retries, so a host that vanishes mid-transfer doesn't
/// tie up the RX thread indefinitely either. Matches
/// `remote_verify_cli`'s own `REPLY_TIMEOUT`.
const CAPTURE_WRITE_DEADLINE: Duration = Duration::from_secs(10);

/// `MessageType::FramebufferRequest` handler: reads the last flushed
/// frame out of `last_frame`, frames it as a `FramebufferData` sequence
/// (a 5-byte [`FramebufferHeader`] followed by raw pixel bytes, chunked
/// via [`device_link::chunk::encode_chunks`] exactly like a `SyncChunk`
/// sequence), and writes it to `link`.
///
/// Locks `last_frame` only long enough to clone it out. `link` is locked
/// only around each bounded `write_timeout` attempt -- NEVER across a
/// write that could stall indefinitely.
///
/// **Replaces an earlier version** that chunked at `MAX_PAYLOAD_LEN` (8
/// KiB) and did one `BLOCK`-timeout `write` per chunk while holding the
/// link lock. On a real T-Embed CC1101 this froze the whole device: the
/// TX ring buffer is far smaller than one 8 KiB chunk, so the write
/// stalled waiting for the host to drain it, and holding the link lock
/// for that entire stall blocked every other user of the same link too
/// (the framed logger, any concurrent sync reply) -- indistinguishable
/// from a full hang. Confirmed via `UsbSerialJtagLink::write`'s
/// `esp_idf_hal::delay::BLOCK` timeout and the default `tx_buffer_size`
/// of 256 bytes (bead ai-bitwarden-hw-key-2ox.5).
///
/// Progress is logged sparingly (start, after the clone, after chunking,
/// every 32nd chunk, and completion/failure) via the framed logger --
/// itself fixed in this same bead to use a bounded write, so these calls
/// can't reintroduce the exact hang this function is fixing.
///
/// **DEFERRED (bead `ai-bitwarden-hw-key-zmu`), not currently called
/// anywhere.** Even with the write-path fix described above, a
/// second on-hardware attempt showed the RX thread's `capture_handler`
/// invocation being followed by a device reboot loop (not the original
/// hang) before going fully unresponsive again -- never confirmed fixed.
/// `main.rs`'s RX thread now handles `MessageType::FramebufferRequest`
/// as a logged no-op instead of calling this function, so a
/// `FramebufferRequest` can never crash or reboot-loop the device. Left
/// in place, not deleted, as a starting point for bead `zmu`'s follow-up
/// -- whoever picks that up should assume the write-path fix here is
/// unproven and re-verify it on hardware before re-wiring the RX loop.
#[allow(dead_code)]
pub fn capture_handler(last_frame: &Arc<Mutex<Vec<u8>>>, link: &SharedUsbLink) {
    log::info!("remote-verify: capture_handler start");

    let pixels = last_frame.lock().unwrap().clone();
    log::info!("remote-verify: cloned {} last_frame byte(s)", pixels.len());

    let header = FramebufferHeader { width: DISPLAY_WIDTH, height: DISPLAY_HEIGHT, format: PixelFormat::Rgb565 };
    let mut blob = header.encode().to_vec();
    blob.extend_from_slice(&pixels);
    log::info!("remote-verify: built {}-byte capture blob", blob.len());

    let Ok(chunks) = encode_chunks(MessageType::FramebufferData, &blob, CAPTURE_CHUNK_LEN) else {
        log::error!("remote-verify: framebuffer capture blob too large to chunk");
        return;
    };
    let chunk_count = chunks.len();
    log::info!("remote-verify: encoded into {chunk_count} chunk(s) of <= {CAPTURE_CHUNK_LEN} bytes");

    let deadline = Instant::now() + CAPTURE_WRITE_DEADLINE;
    for (index, chunk_frame) in chunks.into_iter().enumerate() {
        if index % 32 == 0 || index + 1 == chunk_count {
            log::info!("remote-verify: writing chunk {}/{chunk_count}", index + 1);
        }

        let mut offset = 0;
        while offset < chunk_frame.len() {
            if Instant::now() >= deadline {
                log::error!(
                    "remote-verify: framebuffer capture timed out (chunk {}/{chunk_count}, {offset}/{} byte(s) of it sent)",
                    index + 1,
                    chunk_frame.len()
                );
                return;
            }

            let write_result = {
                let mut guard = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.write_timeout(&chunk_frame[offset..], TickType::new_millis(WRITE_ATTEMPT_TIMEOUT_MS).ticks())
            };
            match write_result {
                // `n == 0` (no space freed within the attempt timeout) must
                // still yield before retrying: if `write_timeout` ever
                // returns quickly rather than genuinely waiting the full
                // timeout (its exact internal wait behavior on a full ring
                // buffer isn't something this code can assume without
                // hardware confirmation), skipping this sleep would busy-spin
                // re-locking `link` as fast as the CPU allows -- starving
                // whatever else needs this thread/core and a plausible
                // contributor to the task-watchdog-reboot loop this bead
                // observed on real hardware after this fix's first attempt.
                Ok(0) => std::thread::sleep(Duration::from_millis(WRITE_ATTEMPT_TIMEOUT_MS)),
                Ok(n) => offset += n,
                Err(e) => {
                    log::error!("remote-verify: framebuffer chunk write failed: {e:?}");
                    return;
                }
            }
        }
    }

    log::info!("remote-verify: capture complete ({chunk_count} chunk(s) sent)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_intent_to_nav_maps_every_variant() {
        assert_eq!(wire_intent_to_nav(WireIntent::Next), NavIntent::Next);
        assert_eq!(wire_intent_to_nav(WireIntent::Prev), NavIntent::Prev);
        assert_eq!(wire_intent_to_nav(WireIntent::NextN(7)), NavIntent::NextN(7));
        assert_eq!(wire_intent_to_nav(WireIntent::Activate), NavIntent::Activate);
        assert_eq!(wire_intent_to_nav(WireIntent::Back), NavIntent::Back);
    }

    #[test]
    fn inject_handler_decodes_and_queues_a_valid_payload() {
        let injected = Arc::new(Mutex::new(VecDeque::new()));
        let payload = device_link::to_cbor(&WireIntent::Activate).unwrap();

        inject_handler(&payload, &injected);

        assert_eq!(injected.lock().unwrap().pop_front(), Some(NavIntent::Activate));
    }

    #[test]
    fn inject_handler_drops_malformed_payloads_without_queuing_anything() {
        let injected = Arc::new(Mutex::new(VecDeque::new()));

        inject_handler(&[0xFF, 0xFF, 0xFF], &injected);

        assert!(injected.lock().unwrap().is_empty());
    }
}
