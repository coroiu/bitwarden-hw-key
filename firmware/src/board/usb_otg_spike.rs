//! SPIKE (bead ai-bitwarden-hw-key-qqo.7, feature `usb-otg-spike`): runs the
//! device-link router over the composite device's CDC interface, with enough
//! escape hatches to get back to USB-Serial-JTAG without touching the board.
//! Throwaway: bead M3-30 replaces it with a real link type.
//!
//! Every call into the shim made through this module happens while the caller
//! holds the [`SharedUsbLink`] lock, which is what keeps `stop` from racing a
//! read or a write.

use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use esp_idf_svc::sys;

use super::framed_log::SharedUsbLink;
use super::{boot_guard, usb_otg_ffi};

/// Set while the serial link is carried by CDC.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Set from boot until `start` on a composite boot.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Set by every device-link frame received over CDC.
static HOST_SEEN: AtomicBool = AtomicBool::new(false);

/// Seconds after `start` within which the host must have sent a frame.
const FIRST_FRAME_SECS: u32 = 60;
/// Seconds of silence after that before giving up on CDC.
const IDLE_SECS: u32 = 600;
/// Uptime of each deliberate panic once the crash loop is armed.
const PANIC_AFTER: Duration = Duration::from_secs(20);

const ARMED: u32 = 0x5350_414E;

#[link_section = ".rtc_noinit.usb_spike"]
static mut SPIKE_PANIC: MaybeUninit<u32> = MaybeUninit::uninit();

fn spike_panic_armed() -> bool {
    // SAFETY: any bit pattern is a valid `u32`; volatile, single word.
    unsafe { std::ptr::addr_of!(SPIKE_PANIC).cast::<u32>().read_volatile() == ARMED }
}

fn set_spike_panic(value: u32) {
    // SAFETY: a single aligned word in RTC memory that only this module uses.
    unsafe { std::ptr::addr_of_mut!(SPIKE_PANIC).cast::<u32>().write_volatile(value) };
}

/// Makes the next composite boots panic, until safe mode is reached.
pub fn arm_crash_loop() {
    set_spike_panic(ARMED);
}

/// Call when this boot is in safe mode.
pub fn disarm_crash_loop() {
    set_spike_panic(0);
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Leaves USB-Serial-JTAG unread until `start`, so that a reply always means
/// the CDC link works.
pub fn expect_composite() {
    PENDING.store(true, Ordering::SeqCst);
}

pub fn pending() -> bool {
    PENDING.load(Ordering::SeqCst)
}

pub fn host_seen() {
    HOST_SEEN.store(true, Ordering::SeqCst);
}

/// Switches the PHY to USB-OTG and moves the serial link to CDC. Restarts into
/// safe mode if that fails, or later if the host goes quiet.
pub fn start(link: &SharedUsbLink) {
    // Armed before the switch, so a hang inside it is covered too.
    spawn("usb-deadman", || {
        let mut limit = FIRST_FRAME_SECS;
        let mut silent = 0;
        while silent < limit {
            std::thread::sleep(Duration::from_secs(1));
            if HOST_SEEN.swap(false, Ordering::SeqCst) {
                silent = 0;
                limit = IDLE_SECS;
            } else {
                silent += 1;
            }
        }
        boot_guard::request_safe_mode();
        // SAFETY: no preconditions; does not return. The next boot hands the
        // PHY back before doing anything else.
        unsafe { sys::esp_restart() };
    });

    let started = {
        let _link = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let started = usb_otg_ffi::start();
        ACTIVE.store(started, Ordering::SeqCst);
        PENDING.store(false, Ordering::SeqCst);
        started
    };
    if !started {
        boot_guard::request_safe_mode();
        // SAFETY: no preconditions; does not return.
        unsafe { sys::esp_restart() };
    }

    if spike_panic_armed() {
        spawn("usb-spike-panic", || {
            std::thread::sleep(PANIC_AFTER);
            panic!("usb-otg-spike: deliberate panic");
        });
    }
}

/// Tears the composite device down and hands the PHY back.
pub fn stop(link: &SharedUsbLink) {
    let _link = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    ACTIVE.store(false, Ordering::SeqCst);
    usb_otg_ffi::stop_to_jtag();
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(4 * 1024)
        .spawn(f)
        .expect("failed to spawn a usb spike thread");
}
