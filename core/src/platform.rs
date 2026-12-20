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

pub use crate::fido::FidoLink;
pub use crate::render::framebuffer::row_bands;
pub use crate::render::FrameBuffer565;
pub use embedded_graphics::primitives::Rectangle;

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

    /// Transfers only `region` of the framebuffer, for frames where nothing
    /// else changed. The default transfers everything.
    ///
    /// # Errors
    ///
    /// As [`DisplaySurface::flush`].
    fn flush_region(&mut self, framebuffer: &FrameBuffer565, region: Rectangle) -> Result<(), Self::Error> {
        let _ = region;
        self.flush(framebuffer)
    }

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

    /// Whether the select button is down as of the last [`Self::poll`], for
    /// hold-to-confirm. A source with no such level never is.
    fn button_held(&self) -> bool {
        false
    }

    /// Whether the extra button was pressed since the last call (one-shot).
    /// On the T-Embed that is the side key, which is Back on every screen but
    /// the home menu and starts NFC mode there. A source without one never is.
    fn take_extra_key(&mut self) -> bool {
        false
    }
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

    /// Removes `key` if present; a no-op (still `Ok`) if it was already
    /// absent. Added for bead `ai-bitwarden-hw-key-dh9` (`crate::
    /// vault_persistence::clear_all`'s "wipe the Storage key" half).
    ///
    /// Default implementation overwrites `key` with an empty blob rather
    /// than truly deleting it, so every existing `Storage` implementor
    /// keeps compiling unchanged -- callers that already treat a missing
    /// key and an empty blob identically (e.g. `vault_persistence::load`)
    /// can't tell the difference either way. Implementations backed by a
    /// store with a real delete operation (NVS's `embedded_svc::storage::
    /// StorageBase::remove`, the emulator's `HashMap::remove`) should
    /// override this to actually free the entry, so the key doesn't
    /// linger forever (relevant for firmware's size-constrained NVS
    /// partition) -- see `firmware::board::nvs_storage::NvsStorage` and
    /// `emulator::platform::storage::FileStorage`.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` under the same conditions as [`Storage::set`].
    fn remove(&mut self, key: &str) -> Result<(), Self::Error> {
        self.set(key, Vec::new())
    }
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

/// A single non-secret HID control keystroke an [`OutputStep::Key`] can
/// request. Deliberately a closed, tiny set (not a general keycode enum):
///
/// - `Tab`: field-to-field navigation, used by the Autofill row's
///   `Sequence[Type(username), Key(Tab), Type(password)]` (bead
///   `ai-bitwarden-hw-key-gty.13`, Uma's design) to move from a login
///   form's username field to its password field without knowing anything
///   about the host page.
/// - `Enter`: **not emitted by anything today**. Andreas's explicit,
///   approved call for Autofill is NO auto-submit by default — the device
///   is blind to host focus, so a stray `Enter` into an unknown field is
///   the one irreversible harm this design avoids (a wrong Tab/Type is at
///   worst annoying and visible; a wrong Enter can submit a form). `Enter`
///   exists in this enum now so a future opt-in (a Settings/per-credential
///   toggle that appends `Key(Enter)` to the Sequence) is an
///   `OutputStep` the seam already carries, not another shape change.
///
/// Carries no secret, so [`OutputStep`]'s hand-written `Debug` renders it
/// literally rather than redacting it (contrast `OutputStep::Type`'s
/// payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidKey {
    Tab,
    Enter,
}

impl HidKey {
    /// The ASCII control character `hid_keymap::text_to_reports` already
    /// maps to this key (`'\t'` for [`HidKey::Tab`], `'\n'` for
    /// [`HidKey::Enter`]) — lets a `KeyboardOutput` impl (firmware's BLE
    /// actuator, the emulator's capturing sink) reuse that existing
    /// char-to-HID-usage lookup table for a lone control key instead of
    /// hand-rolling a second Tab/Enter usage-ID mapping.
    #[must_use]
    pub fn as_char(self) -> char {
        match self {
            HidKey::Tab => '\t',
            HidKey::Enter => '\n',
        }
    }
}

/// One step of an [`OutputRequestBody::Sequence`]: either type a string of
/// characters, or press a single control key (see [`HidKey`]). Together
/// these are what let Autofill (bead `ai-bitwarden-hw-key-gty.13`) express
/// "type the username, press Tab, type the password" as a single atomic
/// [`OutputRequest`] instead of three separate ones a host could see
/// interleaved with unrelated activity.
#[derive(Clone, PartialEq, Eq)]
pub enum OutputStep {
    Type(String),
    Key(HidKey),
}

impl std::fmt::Debug for OutputStep {
    /// Redacts `Type`'s payload exactly like [`OutputRequestBody::TypeText`]'s
    /// existing redaction (character count only); `Key` carries no secret
    /// (see [`HidKey`]'s doc comment) so it's rendered literally.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Type(text) => write!(f, "Type(<redacted, {} chars>)", text.chars().count()),
            Self::Key(key) => write!(f, "Key({key:?})"),
        }
    }
}

/// The payload of an [`OutputRequest`]. `TypeText` is the original M2
/// `PoC` shape (a single field's plaintext, no control keys) — kept as
/// its own variant rather than migrated to a one-element `Sequence`, to
/// minimize churn to the existing per-field "Type X" menu rows (bead
/// `ai-bitwarden-hw-key-gty.4`) and their tests. `Sequence` (bead
/// `ai-bitwarden-hw-key-gty.13`) is the general shape: an ordered list of
/// [`OutputStep`]s, for actions — like Autofill — that need more than one
/// field's text and/or a control keystroke in between.
#[derive(Clone, PartialEq, Eq)]
pub enum OutputRequestBody {
    TypeText(String),
    Sequence(Vec<OutputStep>),
}

impl std::fmt::Debug for OutputRequestBody {
    /// Redacts `TypeText`'s carried text exactly as before; `Sequence`
    /// delegates to `Vec<OutputStep>`'s own (derived) `Debug`, which in
    /// turn calls each [`OutputStep`]'s hand-written, redacting `Debug` —
    /// see [`OutputRequest`]'s doc comment on why `Debug` is hand-written
    /// here instead of derived.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TypeText(text) => write!(f, "TypeText(<redacted, {} chars>)", text.chars().count()),
            Self::Sequence(steps) => f.debug_tuple("Sequence").field(steps).finish(),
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

/// Controls the device's deeper (below display-blank) power state — the
/// deep-sleep tier of the idle-power policy (epic `ai-bitwarden-hw-key-194`,
/// Ada's design 2026-08-19). Implementations: firmware's real ESP32-S3
/// deep-sleep actuator (ext1 wake on the rotary encoder's GPIO4/GPIO5
/// pins), the emulator's recording/no-op stub. `crate::run::run` is the
/// only caller — see `crate::power` for the setting that decides whether
/// (and when) it ever actually does.
pub trait PowerControl {
    /// Whether the device is currently running on external (e.g. USB)
    /// power rather than battery. `crate::run::run`'s deep-sleep policy
    /// treats this as an unconditional veto — regardless of idle time or
    /// link state — so plugging in for development/flashing (or, on
    /// hardware with a dumb USB charger, just charging) never drops the
    /// device into deep sleep out from under whatever is using that
    /// connection.
    fn on_external_power(&self) -> bool;

    /// Enters deep sleep. On real hardware this is a one-way trip for the
    /// running process: the ESP32-S3's `esp_deep_sleep_start` never
    /// returns — the device is fully off until a wake source (the rotary
    /// encoder's quadrature pins) fires an ext1 wakeup and the chip cold
    /// boots, re-running `main` from scratch. Host implementations (no
    /// real hardware to power down) instead just record that the call
    /// happened, so `crate::run::run`'s policy is testable without a
    /// device.
    fn enter_deep_sleep(&mut self);
}

/// Capability bundle: groups the eight injected platform traits behind a
/// single generic parameter, so app-wiring code (the unified main loop,
/// W7) can be generic over "a platform" instead of threading eight separate
/// type parameters through every function signature.
///
/// `Keyboard`/`keyboard()` (bead `ai-bitwarden-hw-key-gty.1`, M2 "Type it")
/// and `Power`/`power()` (bead `ai-bitwarden-hw-key-194`, deep sleep) are
/// two capabilities added after the original four
/// (`Display`/`Input`/`Clock`/`Storage`) from the presentation-surface
/// ADR — see `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`.
///
/// `VaultStorage`/`vault_storage()` (bead `ai-bitwarden-hw-key-46o.1`, Ada's
/// design on epic `ai-bitwarden-hw-key-46o`) is the seventh, splitting the
/// synced vault blob out of the shared `Storage`/NVS key/value store into
/// its own large-capacity store — `crate::vault_persistence`'s "the vault
/// can exceed the 64KB NVS partition" sizing concern (see that module's
/// doc comment). `Storage`/`storage()` keeps carrying small settings (e.g.
/// `crate::power::IdlePowerSetting`) and, once bead
/// `ai-bitwarden-hw-key-gty.10` lands, NimBLE bond/LTK records — only the
/// vault blob itself moves. `crate::vault_persistence`/`crate::vault_store`
/// are unchanged by this split: both operate over whatever `Storage` they
/// are handed, and `crate::run::run` is the only caller that decides which
/// of the two capabilities that is (`platform.vault_storage()`, not
/// `platform.storage()`, for the vault). Firmware's `BoardPlatform`
/// implementation of `VaultStorage` is a temporary alias for its existing
/// NVS-backed `Storage` until bead `ai-bitwarden-hw-key-46o.3` replaces it
/// with a real raw-partition-backed store; the emulator's `HostPlatform`
/// already gets a genuinely separate backing file.
pub trait Platform {
    type Display: DisplaySurface;
    type Input: InputSource;
    type Clock: Clock;
    type Storage: Storage;
    type Keyboard: KeyboardOutput;
    type Power: PowerControl;
    type VaultStorage: Storage;
    type Fido: FidoLink;

    fn display(&mut self) -> &mut Self::Display;
    fn input(&mut self) -> &mut Self::Input;
    fn clock(&self) -> &Self::Clock;
    fn storage(&mut self) -> &mut Self::Storage;
    fn keyboard(&mut self) -> &mut Self::Keyboard;
    fn power(&mut self) -> &mut Self::Power;

    /// The large-capacity store dedicated to the synced vault blob (see
    /// this trait's doc comment). `crate::run::run`'s persistence hook and
    /// each platform's boot-time `crate::vault_persistence::load` call use
    /// this instead of [`Platform::storage`] for the vault.
    fn vault_storage(&mut self) -> &mut Self::VaultStorage;

    /// The security key (see [`crate::fido`]).
    fn fido(&mut self) -> &mut Self::Fido;
}
