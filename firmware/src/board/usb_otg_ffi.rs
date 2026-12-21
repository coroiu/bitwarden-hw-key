//! Hand-written declarations for the composite USB shim
//! (`firmware/components/bhk_usb`, see `bhk_usb.h` for the contracts),
//! behind the `usb-otg` feature (on by default). Hand-written so that
//! bindgen never sees a `TinyUSB` header (esp-rs/esp-idf-sys#377). Keep in
//! step with `bhk_usb.h`; nothing checks the signatures.

extern "C" {
    fn bhk_usb_start(keyboard: bool) -> bool;
    fn bhk_usb_kbd_send(report8: *const u8) -> bool;
    fn bhk_usb_kbd_leds() -> u8;
    fn bhk_usb_kbd_present() -> bool;
    fn bhk_usb_stop_to_jtag();
    fn bhk_usb_mounted() -> bool;
    fn bhk_usb_suspended() -> bool;
    fn bhk_usb_bus_reset_count() -> u32;
    fn bhk_usb_task_ping();
    fn bhk_usb_task_beats() -> u32;
    fn bhk_usb_safe_mode_touched() -> bool;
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

/// Starts the composite device; `keyboard` adds the boot keyboard interface
/// to the configuration.
pub fn start(keyboard: bool) -> bool {
    // SAFETY: no preconditions; refuses a second start.
    unsafe { bhk_usb_start(keyboard) }
}

/// Queues one keyboard input report if the endpoint is free; never waits. One
/// caller thread only, holding the link lock.
pub fn kbd_send(report: &[u8; 8]) -> bool {
    // SAFETY: the shim reads 8 bytes and copies them before returning.
    unsafe { bhk_usb_kbd_send(report.as_ptr()) }
}

/// Last LED byte the host set on the keyboard interface (Caps Lock is bit 1).
// Not read yet: the Caps Lock guard is deferred.
#[allow(dead_code)]
pub fn kbd_leds() -> u8 {
    // SAFETY: no preconditions; reads a byte.
    unsafe { bhk_usb_kbd_leds() }
}

/// True while running with the keyboard interface in the configuration.
pub fn kbd_present() -> bool {
    // SAFETY: no preconditions; reads flags.
    unsafe { bhk_usb_kbd_present() }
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

/// One caller thread only; see `bhk_usb.h`.
pub fn task_ping() {
    // SAFETY: the caller is the only thread that pings.
    unsafe { bhk_usb_task_ping() };
}

pub fn task_beats() -> u32 {
    // SAFETY: no preconditions; reads a counter.
    unsafe { bhk_usb_task_beats() }
}

pub fn safe_mode_touched() -> bool {
    // SAFETY: no preconditions; reads a flag.
    unsafe { bhk_usb_safe_mode_touched() }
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
