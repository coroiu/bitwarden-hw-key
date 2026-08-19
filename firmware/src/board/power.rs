//! [`bhk_core::platform::PowerControl`] for the T-Embed CC1101 -- the
//! deep-sleep mechanism's real ESP32-S3 actuator (epic
//! `ai-bitwarden-hw-key-194`, Ada's design 2026-08-19).
//!
//! # SAFETY / NOT ARMED BY DEFAULT
//!
//! This code **builds and links** but is not reachable in any default
//! build: `bhk_core::power::DEEP_SLEEP_ARMED` is `false`, so
//! `bhk_core::power::IdlePowerSetting::deep_sleep_timeout` always returns
//! `None`, so `main.rs` always passes `deep_sleep_timeout: None` into
//! `bhk_core::run::run` -- [`BoardPowerControl::enter_deep_sleep`] is
//! never called today. See `DEEP_SLEEP_ARMED`'s doc comment for exactly
//! what has to be decided (bead `ai-bitwarden-hw-key-dh9`, RAM-only vault
//! persistence) before that flips. **Do not wire this up to fire by
//! default without re-reading that constant's doc comment first.**
//!
//! # Wake source: rotary encoder only, never GPIO0
//!
//! Wakes via `esp_sleep_enable_ext1_wakeup` (ext1, works even with RTC
//! peripherals powered down) on the encoder's quadrature pins only
//! (GPIO4/GPIO5 -- see `board_config::ENCODER_PIN_A`/`B`), triggered on
//! ANY_LOW (both pins idle HIGH via internal pull-ups -- see
//! `rotary_input`'s `Pull::Up` configuration -- so a quadrature edge from
//! rotating the encoder pulls one low). The encoder's push-button
//! (GPIO0) is deliberately **excluded** from the wake mask: GPIO0 is also
//! this chip's BOOT strap pin, and a board README-documented gotcha
//! (`CLAUDE.md`'s "T-Embed CC1101 flash / boot / reset gotchas") already
//! confirms holding it low at reset wedges the chip into ROM download
//! mode instead of booting the app -- wiring it as a wake source as well
//! would risk the exact same wedge on every wake, not just a cold flash.
//! Rotating the encoder is a fully adequate "wake me up" gesture on its
//! own.
//!
//! # What is and isn't verified
//!
//! This module **builds and links** for `xtensa-esp32s3-espidf`. Nothing
//! here has run against real hardware -- entering deep sleep, the ext1
//! wake firing, and the resulting cold-boot-with-empty-vault behavior are
//! all UNVERIFIED (and, per the SAFETY note above, unreachable without a
//! source edit) until a board session explicitly re-arms this tier. Only
//! [`BoardPowerControl::on_external_power`] (a plain read of
//! `UsbSerialJtagLink::is_connected`, already used elsewhere) carries
//! meaningfully lower risk.

use bhk_core::platform::PowerControl;
use esp_idf_svc::sys::{
    esp_deep_sleep_start, esp_sleep_enable_ext1_wakeup, esp_sleep_ext1_wakeup_mode_t_ESP_EXT1_WAKEUP_ANY_LOW,
    gpio_num_t_GPIO_NUM_4, gpio_num_t_GPIO_NUM_5, rtc_gpio_pullup_en, EspError,
};

use super::board_config::{ENCODER_PIN_A, ENCODER_PIN_B};
use super::framed_log::SharedUsbLink;

/// [`bhk_core::platform::PowerControl`] for the T-Embed CC1101.
///
/// Holds an `Option<SharedUsbLink>` (the same `Arc<Mutex<UsbSerialJtagLink>>`
/// handle `main.rs` already threads to the framed logger and the
/// serial-sync RX thread) purely to read `is_connected()` off it --
/// `BoardPowerControl` never itself reads or writes bytes on the link.
pub struct BoardPowerControl {
    usb_link: Option<SharedUsbLink>,
}

impl BoardPowerControl {
    /// `usb_link` is `None` exactly when `main.rs`'s own
    /// `UsbSerialJtagLink::new` failed at boot (see that call site's doc
    /// comment) -- in that case [`Self::on_external_power`] conservatively
    /// reports `true` (see that method's doc comment) rather than
    /// asserting a USB connection state this adapter has no way to check.
    #[must_use]
    pub fn new(usb_link: Option<SharedUsbLink>) -> Self {
        Self { usb_link }
    }
}

impl PowerControl for BoardPowerControl {
    /// Reads `UsbSerialJtagLink::is_connected` off the shared link. If the
    /// link never came up this boot (`usb_link: None`), conservatively
    /// reports `true` ("assume connected, never sleep") rather than `false`
    /// -- per this crate's "prefer safe abstractions first" / fail-safe
    /// standard, an inability to verify "safe to sleep" should veto
    /// sleeping, not default to permitting it. In practice this only
    /// matters once `bhk_core::power::DEEP_SLEEP_ARMED` is flipped (see
    /// this module's doc comment); today `enter_deep_sleep` below is never
    /// reachable regardless of what this returns.
    fn on_external_power(&self) -> bool {
        match &self.usb_link {
            Some(link) => link.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_connected(),
            None => true,
        }
    }

    /// Configures the rotary encoder's quadrature pins as an ext1 wake
    /// source (see this module's doc comment) and calls
    /// `esp_deep_sleep_start`, which never returns -- the device powers
    /// down and, on wake, cold-boots `main` from the top exactly like a
    /// power-on reset.
    ///
    /// # Safety
    ///
    /// Calls three raw ESP-IDF FFI functions
    /// (`rtc_gpio_pullup_en`/`esp_sleep_enable_ext1_wakeup`/
    /// `esp_deep_sleep_start`). All three are safe to call from any
    /// context on this chip: they take plain `gpio_num_t`/`u64`/no
    /// arguments (no raw pointers, no aliasing/lifetime requirements this
    /// code must uphold), and are the ESP-IDF-documented, intended way to
    /// arm ext1 wakeup and enter deep sleep -- there is no safe wrapper
    /// for either in `esp-idf-hal`/`esp-idf-svc` as of this writing. The
    /// pull-up calls target GPIO4/GPIO5 specifically (via the
    /// `board_config` constants, not raw literals), matching the exact
    /// pins `rotary_input` already configures as inputs with the same
    /// pull-up direction.
    fn enter_deep_sleep(&mut self) {
        // Internal pullups don't survive deep sleep on their own for RTC
        // GPIOs unless explicitly (re-)enabled here -- see
        // `esp_sleep_enable_ext1_wakeup`'s ESP-IDF doc comment ("Internal
        // pullups and pulldowns don't work when RTC peripherals are shut
        // down... call this func to keep them"). Both pins idle HIGH
        // (`rotary_input`'s `Pull::Up`), so ANY_LOW below fires on either
        // quadrature edge.
        for gpio in [gpio_num_t_GPIO_NUM_4, gpio_num_t_GPIO_NUM_5] {
            let err = unsafe { rtc_gpio_pullup_en(gpio) };
            if let Err(e) = EspError::convert(err) {
                log::warn!("BoardPowerControl::enter_deep_sleep: rtc_gpio_pullup_en({gpio}) failed: {e:?} -- wake on this pin may be unreliable");
            }
        }

        let io_mask = (1u64 << u32::from(ENCODER_PIN_A)) | (1u64 << u32::from(ENCODER_PIN_B));
        let err = unsafe { esp_sleep_enable_ext1_wakeup(io_mask, esp_sleep_ext1_wakeup_mode_t_ESP_EXT1_WAKEUP_ANY_LOW) };
        if let Err(e) = EspError::convert(err) {
            log::warn!("BoardPowerControl::enter_deep_sleep: esp_sleep_enable_ext1_wakeup failed: {e:?} -- proceeding into deep sleep anyway, but wake may not work");
        }

        log::info!("Entering deep sleep -- wake by rotating the encoder");
        // Never returns: the device powers down here and cold-boots `main`
        // from the top on wake.
        unsafe { esp_deep_sleep_start() };
    }
}
