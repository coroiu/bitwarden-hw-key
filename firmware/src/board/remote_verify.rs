//! Agent verify-seam over serial (WS5, bead `ai-bitwarden-hw-key-2ox.5`),
//! gated entirely behind the off-by-default `remote-verify` cargo feature
//! (mirrors `demo-seed`'s "hardware-test aid, never part of `default`"
//! posture -- see `Cargo.toml`'s feature doc comment). Lets an agent drive
//! the real T-Embed's UI (`InputInject`) and capture its framebuffer
//! (`FramebufferRequest`) over the same USB-Serial-JTAG link `WS3b`'s vault
//! sync already uses, exactly like the emulator's headless-over-HTTP
//! protocol drives/observes the desktop build (see
//! `emulator::platform::input::HttpInput` and
//! `emulator::platform::headless_surface::SharedHeadlessSurface`, the
//! templates this module's two seams mirror).
//!
//! Two seams:
//! - **Injection**: [`CompositeInput`] wraps the real `RotaryEncoderInput`
//!   and drains a shared `VecDeque<NavIntent>` that [`inject_handler`]
//!   (called from the RX thread on a decoded `InputInject` frame) pushes
//!   onto after mapping the wire `WireIntent` via [`wire_intent_to_nav`].
//! - **Capture**: [`CapturingSurface`] decorates any `DisplaySurface`,
//!   retaining a copy of the last flushed frame (already in the wire's
//!   big-endian Rgb565 byte order, via `FrameBuffer565::write_be_bytes`)
//!   for [`capture_handler`] (called from the RX thread on a decoded
//!   `FramebufferRequest` frame) to read out and frame as a
//!   `FramebufferData` sequence.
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

use bhk_core::platform::{DisplayPower, DisplaySurface, FrameBuffer565};
use bhk_core::{platform::InputSource, NavIntent};
use device_link::{encode_chunks, from_cbor, FramebufferHeader, MessageType, PixelFormat, WireIntent};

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
}

/// `DisplaySurface` decorator retaining a copy of the last flushed frame,
/// already converted to the panel's big-endian Rgb565 wire order via
/// [`FrameBuffer565::write_be_bytes`] -- exactly the bytes a
/// `FramebufferData` sequence's payload needs, with no second conversion
/// at capture time. `last_frame` must be pre-sized by the caller to
/// `width * height * 2` bytes (see `write_be_bytes`'s panic-on-mismatch
/// contract) before the first `flush`.
pub struct CapturingSurface<S: DisplaySurface> {
    inner: S,
    last_frame: Arc<Mutex<Vec<u8>>>,
}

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

/// `MessageType::FramebufferRequest` handler: reads the last flushed
/// frame out of `last_frame`, frames it as a `FramebufferData` sequence
/// (a 5-byte [`FramebufferHeader`] followed by raw pixel bytes, chunked
/// via [`device_link::chunk::encode_chunks`] exactly like a `SyncChunk`
/// sequence), and writes it straight to `link`.
///
/// Locks `last_frame` only long enough to clone it out, and `link` only
/// around each individual chunk write -- never holds either lock across
/// the whole (potentially several-chunk) write sequence, so a slow SPI
/// write or a concurrently-running `feed`/`tick` call is never blocked on
/// this.
pub fn capture_handler(last_frame: &Arc<Mutex<Vec<u8>>>, link: &SharedUsbLink) {
    let pixels = last_frame.lock().unwrap().clone();

    let header = FramebufferHeader { width: DISPLAY_WIDTH, height: DISPLAY_HEIGHT, format: PixelFormat::Rgb565 };
    let mut blob = header.encode().to_vec();
    blob.extend_from_slice(&pixels);

    let Ok(chunks) = encode_chunks(MessageType::FramebufferData, &blob, device_link::MAX_PAYLOAD_LEN) else {
        log::error!("remote-verify: framebuffer capture blob too large to chunk");
        return;
    };

    for chunk_frame in chunks {
        let write_result = {
            let mut guard = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.write(&chunk_frame)
        };
        if let Err(e) = write_result {
            log::error!("remote-verify: framebuffer chunk write failed: {e:?}");
            return;
        }
    }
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
