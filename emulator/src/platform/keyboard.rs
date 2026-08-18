//! Host `KeyboardOutput`: the emulator's capturing/redacting sink for the
//! M2 output seam (bead `ai-bitwarden-hw-key-gty.1`) — this bead
//! (`ai-bitwarden-hw-key-gty.5`) replaces the `gty.1` `NoopKeyboard`
//! placeholder (which only discarded requests) with a real sink that
//! actually records what was "typed", making M2 typing observable and
//! assertable in both host run modes:
//!
//! - **Headless**: [`CapturingKeyboard`] records every `type_text` request's
//!   text, in order, into an in-memory buffer. `GET /api/typed` (see
//!   `emulator::desktop::http_server::SyncServer`) exposes that buffer as
//!   JSON — the M2 analog of `GET /api/screenshot` for sync: an exact-bytes
//!   assertion point for a headless e2e test (bead
//!   `ai-bitwarden-hw-key-gty.6`) to check against.
//! - **Windowed**: the same sink also prints a line to the emulator's
//!   console for every `type_text` call, since on real hardware the
//!   keystrokes land in whatever host window has focus, not on the
//!   device's own screen — there is nothing to *show* on the emulated
//!   display for a "type" action, so the console is the faithful
//!   off-device echo. Redacted by default (`TYPED (<n> chars)`); set
//!   `BHK_TYPED_ECHO=literal` to print the actual text for local debugging.
//!
//! Both run modes share the exact same sink (see `HostPlatform`'s single
//! `Keyboard` field) rather than one sink per mode, per the "keep
//! windowed/desktop wiring consistent" guidance in this bead — headless
//! runs also get the redacted console line, harmlessly.
//!
//! # Plaintext lifetime
//!
//! Per the "Plaintext Lifetime" section of
//! `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`: the headless
//! capture buffer is exact-bytes but test-only, in-memory, and reachable
//! only over `127.0.0.1` — the same trust boundary `/api/screenshot` and
//! `/api/status` already sit behind. It is not a general logging sink.

use std::sync::{Arc, Mutex};

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest, OutputRequestBody};

/// Name of the opt-in environment variable that, when set to `literal`,
/// makes [`CapturingKeyboard::type_text`]'s console echo print the actual
/// typed text instead of a redacted character count. Anything else
/// (including unset) keeps the redacted default.
pub const ECHO_ENV_VAR: &str = "BHK_TYPED_ECHO";

fn console_echo_is_literal() -> bool {
    std::env::var(ECHO_ENV_VAR).as_deref() == Ok("literal")
}

/// Records every `type_text` request's text, in order, and echoes a
/// console line for each one (redacted unless `BHK_TYPED_ECHO=literal`).
/// Always reports [`HidLinkState::Connected`] — the emulator has no real
/// pairing/connection state to model, mirroring `gty.1`'s `NoopKeyboard`
/// (see the ADR's rationale for why the emulator sink stays permanently
/// "connected" rather than also seeding `gty.7`'s link-state seam here).
#[derive(Debug, Default)]
pub struct CapturingKeyboard {
    captured: Vec<String>,
}

impl CapturingKeyboard {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The text of every `type_text` request accepted so far, in the order
    /// `type_text` was called. This is the data `GET /api/typed` serializes
    /// as JSON.
    #[must_use]
    pub fn captured(&self) -> &[String] {
        &self.captured
    }
}

impl KeyboardOutput for CapturingKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        let OutputRequestBody::TypeText(text) = request.body;

        if console_echo_is_literal() {
            println!("TYPED: {text}");
        } else {
            println!(
                "TYPED ({} chars) [redacted; set {ECHO_ENV_VAR}=literal to reveal]",
                text.chars().count()
            );
        }

        self.captured.push(text);
        true
    }

    fn link_state(&self) -> HidLinkState {
        HidLinkState::Connected
    }
}

/// A [`CapturingKeyboard`] shared between the render-loop thread and the
/// HTTP server thread (mirrors `SharedHeadlessSurface`'s shape exactly —
/// see `emulator::platform::headless_surface`): the render loop's
/// `KeyboardOutput::type_text` and `GET /api/typed`, served from a
/// different thread, both need to observe the *same* captured buffer.
#[derive(Clone, Default)]
pub struct SharedCapturingKeyboard(Arc<Mutex<CapturingKeyboard>>);

impl SharedCapturingKeyboard {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Hands out a second owner of the same underlying `CapturingKeyboard`
    /// — e.g. for `SyncServer::set_typed_keyboard` to read whatever text
    /// this sink's `type_text` most recently captured, from a different
    /// thread.
    #[must_use]
    pub fn handle(&self) -> Arc<Mutex<CapturingKeyboard>> {
        Arc::clone(&self.0)
    }
}

impl KeyboardOutput for SharedCapturingKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        self.0.lock().unwrap().type_text(request)
    }

    fn link_state(&self) -> HidLinkState {
        self.0.lock().unwrap().link_state()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_text_always_accepts_and_reports_connected() {
        let mut keyboard = CapturingKeyboard::new();
        assert!(keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("hunter2".to_string()) }));
        assert_eq!(keyboard.link_state(), HidLinkState::Connected);
    }

    #[test]
    fn captured_records_text_in_call_order() {
        let mut keyboard = CapturingKeyboard::new();
        keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("first".to_string()) });
        keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("second".to_string()) });
        assert_eq!(keyboard.captured(), &["first".to_string(), "second".to_string()]);
    }

    #[test]
    fn a_handle_observes_text_captured_through_the_shared_sink() {
        // The sharing guarantee headless mode depends on: the render loop
        // owns a `SharedCapturingKeyboard` and calls `type_text` on it,
        // while the HTTP server thread only ever holds a `handle()` — it
        // must see exactly what the loop captured, with no separate copy
        // to fall out of sync. Mirrors `headless_surface`'s equivalent
        // test for `SharedHeadlessSurface`.
        let mut keyboard = SharedCapturingKeyboard::new();
        let handle = keyboard.handle();

        assert!(handle.lock().unwrap().captured().is_empty());

        keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("hunter2".to_string()) });

        assert_eq!(handle.lock().unwrap().captured(), &["hunter2".to_string()]);
    }

    #[test]
    fn cloning_a_shared_keyboard_shares_the_same_underlying_buffer() {
        let mut keyboard = SharedCapturingKeyboard::new();
        let clone = keyboard.clone();

        keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("shared".to_string()) });

        assert_eq!(clone.handle().lock().unwrap().captured(), &["shared".to_string()]);
    }
}
