//! Runs the composite USB device: starts it, and falls back to safe mode (a
//! restart that leaves USB on USB-Serial-JTAG) when the link cannot be
//! trusted to carry a `Reboot`, or when the host asks for it by setting the CDC
//! port to 1200 baud (which needs neither the serving thread nor device-link).
//! The rules are host-tested in
//! [`boot_guard::UsbWatchdog`].
//!
//! The watchdog thread takes no lock and only reads counters and flags from the
//! shim, so a wedged link cannot wedge it: the thread serving the link publishes
//! the rest through [`beat`].

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use boot_guard::{LinkStatus, UsbWatchdog};
use esp_idf_svc::sys;

use super::framed_log::SharedUsbLink;
use super::{boot_guard as boot_record, usb_otg_ffi};

/// Also give up when the host stops talking, see [`UsbWatchdog::new`].
const HOST_DEADMAN: bool = cfg!(feature = "usb-otg-deadman");

static BUS_RESETS: AtomicU32 = AtomicU32::new(0);
static MOUNTED: AtomicBool = AtomicBool::new(false);
static RX_BEATS: AtomicU32 = AtomicU32::new(0);
static HOST_FRAMES: AtomicU32 = AtomicU32::new(0);

/// Call on every pass of the thread serving the link.
pub fn beat(link: &SharedUsbLink) {
    {
        // Keeps these calls from racing `stop`.
        let _link = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        BUS_RESETS.store(usb_otg_ffi::bus_reset_count(), Ordering::SeqCst);
        MOUNTED.store(usb_otg_ffi::mounted(), Ordering::SeqCst);
        usb_otg_ffi::task_ping();
    }
    RX_BEATS.fetch_add(1, Ordering::SeqCst);
}

/// Call for every device-link frame received.
pub fn host_frame() {
    HOST_FRAMES.fetch_add(1, Ordering::SeqCst);
}

/// Switches to the composite device. Restarts into safe mode if that fails,
/// or later if the watchdog gives up on the link.
///
/// # Panics
///
/// Panics if the watchdog thread cannot be spawned; repeated panics end in
/// safe mode.
pub fn start(link: &SharedUsbLink) {
    // Armed before the switch, so a hang inside it is covered too.
    std::thread::Builder::new()
        .name("usb-watchdog".into())
        .stack_size(4 * 1024)
        .spawn(watch)
        .expect("failed to spawn the USB watchdog thread");

    let started = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner).start_composite();
    if !started {
        log::error!("usb: the composite device did not start, restarting into safe mode");
        restart_into_safe_mode();
    }
}

/// Tears the composite device down and hands the PHY back.
pub fn stop(link: &SharedUsbLink) {
    link.lock().unwrap_or_else(std::sync::PoisonError::into_inner).stop_composite();
}

fn watch() {
    super::mem_report::register_thread("usb-watchdog");
    let started = Instant::now();
    let mut watchdog = UsbWatchdog::new(HOST_DEADMAN);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let status = LinkStatus {
            bus_resets: BUS_RESETS.load(Ordering::SeqCst),
            mounted: MOUNTED.load(Ordering::SeqCst),
            rx_beats: RX_BEATS.load(Ordering::SeqCst),
            host_frames: HOST_FRAMES.load(Ordering::SeqCst),
            task_beats: usb_otg_ffi::task_beats(),
            safe_mode_touched: usb_otg_ffi::safe_mode_touched(),
        };
        // Not logged: the log goes through the link that just failed.
        if watchdog.check(started.elapsed(), status).is_some() {
            restart_into_safe_mode();
        }
    }
}

fn restart_into_safe_mode() -> ! {
    boot_record::request_safe_mode();
    // SAFETY: no preconditions; does not return. The next boot hands the PHY
    // back before doing anything else.
    unsafe { sys::esp_restart() }
}
