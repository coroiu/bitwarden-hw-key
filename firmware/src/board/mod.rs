//! Lilygo T-Embed (ESP32-S3) board adapter: concrete implementations of
//! `bhk_core::platform`'s seven traits (`DisplaySurface`, `InputSource`,
//! `Clock`, `Storage`, `KeyboardOutput`, `PowerControl`, `VaultStorage`)
//! for the real hardware target, assembled by [`platform::BoardPlatform`]
//! and driven by the unified `bhk_core::run` loop from `main.rs` (W7).
//!
//! [`power::BoardPowerControl`] is the `PowerControl` capability (epic
//! `ai-bitwarden-hw-key-194`, deep sleep) — see that module's doc comment,
//! in particular its SAFETY note on why it is compiled into every build
//! but not armed by default.
//!
//! [`vault_blob_storage::VaultBlobStorage`] is the `VaultStorage`
//! capability (bead `ai-bitwarden-hw-key-46o.3`, epic
//! `ai-bitwarden-hw-key-46o`): a dedicated raw partition-backed store for
//! the synced vault blob, replacing the `46o.1`-era temporary alias to
//! [`nvs_storage::NvsStorage`] — see that module's doc comment.
//!
//! [`ble_keyboard::BleHidKeyboard`] is the real `KeyboardOutput`
//! capability (bead `ai-bitwarden-hw-key-gty.9`, M2 "Type it"'s BLE HID
//! actuator), replacing the `ai-bitwarden-hw-key-gty.1` placeholder
//! (`UnavailableKeyboard`, now removed — see `ble_keyboard`'s doc comment
//! for the real implementation and its scope boundary vs. bead
//! `ai-bitwarden-hw-key-gty.10`).
//!
//! # What is and isn't verified
//!
//! This module (and `main.rs`'s wiring of it) **builds and links** for
//! `xtensa-esp32s3-espidf`. Nothing here has run against real hardware —
//! there is no T-Embed attached to the machine this was written on (no
//! `/dev/tty.*` device, confirmed during the W5 SDK spike). See each
//! submodule's doc comment for exactly what is and isn't verified about
//! its own piece (pin electrical behavior, panel init sequence, encoder
//! timing, BLE HID advertising/pairing/typing, ...).

pub mod battery;
pub mod ble_keyboard;
pub mod board_config;
// Crash counter and last panic message across resets.
#[cfg(not(feature = "usb-link-echo"))]
pub mod boot_guard;
pub mod clock;
// The security key's NVS store, and its USB transport.
pub mod fido_store;
// Host-side answers to FIDO prompts, test builds only.
#[cfg(all(feature = "fido-test-approve", not(feature = "usb-link-echo")))]
pub mod fido_test;
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
pub mod fido_usb;
pub mod framed_log;
pub mod hw_rng;
pub mod i2c_bus;
#[cfg_attr(feature = "usb-link-echo", allow(dead_code))]
pub mod mem_report;
#[cfg(feature = "nfc")]
pub mod nfc_pn532;
pub mod nvs_recovery;
pub mod nvs_storage;
pub mod platform;
// The `PowerControl` capability's real ESP32-S3 actuator (epic
// ai-bitwarden-hw-key-194, deep sleep) -- see the module's own doc
// comment, in particular the SAFETY note on why it is not armed by
// default despite being part of every build.
pub mod power;
// Screen and external-power state shared between threads.
pub mod power_state;
#[cfg(not(feature = "usb-link-echo"))]
pub mod reboot;
// WS5 (bead ai-bitwarden-hw-key-2ox.5), gated entirely behind the
// off-by-default `remote-verify` cargo feature -- see the module's own
// doc comment. Not part of the default build.
#[cfg(feature = "remote-verify")]
pub mod remote_verify;
pub mod rotary_input;
pub mod st7789_surface;
// Composite USB shim declarations (bead ai-bitwarden-hw-key-qqo.6), only
// with the `usb-otg` feature (on by default).
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
pub mod usb_otg_ffi;
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
pub mod usb_composite;
pub mod usb_link;
pub mod usb_serial_link;
// The dedicated large-capacity `VaultStorage` capability (epic
// ai-bitwarden-hw-key-46o, bead 46o.3) -- see the module's own doc
// comment for why the vault blob moved off the shared NVS partition.
#[cfg(not(feature = "fido-test-approve"))]
pub mod vault_blob_storage;

// Only re-exported at this level if `main.rs` names it directly. This is a
// `bin` crate with no external consumer of `board`'s `pub` items, so an
// unused re-export here is flagged by `unused_imports` same as any other
// unused `use` — the error types (`NvsStorageError`,
// `St7789Surface{Error,InitError}`) and `EspClock` are still reachable via
// their own submodule paths if a future caller needs to name them (e.g.
// to match on a specific error variant); `main.rs` today only propagates
// them opaquely via `?`/`.expect()`.
pub use board_config::{BoardPeripherals, DISPLAY_HEIGHT, DISPLAY_WIDTH};
pub use nvs_storage::NvsStorage;
pub use platform::BoardPlatform;
pub use power::BoardPowerControl;
pub use rotary_input::RotaryEncoderInput;
pub use st7789_surface::St7789Surface;
// Used by both `main.rs`'s `#[cfg(feature = "usb-link-echo")]` harness
// (WS2 Phase B) and, since WS3b (bead ai-bitwarden-hw-key-2ox.3), the
// default (non-harness) `main`'s real serial-sync RX thread wiring.
pub use usb_link::UsbLink;
pub use usb_serial_link::UsbSerialJtagLink;
pub use platform::BoardVaultStorage;
