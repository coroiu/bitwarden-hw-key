// Composite USB device (CDC-ACM + FIDO HID) on the ESP32-S3 USB-OTG
// peripheral. Plain C types only: the Rust side declares these functions by
// hand (firmware/src/board/usb_otg_ffi.rs), so bindgen never sees a TinyUSB
// header. Keep the two files in step.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define BHK_USB_HID_REPORT_SIZE 64

// Switches the internal PHY from USB-Serial-JTAG to USB-OTG and starts the
// device. Returns false if it could not be started (the PHY is then back on
// USB-Serial-JTAG), or if it is already running.
bool bhk_usb_start(void);

// Disconnects, stops TinyUSB, deletes the OTG PHY and hands the pins back to
// USB-Serial-JTAG. No other bhk_usb call may be in flight. Meant to be
// followed by a restart.
void bhk_usb_stop_to_jtag(void);

// True while the host has the device configured.
bool bhk_usb_mounted(void);

// True while the bus is suspended: the host sleeps, or the cable is out.
bool bhk_usb_suspended(void);

// Number of USB bus resets seen since bhk_usb_start.
uint32_t bhk_usb_bus_reset_count(void);

// Asks the TinyUSB task for a sign of life, at most once a second and with at
// most one question outstanding. Call from one thread only. It can block if
// that task is stuck and its event queue full.
void bhk_usb_task_ping(void);

// Number of pings the TinyUSB task has answered since bhk_usb_start.
uint32_t bhk_usb_task_beats(void);

// True once the host has set the CDC port to 1200 baud, the request to restart
// in safe mode.
bool bhk_usb_safe_mode_touched(void);

// Non-blocking read from the CDC interface. Returns the number of bytes read.
size_t bhk_usb_cdc_read(uint8_t *buf, size_t len);

// Writes to the CDC interface, waiting up to timeout_ms for FIFO space.
// Returns the number of bytes accepted. One writer at a time.
size_t bhk_usb_cdc_write(const uint8_t *buf, size_t len, uint32_t timeout_ms);

// True while the host has the CDC port open (DTR set).
bool bhk_usb_cdc_dtr(void);

// Waits up to timeout_ms for a FIDO HID output report (host to device).
// buf64 must hold BHK_USB_HID_REPORT_SIZE bytes.
bool bhk_usb_hid_recv(uint8_t *buf64, uint32_t timeout_ms);

// Queues a FIDO HID input report (device to host), waiting up to timeout_ms
// for queue space. buf64 must hold BHK_USB_HID_REPORT_SIZE bytes.
bool bhk_usb_hid_send(const uint8_t *buf64, uint32_t timeout_ms);
