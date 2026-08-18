//! Host `KeyboardOutput`: a minimal placeholder for the M2 output-seam
//! bead (`ai-bitwarden-hw-key-gty.1`) — exists only so `HostPlatform`
//! satisfies `bhk_core::platform::Platform`'s new 5th capability and the
//! desktop binary compiles/runs.
//!
//! [`NoopKeyboard`] deliberately does **nothing real**: it logs (at
//! `debug` level, redacted — see [`NoopKeyboard::type_text`]) that a
//! `type_text` request arrived and always reports
//! [`HidLinkState::Connected`], but never actually emits keystrokes
//! anywhere. The real capturing/redacting sink (`GET /api/typed` for
//! headless, a windowed console sink) is bead `ai-bitwarden-hw-key-gty.5`
//! — deliberately out of scope here per the ADR
//! (`.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`): this
//! bead only freezes and wires the seam.
//!
//! Reports `Connected` rather than `Disconnected`/`Unavailable` so this
//! bead's plumbing (the run-loop drain, `Action::Emit` forwarding) is
//! exercisable end-to-end in the emulator without also needing a real
//! link-state seam (bead `ai-bitwarden-hw-key-gty.7`) to unblock it.

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest};

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopKeyboard;

impl NoopKeyboard {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl KeyboardOutput for NoopKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        // `{request:?}` is safe to print: `OutputRequest`/`OutputRequestBody`
        // hand-write `Debug` to redact the carried plaintext (see
        // `bhk_core::platform`'s doc comments) -- this never puts a
        // decrypted credential field in the log. `eprintln!`, not the `log`
        // crate: `emulator` doesn't depend on `log` today (see its
        // `Cargo.toml`) and its other host-only diagnostics already use
        // `println!`/`eprintln!` (see `main.rs`), so this matches existing
        // style rather than adding a new dependency for one debug line.
        eprintln!("NoopKeyboard: discarding {request:?} (real sink lands in ai-bitwarden-hw-key-gty.5)");
        true
    }

    fn link_state(&self) -> HidLinkState {
        HidLinkState::Connected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_text_always_accepts_and_reports_connected() {
        let mut keyboard = NoopKeyboard::new();
        assert!(keyboard.type_text(OutputRequest { body: bhk_core::platform::OutputRequestBody::TypeText("hunter2".to_string()) }));
        assert_eq!(keyboard.link_state(), HidLinkState::Connected);
    }
}
