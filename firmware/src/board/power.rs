//! [`bhk_core::platform::PowerControl`] for the T-Embed CC1101: deep sleep.
//!
//! The run loop decides when (idle, not connected over BLE, no request or NFC
//! mode); this module says whether the board is on external power and does the
//! sleeping. External power is the charger's VBUS status, not the USB link:
//! composite USB leaves the USB-Serial-JTAG link with nothing to say. An unknown
//! state counts as external power, so safe mode and a silent charger never
//! sleep.
//!
//! # What stays off
//!
//! The backlight, the PN532 reset and the peripheral rail (GPIO15, which
//! `LilyGo`'s factory firmware also drives low) are driven low and held through
//! the sleep. [`release_holds`] lets go of them at boot.
//!
//! # Wake
//!
//! Either button, GPIO0 or GPIO6, pressed (ext1, any low). Not the encoder's
//! A/B lines: a detent can rest with one low. GPIO0 is also the BOOT strap, but
//! straps are not sampled on a deep-sleep wake. The wake is a fresh boot.
//!
//! Feature `sleep-test` (never in a default build) ignores external power and
//! adds a timer wake, so that the sleep can be tried over USB.

use std::time::{Duration, Instant};

use bhk_core::platform::PowerControl;
use esp_idf_svc::sys::{self, EspError};

use super::board_config::{ENCODER_BUTTON_PIN, LCD_BACKLIGHT_PIN, PERIPHERAL_POWER_ON_PIN, USER_KEY_PIN};
use super::power_state;

const PN532_RESET_PIN: i32 = 45;
const WAKE_PINS: [u8; 2] = [ENCODER_BUTTON_PIN, USER_KEY_PIN];
/// Driven low and held while asleep.
const HELD_PINS: [i32; 3] = [LCD_BACKLIGHT_PIN as i32, PERIPHERAL_POWER_ON_PIN as i32, PN532_RESET_PIN];
/// A button counts as released after this long up.
const RELEASED_FOR: Duration = Duration::from_millis(100);
/// A button down for longer than this calls the sleep off.
const RELEASE_LIMIT: Duration = Duration::from_secs(10);
#[cfg(feature = "sleep-test")]
const TEST_WAKE_AFTER: Duration = Duration::from_secs(20);

fn check(what: &str, result: sys::esp_err_t) {
    if let Err(e) = EspError::convert(result) {
        log::warn!("deep sleep: {what} failed: {e}");
    }
}

/// Lets go of the pins a deep sleep held, and hands the wake pins back to the
/// GPIO matrix. Call at boot, before anything drives them; a no-op otherwise.
pub fn release_holds() {
    // SAFETY: valid pin numbers; these calls only change pad hold and mux
    // state, and nothing has configured the pins yet.
    unsafe {
        sys::gpio_deep_sleep_hold_dis();
        for pin in HELD_PINS {
            check("releasing a pin", sys::gpio_hold_dis(pin));
        }
        for pin in WAKE_PINS {
            check("releasing a wake pin", sys::rtc_gpio_deinit(i32::from(pin)));
        }
    }
}

/// What woke the chip, for the log.
pub fn wake_cause() -> &'static str {
    // SAFETY: reads a value latched at startup.
    #[allow(non_upper_case_globals)]
    match unsafe { sys::esp_sleep_get_wakeup_cause() } {
        sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_EXT1 => "button",
        sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_TIMER => "timer",
        sys::esp_sleep_source_t_ESP_SLEEP_WAKEUP_UNDEFINED => "none",
        _ => "other",
    }
}

fn a_button_is_down() -> bool {
    // SAFETY: reads the level of pins the input driver configured.
    WAKE_PINS.iter().any(|&pin| unsafe { sys::gpio_get_level(i32::from(pin)) } == 0)
}

/// Waits until both buttons have been up for [`RELEASED_FOR`]; `false` if that
/// does not happen within [`RELEASE_LIMIT`].
fn wait_for_release() -> bool {
    let started = Instant::now();
    let mut up_since = Instant::now();
    while up_since.elapsed() < RELEASED_FOR {
        if a_button_is_down() {
            if started.elapsed() >= RELEASE_LIMIT {
                return false;
            }
            up_since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

fn arm_wake() -> Result<(), EspError> {
    let mut mask = 0u64;
    // SAFETY: valid RTC-capable pins and plain arguments.
    unsafe {
        // The internal pull-ups only work with this domain powered.
        EspError::convert(sys::esp_sleep_pd_config(
            sys::esp_sleep_pd_domain_t_ESP_PD_DOMAIN_RTC_PERIPH,
            sys::esp_sleep_pd_option_t_ESP_PD_OPTION_ON,
        ))?;
        for pin in WAKE_PINS {
            EspError::convert(sys::rtc_gpio_pullup_en(i32::from(pin)))?;
            EspError::convert(sys::rtc_gpio_pulldown_dis(i32::from(pin)))?;
            mask |= 1 << pin;
        }
        EspError::convert(sys::esp_sleep_enable_ext1_wakeup(mask, sys::esp_sleep_ext1_wakeup_mode_t_ESP_EXT1_WAKEUP_ANY_LOW))?;
        #[cfg(feature = "sleep-test")]
        EspError::convert(sys::esp_sleep_enable_timer_wakeup(
            u64::try_from(TEST_WAKE_AFTER.as_micros()).unwrap_or(u64::MAX),
        ))?;
    }
    Ok(())
}

/// [`PowerControl`] for the T-Embed CC1101.
pub struct BoardPowerControl;

impl PowerControl for BoardPowerControl {
    fn on_external_power(&self) -> bool {
        // `BHK_SLEEP_TEST_KEEP_VETO` checks the veto itself in a test build.
        if cfg!(feature = "sleep-test") && option_env!("BHK_SLEEP_TEST_KEEP_VETO").is_none() {
            return false;
        }
        power_state::external_power().unwrap_or(true)
    }

    /// Does not return once asleep. Returns, having changed nothing that
    /// matters, if a button stays down or the wake source cannot be armed.
    fn enter_deep_sleep(&mut self) {
        if !wait_for_release() {
            log::warn!("deep sleep: a button stays down, not sleeping");
            return;
        }
        // A device that cannot wake would need RESET: stay up instead.
        if let Err(e) = arm_wake() {
            log::error!("deep sleep: cannot arm the wake source, not sleeping: {e}");
            return;
        }
        log::info!("deep sleep: entering, wake with either button");
        // Time for that line to reach a host that is listening.
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: valid output-capable pins; their drivers are never used
        // again, as `esp_deep_sleep_start` does not return.
        unsafe {
            for pin in HELD_PINS {
                check("setting a pin", sys::gpio_set_direction(pin, sys::gpio_mode_t_GPIO_MODE_OUTPUT));
                check("setting a pin", sys::gpio_set_level(pin, 0));
                check("holding a pin", sys::gpio_hold_en(pin));
            }
            sys::gpio_deep_sleep_hold_en();
            sys::esp_deep_sleep_start()
        }
    }
}
