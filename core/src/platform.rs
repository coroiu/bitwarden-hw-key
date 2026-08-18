//! Platform capability bundle: the four traits the app core is injected
//! with (`DisplaySurface`, `InputSource`, `Clock`, `Storage`), per the
//! presentation-surface ADR, plus the [`Platform`] trait that groups them.
//! This module is a **trait-seam placeholder**: shapes are frozen here so
//! `firmware` and `emulator` have a shared contract to build against, but
//! no implementations exist yet (host surfaces land in W4, the T-Embed
//! board adapter in W6).
//!
//! The render core itself — including the real [`FrameBuffer565`]
//! definition `DisplaySurface::flush` refers to — lives in
//! `crate::render` (built in W3, this bead); it's re-exported here only so
//! this module's signatures stay meaningful without a second definition.
//!
//! See: .planning/decisions/2026-08-11-presentation-surface-run-mode-seam.md

use crate::input::NavIntent;
use std::time::Instant;

pub use crate::render::FrameBuffer565;

/// Requested display power state, for the idle-screensaver seam (epic
/// `ai-bitwarden-hw-key-dje`). `Off` means "blank the display to save
/// power / avoid burn-in while idle"; `On` means "restore normal output".
/// This bead only wires the seam and its implementations — no run-loop
/// caller exists yet (that's `ai-bitwarden-hw-key-dje.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayPower {
    On,
    Off,
}

/// Transfers the shared framebuffer to a physical or virtual display.
/// Implementations: headless (PNG capture), windowed (minifb), real-target
/// (ST7789 over SPI).
pub trait DisplaySurface {
    type Error;

    /// # Errors
    ///
    /// Returns `Self::Error` if the framebuffer could not be transferred to
    /// the underlying display (e.g. an SPI write failure on real hardware).
    fn flush(&mut self, framebuffer: &FrameBuffer565) -> Result<(), Self::Error>;

    /// Requests a display power transition (blank on idle / restore on
    /// wake). Same error-absorption contract as [`DisplaySurface::flush`]:
    /// a device-specific failure (e.g. an SPI write error toggling a
    /// backlight-control pin) surfaces as `Self::Error` here; the future
    /// run-loop caller (`ai-bitwarden-hw-key-dje.2`) is responsible for
    /// absorbing it rather than propagating it into the platform-free
    /// core, mirroring how `run` already handles `flush` failures.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` if the power transition could not be applied
    /// to the underlying display.
    fn set_power(&mut self, power: DisplayPower) -> Result<(), Self::Error>;
}

/// Polls for input, already resolved to the semantic `NavIntent` level
/// (see `crate::input`). Per the ADR, raw platform events (encoder ticks,
/// keycodes) stay driver-local and are mapped to `NavIntent` before
/// reaching this trait.
pub trait InputSource {
    fn poll(&mut self) -> Vec<NavIntent>;
}

/// Wall-clock access, injected so the app core never calls platform time
/// APIs directly. `std::time::Instant` is available on both targets today
/// (esp-idf-svc's `std` feature provides it), so no custom time type is
/// needed yet.
pub trait Clock {
    fn now(&self) -> Instant;
}

/// Persistent key/value storage. Implementations: native filesystem
/// (emulator), NVS (firmware).
pub trait Storage {
    type Error;

    fn get(&self, key: &str) -> Option<Vec<u8>>;

    /// # Errors
    ///
    /// Returns `Self::Error` if the value could not be persisted (e.g. an
    /// NVS write failure on real hardware, or a filesystem error on host).
    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error>;
}

/// One redacted-lifetime request to type text (or, in the future, a
/// control keystroke like Enter/Tab) into whatever host is currently
/// paired over the keyboard-output link. Carries a decrypted credential
/// field end to end, from the moment a user activates "Type password" to
/// the moment a concrete [`KeyboardOutput`] impl (the emulator's
/// capturing/redacting sink, or firmware's BLE HID actuator) consumes it —
/// see the "Plaintext Lifetime" section of
/// `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`: read at
/// emit time, drop promptly, never logged.
///
/// # Security: no content-printing `Debug`
///
/// Deliberately does **not** derive `Debug` — that would put the plaintext
/// credential field into logs/panic messages unredacted. [`Debug`] is
/// hand-written below (delegating to [`OutputRequestBody`]'s own redacting
/// impl) so callers can still log/assert on an `OutputRequest` without a
/// plaintext leak.
#[derive(Clone, PartialEq, Eq)]
pub struct OutputRequest {
    pub body: OutputRequestBody,
}

impl std::fmt::Debug for OutputRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputRequest").field("body", &self.body).finish()
    }
}

/// The payload of an [`OutputRequest`]. `TypeText` is the only variant the
/// M2 `PoC` needs; the enum shape (rather than a bare `String` on
/// `OutputRequest` itself) leaves room for future control keystrokes
/// (`PressEnter`, `PressTab`, ...) per the ADR, without another
/// `OutputRequest` shape change.
#[derive(Clone, PartialEq, Eq)]
pub enum OutputRequestBody {
    TypeText(String),
}

impl std::fmt::Debug for OutputRequestBody {
    /// Redacts the carried text: reports only the variant name and its
    /// character count, never the plaintext itself — see
    /// [`OutputRequest`]'s doc comment on why `Debug` is hand-written here
    /// instead of derived.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TypeText(text) => write!(f, "TypeText(<redacted, {} chars>)", text.chars().count()),
        }
    }
}

/// Connection state of the keyboard-output link (e.g. BLE HID pairing),
/// surfaced so the UI can gate "Type ..." menu rows on `Connected` (bead
/// `ai-bitwarden-hw-key-gty.7`) rather than let a user try to type into a
/// disconnected/nonexistent link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidLinkState {
    /// The platform has no keyboard-output capability at all (e.g. a build
    /// without BLE support).
    Unavailable,
    /// The capability exists but no host is currently paired/connected.
    Disconnected,
    /// Pairing is in progress.
    Pairing,
    /// Paired and connected: `type_text` requests can actually reach a
    /// host.
    Connected,
}

/// Sends typed output (credential fields) to whatever host is currently
/// paired over the keyboard-output link. Implementations: firmware's BLE
/// HID actuator (bead `ai-bitwarden-hw-key-gty.9`), the emulator's
/// capturing/redacting sink (bead `ai-bitwarden-hw-key-gty.5`) — this bead
/// (`gty.1`) only wires the seam and gives the emulator a minimal
/// placeholder impl.
pub trait KeyboardOutput {
    /// Attempts to enqueue `request` for output. **Non-blocking**: this
    /// must return immediately without waiting for the actual keystroke
    /// sequence to be sent (the ADR's rejected alternative #3 — a blocking
    /// `type_text` would stall the render loop for the full type
    /// duration, ~300-450ms). Returns `true` if `request` was accepted
    /// onto the implementation's outbound queue, `false` if it could not
    /// be (e.g. the link isn't `Connected`, or the queue is full).
    ///
    /// A `false` return is a device-specific condition, not a panic: per
    /// the same error-absorption contract as `DisplaySurface::flush`, the
    /// run loop logs a rate-limited warning on `false` and keeps going
    /// (see `crate::run::run`'s `FlushErrorTracker` usage) — it never
    /// propagates into the platform-free core.
    fn type_text(&mut self, request: OutputRequest) -> bool;

    /// The current connection state of the keyboard-output link.
    fn link_state(&self) -> HidLinkState;
}

/// Capability bundle: groups the five injected platform traits behind a
/// single generic parameter, so app-wiring code (the unified main loop,
/// W7) can be generic over "a platform" instead of threading five separate
/// type parameters through every function signature.
///
/// `Keyboard`/`keyboard()` (bead `ai-bitwarden-hw-key-gty.1`, M2 "Type it")
/// is the newest capability, added alongside the original four
/// (`Display`/`Input`/`Clock`/`Storage`) from the presentation-surface
/// ADR — see `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`.
pub trait Platform {
    type Display: DisplaySurface;
    type Input: InputSource;
    type Clock: Clock;
    type Storage: Storage;
    type Keyboard: KeyboardOutput;

    fn display(&mut self) -> &mut Self::Display;
    fn input(&mut self) -> &mut Self::Input;
    fn clock(&self) -> &Self::Clock;
    fn storage(&mut self) -> &mut Self::Storage;
    fn keyboard(&mut self) -> &mut Self::Keyboard;
}
