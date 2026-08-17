//! Idle-screensaver power policy constants (epic `ai-bitwarden-hw-key-dje`).
//!
//! This module is deliberately tiny: it only defines the timeout value the
//! future run-loop wiring (`ai-bitwarden-hw-key-dje.2`) will use to decide
//! when to call [`crate::platform::DisplaySurface::set_power`] with
//! [`crate::platform::DisplayPower::Off`]. No idle-tracking logic lives
//! here yet — this bead is the seam + implementations only.

use std::time::Duration;

/// How long the display stays on with no input before the (future)
/// idle-screensaver run loop blanks it. 120 seconds, per Fern's design
/// (2026-08-17) and the epic's stated "~2min" target.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
