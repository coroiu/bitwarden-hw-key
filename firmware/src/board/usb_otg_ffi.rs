//! Hand-written declarations for the composite USB shim
//! (`firmware/components/bhk_usb`, see `bhk_usb.h` for the contracts),
//! gated behind the off-by-default `usb-otg` feature. Hand-written so that
//! bindgen never sees a `TinyUSB` header (esp-rs/esp-idf-sys#377). Keep in
//! step with `bhk_usb.h`; nothing checks the signatures.
//!
//! Only `usb-otg-spike` starts the device; [`keep_linked`] makes the linker
//! resolve the rest, so that a `usb-otg` build proves the component links.

extern "C" {
    fn bhk_usb_start() -> bool;
    fn bhk_usb_stop_to_jtag();
    fn bhk_usb_mounted() -> bool;
    fn bhk_usb_bus_reset_count() -> u32;
    fn bhk_usb_cdc_read(buf: *mut u8, len: usize) -> usize;
    fn bhk_usb_cdc_write(buf: *const u8, len: usize, timeout_ms: u32) -> usize;
    fn bhk_usb_cdc_dtr() -> bool;
    fn bhk_usb_hid_recv(buf64: *mut u8, timeout_ms: u32) -> bool;
    fn bhk_usb_hid_send(buf64: *const u8, timeout_ms: u32) -> bool;
}

/// Puts a reference to every shim function into the binary without calling
/// any of them.
pub fn keep_linked() {
    std::hint::black_box((
        bhk_usb_start as unsafe extern "C" fn() -> bool,
        bhk_usb_stop_to_jtag as unsafe extern "C" fn(),
        bhk_usb_mounted as unsafe extern "C" fn() -> bool,
        bhk_usb_bus_reset_count as unsafe extern "C" fn() -> u32,
        bhk_usb_cdc_read as unsafe extern "C" fn(*mut u8, usize) -> usize,
        bhk_usb_cdc_write as unsafe extern "C" fn(*const u8, usize, u32) -> usize,
        bhk_usb_cdc_dtr as unsafe extern "C" fn() -> bool,
        bhk_usb_hid_recv as unsafe extern "C" fn(*mut u8, u32) -> bool,
        bhk_usb_hid_send as unsafe extern "C" fn(*const u8, u32) -> bool,
    ));
}

/// Hands the pins back to USB-Serial-JTAG, stopping the composite device first
/// if it runs. No other shim call may be in flight.
pub fn stop_to_jtag() {
    // SAFETY: the caller keeps other shim calls out; see `bhk_usb.h`.
    unsafe { bhk_usb_stop_to_jtag() };
}

#[cfg(feature = "usb-otg-spike")]
pub fn start() -> bool {
    // SAFETY: no preconditions; refuses a second start.
    unsafe { bhk_usb_start() }
}

#[cfg(feature = "usb-otg-spike")]
pub fn mounted() -> bool {
    // SAFETY: no preconditions.
    unsafe { bhk_usb_mounted() }
}

#[cfg(feature = "usb-otg-spike")]
pub fn cdc_read(buf: &mut [u8]) -> usize {
    // SAFETY: the shim writes at most `buf.len()` bytes into `buf`.
    unsafe { bhk_usb_cdc_read(buf.as_mut_ptr(), buf.len()) }
}

/// One writer at a time.
#[cfg(feature = "usb-otg-spike")]
pub fn cdc_write(bytes: &[u8], timeout_ms: u32) -> usize {
    // SAFETY: the shim only reads `bytes.len()` bytes from `bytes`.
    unsafe { bhk_usb_cdc_write(bytes.as_ptr(), bytes.len(), timeout_ms) }
}
