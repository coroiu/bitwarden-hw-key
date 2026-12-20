//! Hand-written declarations for the composite USB shim
//! (`firmware/components/bhk_usb`, see `bhk_usb.h` for the contracts),
//! gated behind the off-by-default `usb-otg` feature. Hand-written so that
//! bindgen never sees a `TinyUSB` header (esp-rs/esp-idf-sys#377). Keep in
//! step with `bhk_usb.h`; nothing checks the signatures.
//!
//! Nothing calls the shim yet: [`keep_linked`] only makes the linker resolve
//! it, so that a `usb-otg` build proves the component links.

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
