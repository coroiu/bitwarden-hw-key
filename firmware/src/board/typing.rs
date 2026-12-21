//! [`KeyboardOutput`] for the T-Embed: the USB and BLE keyboards behind
//! [`kbd_router`], which owns the transport rule and the typing worker. This
//! module supplies the USB report sink and the thread.

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest, OutputTransport, UsbKbdState};
use esp32_nimble::BLEError;
use hid_keymap::typist::SendError;
use hid_keymap::HidReport;
use kbd_router::{ReportSink, Router};

use super::ble_keyboard::{BleHidKeyboard, BleSink};
use super::framed_log::SharedUsbLink;

/// The USB keyboard interface of the composite device. Without one (safe mode,
/// or a build without `usb-otg`) it is never a target.
#[derive(Clone)]
pub struct UsbSink {
    #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
    link: Option<SharedUsbLink>,
}

#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
mod usb {
    use std::sync::PoisonError;
    use std::time::{Duration, Instant};

    use super::{HidReport, ReportSink, SendError, UsbKbdState, UsbSink};
    use crate::board::usb_otg_ffi;

    /// How long one report may wait for the host to read the one before.
    const SEND_DEADLINE: Duration = Duration::from_millis(100);
    /// One scheduler tick: a shorter sleep would busy-wait.
    const SEND_POLL: Duration = Duration::from_millis(10);

    impl ReportSink for UsbSink {
        fn generation(&self) -> u32 {
            usb_otg_ffi::bus_reset_count()
        }

        fn alive(&self, generation: u32) -> bool {
            self.generation() == generation && kbd_router::UsbSink::state(self).usable()
        }

        /// The link lock is taken per attempt, never across the wait, so it
        /// cannot race `stop_composite` nor stall the logger and FIDO. Nothing
        /// here may log while holding it.
        fn send(&self, report: &HidReport) -> Result<(), SendError> {
            let link = self.link.as_ref().ok_or(SendError)?;
            let bytes = report.to_bytes();
            let deadline = Instant::now() + SEND_DEADLINE;
            loop {
                {
                    let _link = link.lock().unwrap_or_else(PoisonError::into_inner);
                    if !usb_otg_ffi::mounted() || usb_otg_ffi::suspended() {
                        return Err(SendError);
                    }
                    if usb_otg_ffi::kbd_send(&bytes) {
                        return Ok(());
                    }
                }
                if Instant::now() >= deadline {
                    return Err(SendError);
                }
                std::thread::sleep(SEND_POLL);
            }
        }
    }

    impl kbd_router::UsbSink for UsbSink {
        /// Reads flags only, so no lock: this runs every frame.
        fn state(&self) -> UsbKbdState {
            if self.link.is_none() {
                return UsbKbdState::default();
            }
            UsbKbdState {
                keyboard_present: usb_otg_ffi::kbd_present(),
                mounted: usb_otg_ffi::mounted(),
                suspended: usb_otg_ffi::suspended(),
            }
        }
    }
}

#[cfg(not(all(feature = "usb-otg", not(feature = "usb-link-echo"))))]
mod no_usb {
    use super::{HidReport, ReportSink, SendError, UsbKbdState, UsbSink};

    impl ReportSink for UsbSink {
        fn generation(&self) -> u32 {
            0
        }
        fn alive(&self, _: u32) -> bool {
            false
        }
        fn send(&self, _: &HidReport) -> Result<(), SendError> {
            Err(SendError)
        }
    }

    impl kbd_router::UsbSink for UsbSink {
        fn state(&self) -> UsbKbdState {
            UsbKbdState::default()
        }
    }
}

pub struct BoardKeyboard {
    router: Router<UsbSink, BleSink>,
    ble: BleHidKeyboard,
}

impl BoardKeyboard {
    /// Brings BLE up if `ble_allowed` and `bluetooth_on`, and spawns the typing
    /// thread. `usb_link` is the serial link that may become composite USB.
    ///
    /// # Errors
    ///
    /// [`BLEError`] if `NimBLE` does not come up.
    ///
    /// # Panics
    ///
    /// Panics if the typing thread cannot be spawned.
    pub fn new(ble_allowed: bool, bluetooth_on: bool, usb_link: Option<SharedUsbLink>) -> Result<Self, BLEError> {
        let ble = BleHidKeyboard::new(ble_allowed, bluetooth_on)?;
        #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
        let usb = UsbSink { link: usb_link };
        #[cfg(not(all(feature = "usb-otg", not(feature = "usb-link-echo"))))]
        let usb = {
            drop(usb_link);
            UsbSink {}
        };
        let (router, worker) = kbd_router::new(usb, ble.sink());
        std::thread::Builder::new()
            .name("hid-typing".into())
            .stack_size(16 * 1024)
            .spawn(move || {
                super::mem_report::register_thread("hid-typing");
                worker.run(|ms| std::thread::sleep(std::time::Duration::from_millis(u64::from(ms.max(10)))));
            })
            .expect("failed to spawn the typing thread");
        Ok(Self { router, ble })
    }
}

impl KeyboardOutput for BoardKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        match self.router.enqueue(request) {
            Ok(transport) => {
                log::info!("typing over {}", transport.label());
                true
            }
            Err(why) => {
                log::warn!("typing refused: {why:?}");
                false
            }
        }
    }

    fn link_state(&self) -> HidLinkState {
        self.router.link_state()
    }

    fn set_bluetooth(&mut self, on: bool) -> bool {
        self.ble.set_bluetooth(on)
    }

    fn transport(&self) -> Option<OutputTransport> {
        self.router.transport()
    }
}
