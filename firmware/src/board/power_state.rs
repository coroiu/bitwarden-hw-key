//! What other threads need to know to save power: whether the screen is on,
//! and whether the charger sees external power.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A charger reading older than this says nothing any more. The battery thread
/// samples every 5 s.
const STALE: Duration = Duration::from_secs(30);

static SCREEN_ON: AtomicBool = AtomicBool::new(true);
static EXTERNAL_POWER: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

pub fn set_screen_on(on: bool) {
    SCREEN_ON.store(on, Ordering::Relaxed);
}

pub fn screen_on() -> bool {
    SCREEN_ON.load(Ordering::Relaxed)
}

/// The battery thread's reading of the charger's VBUS status.
pub fn set_external_power(external: Option<bool>) {
    *EXTERNAL_POWER.lock().unwrap_or_else(PoisonError::into_inner) = external.map(|e| (Instant::now(), e));
}

/// `None` if unknown: no battery thread, the charger does not answer, or the
/// last answer is old.
pub fn external_power() -> Option<bool> {
    let reading = *EXTERNAL_POWER.lock().unwrap_or_else(PoisonError::into_inner);
    reading.filter(|(at, _)| at.elapsed() < STALE).map(|(_, external)| external)
}
