//! USB identifiers the device enumerates with, shared by firmware and host
//! tools so both sides agree on what to look for.

/// Espressif's USB vendor ID.
pub const ESPRESSIF_VID: u16 = 0x303A;

/// Product ID of the ESP32-S3's built-in USB-Serial-JTAG peripheral (fixed by
/// the chip).
pub const USJ_PID: u16 = 0x1001;

/// Product ID of the composite CDC-ACM + FIDO HID device, following the
/// `TinyUSB` CDC+HID PID map convention.
///
/// This is a proof-of-concept test PID, not one allocated to this product. It
/// must be replaced before the device is distributed.
pub const COMPOSITE_PID: u16 = 0x4005;

/// Setting the composite device's CDC port to this baud rate restarts it in
/// safe mode. Host tools must never open a port at this rate.
///
/// Duplicated as `BHK_USB_SAFE_MODE_BAUD` in the firmware's `bhk_usb.c`.
pub const SAFE_MODE_TOUCH_BAUD: u32 = 1200;
