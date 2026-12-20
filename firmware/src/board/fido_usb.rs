//! `CTAPHID` over the composite device's FIDO HID interface: one thread
//! between the shim's report queues and the shared authenticator.
//!
//! The link lock is held around the shim calls that must not race the PHY
//! hand-back ([`UsbLink::stop_composite`](super::UsbLink::stop_composite)),
//! and never together with the authenticator's.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bhk_core::fido::now_ms;
use fido_core::ctaphid::{Ctaphid, Report, REPORT_LEN};

use super::framed_log::SharedUsbLink;
use super::platform::BoardFido;
use super::usb_otg_ffi;

/// Signing and the NVS write of an assertion without user presence run here.
const STACK_BYTES: usize = 24 * 1024;
/// How long to wait for a report before advancing timeouts and keepalives.
const RECV_WAIT_MS: u32 = 10;
/// A host that takes longer than this for one report has stopped reading.
const SEND_DEADLINE: Duration = Duration::from_secs(1);

/// Starts serving; idle until the composite device runs. A failure is logged
/// and leaves the device without USB FIDO, but still reachable over CDC.
pub fn spawn(authenticator: BoardFido, link: SharedUsbLink) {
    let spawned = std::thread::Builder::new()
        .name("fido-usb".into())
        .stack_size(STACK_BYTES)
        .spawn(move || serve(&authenticator, &link));
    if let Err(e) = spawned {
        log::error!("fido: failed to spawn the USB thread: {e}");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn serve(authenticator: &BoardFido, link: &SharedUsbLink) -> ! {
    super::mem_report::register_thread("fido-usb");
    let mut hid = Ctaphid::new();
    let mut report: Report = [0; REPORT_LEN];
    let mut seen_resets = 0;
    loop {
        // Only reads the report queue, which is never deleted.
        let received = usb_otg_ffi::hid_recv(&mut report, RECV_WAIT_MS);
        let (mounted, resets) = {
            let _link = lock(link);
            // Unplugged looks like suspended: there is no VBUS sensing.
            (usb_otg_ffi::mounted() && !usb_otg_ffi::suspended(), usb_otg_ffi::bus_reset_count())
        };

        let timing = {
            let mut auth = lock(authenticator);
            let now = now_ms();
            // The host that asked is gone: nobody may approve its request.
            if !mounted || resets != seen_resets {
                hid.disconnect(&mut auth, now);
                seen_resets = resets;
            }
            auth.set_usb_mounted(mounted);
            if received && mounted {
                hid.feed(&mut auth, &report, now);
            }
            hid.tick(&mut auth, now);
            auth.take_timing()
        };
        if let Some(t) = timing {
            log::info!(
                "fido: {} key={} ms sign={} ms",
                t.operation,
                t.key_us / 1000,
                t.sign_us / 1000
            );
        }

        while let Some(input) = hid.poll() {
            if !send(link, &input) {
                log::warn!("fido: the host stopped reading, dropping the response");
                while hid.poll().is_some() {}
            }
        }

        if !mounted {
            // `hid_recv` returns at once while the device is not running.
            std::thread::sleep(Duration::from_millis(u64::from(RECV_WAIT_MS)));
        }
    }
}

/// Queues one input report, waiting for room without holding the link lock.
fn send(link: &SharedUsbLink, report: &Report) -> bool {
    let deadline = Instant::now() + SEND_DEADLINE;
    loop {
        {
            let _link = lock(link);
            if !usb_otg_ffi::mounted() {
                return false;
            }
            if usb_otg_ffi::hid_send(report, 0) {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
