//! What other threads need to know to save power: whether the screen is on,
//! and whether the charger sees external power.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::{self, EspError};

/// A charger reading older than this says nothing any more. The battery thread
/// samples every 5 s.
const STALE: Duration = Duration::from_secs(30);

static SCREEN_ON: AtomicBool = AtomicBool::new(true);
static EXTERNAL_POWER: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

pub fn set_screen_on(on: bool) {
    SCREEN_ON.store(on, Ordering::Relaxed);
    set_frequency_scaling(!on);
}

/// With the screen off, a core with nothing to run drops to 80 MHz; anything
/// that runs still gets 240 MHz, and the APB clock stays at 80 MHz, so
/// peripherals are unaffected. With the screen on the CPU stays at 240 MHz.
fn set_frequency_scaling(on: bool) {
    let config = sys::esp_pm_config_t {
        max_freq_mhz: 240,
        min_freq_mhz: if on { 80 } else { 240 },
        light_sleep_enable: false,
    };
    // SAFETY: the pointer is to a config that outlives the call, which copies it.
    if let Err(e) = EspError::convert(unsafe { sys::esp_pm_configure(std::ptr::from_ref(&config).cast()) }) {
        log::warn!("frequency scaling: {e}");
    }
}

#[cfg(feature = "nfc")]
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
