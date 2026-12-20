//! The serial link to the host, carried either by the chip's USB-Serial-JTAG
//! or, with `usb-otg`, by the composite device's CDC interface.
//!
//! All CDC calls into the shim go through [`UsbLink`], so holding the
//! [`SharedUsbLink`](super::framed_log::SharedUsbLink) lock keeps them from
//! racing each other and the PHY hand-back.

use esp_idf_hal::delay::TickType_t;
use esp_idf_hal::sys::EspError;

use super::usb_serial_link::UsbSerialJtagLink;
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
use super::usb_otg_ffi;

#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Jtag,
    /// A composite boot before the PHY switch. USB-Serial-JTAG is written but
    /// not read, so that a reply always means the CDC link works.
    Held,
    Cdc,
}

/// The USB-Serial-JTAG driver stays installed on every route.
pub struct UsbLink<'d> {
    jtag: UsbSerialJtagLink<'d>,
    #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
    route: Route,
}

impl<'d> UsbLink<'d> {
    #[must_use]
    pub fn new(jtag: UsbSerialJtagLink<'d>) -> Self {
        Self {
            jtag,
            #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
            route: Route::Jtag,
        }
    }

    /// See [`UsbSerialJtagLink::read_nonblocking`].
    pub fn read_nonblocking(&mut self, buf: &mut [u8]) -> Result<usize, EspError> {
        #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
        match self.route {
            Route::Jtag => {}
            Route::Held => return Ok(0),
            Route::Cdc => return Ok(usb_otg_ffi::cdc_read(buf)),
        }
        self.jtag.read_nonblocking(buf)
    }

    /// See [`UsbSerialJtagLink::write_timeout`].
    pub fn write_timeout(&mut self, bytes: &[u8], timeout: TickType_t) -> Result<usize, EspError> {
        #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
        if self.route == Route::Cdc {
            let ms = u64::from(timeout) * 1000 / u64::from(esp_idf_hal::sys::configTICK_RATE_HZ);
            return Ok(usb_otg_ffi::cdc_write(bytes, u32::try_from(ms).unwrap_or(u32::MAX)));
        }
        self.jtag.write_timeout(bytes, timeout)
    }

    /// Whether a host is there.
    pub fn is_connected(&self) -> bool {
        #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
        if self.route == Route::Cdc {
            // A charger never resets the bus; an unplugged cable suspends it.
            return usb_otg_ffi::bus_reset_count() > 0 && !usb_otg_ffi::suspended();
        }
        self.jtag.is_connected()
    }

    /// See [`UsbSerialJtagLink::write`].
    #[cfg(feature = "usb-link-echo")]
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, EspError> {
        self.jtag.write(bytes)
    }

    /// Stops reading USB-Serial-JTAG ahead of [`Self::start_composite`].
    #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
    pub fn hold_for_composite(&mut self) {
        self.route = Route::Held;
    }

    /// Switches the PHY to USB-OTG and moves the link to CDC. On failure the
    /// PHY stays on USB-Serial-JTAG.
    #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
    pub fn start_composite(&mut self) -> bool {
        // Keyboard interface hard-wired on; a Settings toggle comes later.
        let started = usb_otg_ffi::start(true);
        self.route = if started { Route::Cdc } else { Route::Jtag };
        started
    }

    /// Tears the composite device down, if it runs, and hands the PHY back.
    #[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
    pub fn stop_composite(&mut self) {
        self.route = Route::Jtag;
        usb_otg_ffi::stop_to_jtag();
    }
}
