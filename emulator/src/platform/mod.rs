//! Host implementations of `bhk_core::platform`'s capability-bundle traits
//! (`DisplaySurface`, `InputSource`, `Clock`, `Storage`, `KeyboardOutput`,
//! `PowerControl`), plus a small `Platform` bundle wiring them together.
//!
//! [`power::RecordingPowerControl`] is the `PowerControl` capability's
//! real (if inert) implementation (epic `ai-bitwarden-hw-key-194`, the
//! deep-sleep mechanism) — see that module's doc comment.
//!
//! [`keyboard::SharedCapturingKeyboard`] is the `KeyboardOutput`
//! capability's real implementation (bead `ai-bitwarden-hw-key-gty.5`,
//! M2 "Type it"'s output seam): it records every `type_text` request so
//! typing is observable/assertable in both host run modes (`GET
//! /api/typed` headless, a redacted console echo windowed), replacing
//! `gty.1`'s discard-only `NoopKeyboard` placeholder.
//!
//! This is **W4** of the M0 platform migration: it gives the emulator real
//! adapters for the trait seams `bhk_core::platform` froze in W1, built on
//! top of the render core (`FrameBuffer565`, `Navigator`) from W3.
//!
//! Two `DisplaySurface`s exist side by side, per the presentation-surface
//! ADR: [`headless_surface::HeadlessSurface`] (PNG-on-demand, no window)
//! and [`minifb_surface::MinifbSurface`] (a real `minifb` window). Both
//! consume the exact same `FrameBuffer565`, so they are provably
//! pixel-identical — see `emulator/tests/surface_parity.rs`.
//!
//! What's deliberately NOT here (later beads):
//! - The unified `Platform`-generic main loop wiring input -> app ->
//!   render -> present across all run modes (W7, done — see
//!   `bhk_core::run::run`). [`host_platform`] gives just enough wiring to
//!   construct a `Platform`; the loop itself lives in `bhk_core`.
//! - The T-Embed/ST7789 board `DisplaySurface` (W6, done — see `firmware`).
//!
//! The headless HTTP `NavIntent` injection + screenshot protocol (W5) is
//! implemented here: [`headless_surface::SharedHeadlessSurface`] wraps a
//! [`HeadlessSurface`] in an `Arc<Mutex<_>>` so both the render loop
//! (`DisplaySurface::flush`) and `GET /api/screenshot`, served from a
//! different thread — see `emulator::desktop::http_server::SyncServer` —
//! can see the same captured frame; [`input::HttpInput`] is the
//! `InputSource` counterpart, draining a `NavIntent` queue `POST
//! /api/input` feeds.

pub mod battery;
pub mod clock;
pub mod headless_surface;
pub mod host_platform;
pub mod input;
pub mod keyboard;
pub mod minifb_surface;
// Recording/no-op `PowerControl` (epic ai-bitwarden-hw-key-194's deep-sleep
// mechanism) -- see the module's own doc comment.
pub mod power;
// Host-side half of the agent verify-seam over serial (WS5, bead
// ai-bitwarden-hw-key-2ox.5): converts a captured real-T-Embed framebuffer
// (raw wire bytes) into a PNG. See the module doc for how this relates to
// `headless_surface`'s own PNG path.
pub mod remote_verify_png;
pub mod storage;

pub use battery::SimulatedBattery;
pub use clock::HostClock;
pub use headless_surface::{HeadlessSurface, SharedHeadlessSurface};
pub use host_platform::HostPlatform;
pub use input::{HttpInput, NoopInput, WindowedInput};
pub use keyboard::{BleLink, CapturingKeyboard, KeyboardLinks, SharedCapturingKeyboard, TypedStep};
pub use minifb_surface::MinifbSurface;
pub use power::RecordingPowerControl;
pub use remote_verify_png::{framebuffer_bytes_to_png, FramebufferPngError};
pub use storage::{FileStorage, FileStorageError};
