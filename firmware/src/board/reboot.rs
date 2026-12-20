//! Handles the `Reboot` device-link message: acknowledge, then restart as the
//! requested [`RebootTarget`].

use std::time::Duration;

use device_link::{encode_frame, from_cbor, MessageType, RebootTarget};
use esp_idf_svc::sys;

#[cfg(not(feature = "usb-otg-spike"))]
use super::boot_guard;

/// The USB-Serial-JTAG driver (ESP-IDF 5.3) has no "wait until sent" call, so
/// give the queued `RebootAck` time to leave before restarting.
const FLUSH_DELAY: Duration = Duration::from_millis(200);

/// `RTC_CNTL_OPTION1_REG` (ESP32-S3 `soc/rtc_cntl_reg.h`).
const RTC_CNTL_OPTION1_REG: usize = 0x6000_812C;
/// Makes the ROM enter download mode on the next reset.
const RTC_CNTL_FORCE_DOWNLOAD_BOOT: u32 = 1;

/// Replies `RebootAck` through `send`, then restarts. Returns only if the
/// payload is not a [`RebootTarget`].
pub fn handle(payload: &[u8], send: impl FnOnce(&[u8]), before_restart: impl FnOnce(RebootTarget)) {
    let target = match from_cbor::<RebootTarget>(payload) {
        Ok(target) => target,
        Err(e) => {
            log::error!("reboot: malformed Reboot payload: {e}");
            return;
        }
    };

    log::info!("reboot: restarting as {target:?}");
    let ack = encode_frame(MessageType::RebootAck, 0, &[]).expect("an empty payload always fits in a frame");
    send(&ack);
    std::thread::sleep(FLUSH_DELAY);
    before_restart(target);

    match target {
        RebootTarget::Normal => {}
        #[cfg(not(feature = "usb-otg-spike"))]
        RebootTarget::SafeUsb => boot_guard::request_safe_mode(),
        // SPIKE: arms the deliberate crash loop instead, which ends in safe mode.
        #[cfg(feature = "usb-otg-spike")]
        RebootTarget::SafeUsb => super::usb_otg_spike::arm_crash_loop(),
        RebootTarget::Download => {
            let register = RTC_CNTL_OPTION1_REG as *mut u32;
            // SAFETY: a documented, always-mapped RTC controller register;
            // only this bit is changed and the chip restarts right after.
            unsafe { register.write_volatile(register.read_volatile() | RTC_CNTL_FORCE_DOWNLOAD_BOOT) };
        }
    }

    // SAFETY: no preconditions; does not return.
    unsafe { sys::esp_restart() };
}
