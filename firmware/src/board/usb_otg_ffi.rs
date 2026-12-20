//! Hand-written declarations for the composite USB shim
//! (`firmware/components/bhk_usb`, see `bhk_usb.h` for the contracts),
//! gated behind the off-by-default `usb-otg` feature. Hand-written so that
//! bindgen never sees a `TinyUSB` header (esp-rs/esp-idf-sys#377). Keep in
//! step with `bhk_usb.h`; nothing checks the signatures.

extern "C" {
    fn bhk_usb_start() -> bool;
    fn bhk_usb_stop_to_jtag();
    fn bhk_usb_mounted() -> bool;
    fn bhk_usb_suspended() -> bool;
    fn bhk_usb_bus_reset_count() -> u32;
    fn bhk_usb_cdc_read(buf: *mut u8, len: usize) -> usize;
    fn bhk_usb_cdc_write(buf: *const u8, len: usize, timeout_ms: u32) -> usize;
    fn bhk_usb_hid_recv(buf64: *mut u8, timeout_ms: u32) -> bool;
    fn bhk_usb_hid_send(buf64: *const u8, timeout_ms: u32) -> bool;
}

/// Hands the pins back to USB-Serial-JTAG, stopping the composite device first
/// if it runs. No other shim call may be in flight.
pub fn stop_to_jtag() {
    // SAFETY: the caller keeps other shim calls out; see `bhk_usb.h`.
    unsafe { bhk_usb_stop_to_jtag() };
}

pub fn start() -> bool {
    // SAFETY: no preconditions; refuses a second start.
    unsafe { bhk_usb_start() }
}

pub fn mounted() -> bool {
    // SAFETY: no preconditions.
    unsafe { bhk_usb_mounted() }
}

pub fn suspended() -> bool {
    // SAFETY: no preconditions.
    unsafe { bhk_usb_suspended() }
}

pub fn bus_reset_count() -> u32 {
    // SAFETY: no preconditions.
    unsafe { bhk_usb_bus_reset_count() }
}

pub fn cdc_read(buf: &mut [u8]) -> usize {
    // SAFETY: the shim writes at most `buf.len()` bytes into `buf`.
    unsafe { bhk_usb_cdc_read(buf.as_mut_ptr(), buf.len()) }
}

/// One writer at a time.
pub fn cdc_write(bytes: &[u8], timeout_ms: u32) -> usize {
    // SAFETY: the shim only reads `bytes.len()` bytes from `bytes`.
    unsafe { bhk_usb_cdc_write(bytes.as_ptr(), bytes.len(), timeout_ms) }
}

/// Waits for a FIDO HID output report.
pub fn hid_recv(report: &mut [u8; 64], timeout_ms: u32) -> bool {
    // SAFETY: the shim writes `BHK_USB_HID_REPORT_SIZE` (64) bytes.
    unsafe { bhk_usb_hid_recv(report.as_mut_ptr(), timeout_ms) }
}

/// Queues a FIDO HID input report.
pub fn hid_send(report: &[u8; 64], timeout_ms: u32) -> bool {
    // SAFETY: the shim reads `BHK_USB_HID_REPORT_SIZE` (64) bytes.
    unsafe { bhk_usb_hid_send(report.as_ptr(), timeout_ms) }
}
