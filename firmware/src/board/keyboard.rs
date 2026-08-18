//! [`bhk_core::platform::KeyboardOutput`] for the T-Embed — a placeholder
//! only. BLE HID typing is not implemented on real hardware yet (bead
//! `ai-bitwarden-hw-key-gty.9`, blocked on this one); this adapter exists
//! solely so `BoardPlatform` satisfies `Platform`'s 5th capability and the
//! firmware binary keeps compiling/linking in the meantime.
//!
//! Mirrors `emulator::platform::keyboard::NoopKeyboard`'s shape (discard +
//! log, never panic), but reports [`HidLinkState::Unavailable`] rather
//! than `Connected`: on real hardware there genuinely is no keyboard-
//! output link yet, so claiming otherwise would be dishonest and could
//! mislead a future link-status UI (bead `ai-bitwarden-hw-key-gty.7`) into
//! showing a device as ready to type when it cannot.

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest};

/// Discards every `type_text` request and reports
/// [`HidLinkState::Unavailable`]. Replaced by a real BLE HID actuator in
/// bead `ai-bitwarden-hw-key-gty.9`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableKeyboard;

impl UnavailableKeyboard {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl KeyboardOutput for UnavailableKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        // `{request:?}` is safe to log: `OutputRequest`/`OutputRequestBody`
        // hand-write `Debug` to redact the carried plaintext (see
        // `bhk_core::platform`'s doc comments) -- this never puts a
        // decrypted credential field in the log.
        log::warn!("UnavailableKeyboard: discarding {request:?} (BLE HID not yet implemented, see ai-bitwarden-hw-key-gty.9)");
        false
    }

    fn link_state(&self) -> HidLinkState {
        HidLinkState::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_text_always_rejects_and_reports_unavailable() {
        let mut keyboard = UnavailableKeyboard::new();
        assert!(!keyboard.type_text(OutputRequest { body: bhk_core::platform::OutputRequestBody::TypeText("hunter2".to_string()) }));
        assert_eq!(keyboard.link_state(), HidLinkState::Unavailable);
    }
}
