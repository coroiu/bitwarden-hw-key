//! Raw byte transport over the ESP32-S3's dedicated USB-Serial-JTAG
//! peripheral (fixed pins GPIO19/GPIO20), for WS2 of epic
//! `ai-bitwarden-hw-key-2ox` (M1.5 Phase 2: USB-serial vault sync).
//!
//! # A safe HAL wrapper DOES exist -- correcting the WS2 dispatch assumption
//!
//! The WS2 dispatch (bead `ai-bitwarden-hw-key-2ox.2`) assumed "no known
//! safe esp-idf-hal wrapper exists for `usb_serial_jtag`" and expected raw
//! `esp-idf-svc::sys` FFI (`usb_serial_jtag_driver_install` /
//! `_read_bytes` / `_write_bytes`) to be hand-rolled here. That assumption
//! was WRONG as of `esp-idf-hal` 0.45.2 (confirmed by reading
//! `esp-idf-hal-0.45.2/src/usb_serial.rs` from the local registry cache,
//! `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`): it ships
//! `esp_idf_hal::usb_serial::UsbSerialDriver`, a safe wrapper around
//! exactly those three FFI calls (`driver_install` in `new`,
//! `read_bytes`/`write_bytes` in `read`/`write`, `driver_uninstall` in
//! `Drop`), gated on `#[cfg(esp_idf_soc_usb_serial_jtag_supported)]` (true
//! for ESP32-S3) and exposed as `Peripherals::take()?.usb_serial` plus the
//! fixed `UsbDMinGpio`/`UsbDPlusGpio` type aliases (`Gpio19`/`Gpio20` on
//! `esp32s3`). This module wraps *that* safe HAL type rather than calling
//! `esp-idf-svc::sys` directly -- zero new `unsafe` code needed here, per
//! this crate's "prefer safe abstractions first" standard.
//!
//! # Exclusive ownership
//!
//! [`UsbSerialJtagLink::new`] takes the `USB_SERIAL` peripheral marker
//! (and the two fixed GPIO pins) by value, exactly like every other
//! `board::*` adapter takes its peripherals (see `board_config.rs`'s doc
//! comment on that pattern). `USB_SERIAL` itself only exists as a field of
//! the process-wide [`esp_idf_hal::peripherals::Peripherals::take`]
//! singleton, so it can be handed to at most one caller for the life of
//! the process -- a second attempt to construct a `UsbSerialJtagLink` (or
//! any other consumer of `USB_SERIAL`) fails to *compile* (no second
//! `USB_SERIAL` value exists to pass in), not just fails at runtime. This
//! is the same "consume a marker so it can't be double-installed" pattern
//! the WS2 dispatch asked for, achieved via the type system rather than a
//! bespoke runtime guard.
//!
//! # What this module does NOT do
//!
//! - It does not decide how `main.rs` wires the run loop together (that
//!   wiring -- the RX thread, `SerialSyncReceiver`/`SerialSyncSource`
//!   construction, and the framed logger install -- lives in `main.rs`
//!   itself, WS3b, bead `ai-bitwarden-hw-key-2ox.3`); this module is only
//!   the raw byte transport those pieces are built on top of.
//! - It does not touch the ESP-IDF console / `CONFIG_ESP_CONSOLE_*`
//!   sdkconfig -- that's this bead's own Phase C, gated on Phase B passing
//!   first.
//! - It does not decode `device-link` frames -- it is a raw byte pipe;
//!   `device-link`'s framing is a `WS3b`/Phase-C concern.
//!
//! # Hardware verification status
//!
//! See this bead's (`ai-bitwarden-hw-key-2ox.2`) comments for exactly
//! what has been confirmed on real hardware (the T-Embed CC1101 at
//! `/dev/cu.usbmodem101`) vs. what is still Phase-A "compiles for xtensa,
//! not yet hardware-tested" only. The load-bearing risk this module
//! exists to resolve -- whether installing this driver, and later
//! rerouting the console onto the same peripheral, breaks the
//! flash+monitor dev loop that already uses USB-Serial-JTAG -- is NOT
//! resolved by this file compiling; it is only resolved by the Phase B
//! hardware evidence.

use esp_idf_hal::delay::{TickType_t, NON_BLOCK};
use esp_idf_hal::gpio::{Gpio19, Gpio20};
use esp_idf_hal::peripheral::Peripheral;
use esp_idf_hal::sys::EspError;
use esp_idf_hal::usb_serial::{UsbSerialConfig, UsbSerialDriver, USB_SERIAL};

/// The underlying `esp_idf_hal::usb_serial::config::Config::new()` default
/// (`tx_buffer_size: 256`) is tiny relative to a `FramebufferData`
/// sequence's ~100KB total payload (bead ai-bitwarden-hw-key-2ox.5's WS5
/// agent verify-seam). Raised here (applies to every `UsbSerialJtagLink`,
/// not just the capture path) purely to reduce how often a write has to
/// wait for the ring buffer to drain at all -- it does NOT by itself make
/// blocking-forever safe; callers pushing large payloads still must use
/// [`UsbSerialJtagLink::write_timeout`] in a lock-releasing retry loop
/// rather than [`UsbSerialJtagLink::write`] (see that method's doc
/// comment for why: a `BLOCK`-timeout write held across `SharedUsbLink`'s
/// lock froze the whole device on real hardware once payloads exceeded
/// this buffer by two orders of magnitude).
const TX_BUFFER_SIZE: usize = 2048;

/// Same rationale as [`TX_BUFFER_SIZE`], for the RECEIVE direction.
/// `esp_idf_hal::usb_serial::config::Config::new()`'s default
/// `rx_buffer_size` is also only 256 bytes -- far smaller than one
/// `device_link`-framed `SyncChunk` (`web_companion::transport::
/// SYNC_CHUNK_LEN` is 1024 bytes of payload alone, before framing
/// overhead), let alone a whole `SyncBegin`/`SyncChunk*`/`SyncEnd`
/// sequence for a real vault.
///
/// Investigating `ai-bitwarden-hw-key-1u9` (web-companion -> real T-Embed
/// sync timing out): the host's `UsbSerialTransport::push` writes that
/// entire sequence in one `write_all` call with no pacing, while this
/// device's RX thread (`main.rs::serial_sync_rx_loop`) only drains the
/// USB-Serial-JTAG driver's RX ring buffer once per ~10ms poll tick. At
/// USB speeds, a multi-KB burst can arrive far faster than a 256-byte
/// ring buffer can be drained at that cadence -- the ESP-IDF driver drops
/// whatever doesn't fit once the ring buffer is full, corrupting the byte
/// stream `device_link::Decoder` sees. Depending on exactly where the
/// drop lands, that shows up as a `SyncEnd` CRC mismatch, a `SyncEnd` that
/// never resolves into a valid frame at all (silently absorbed as
/// framing-layer noise -- see `Decoder`'s module docs), or the device's
/// own `DEFAULT_SYNC_TIMEOUT` firing with nothing coherent to reply to.
/// This is a HYPOTHESIS pending real-hardware confirmation (see the bead),
/// not a confirmed root cause -- but it is a real, load-bearing constraint
/// regardless: a 256-byte RX ring buffer being drained only every 10ms
/// cannot keep up with an unpaced multi-KB USB burst under ANY reasonable
/// framing scheme. Raised well past `SYNC_CHUNK_LEN` plus framing overhead
/// so a single chunk (the largest atomic unit the host writes before the
/// RX thread gets another chance to drain) fits with room to spare even
/// if a tick is briefly delayed.
const RX_BUFFER_SIZE: usize = 4096;

/// A non-blocking-read, blocking-write byte transport over the ESP32-S3's
/// native USB-Serial-JTAG peripheral.
///
/// Wraps `esp_idf_hal::usb_serial::UsbSerialDriver` (see this module's
/// doc comment for why a hand-rolled FFI wrapper was NOT needed). The
/// lifetime parameter mirrors `UsbSerialDriver<'d>`'s own borrow of the
/// peripheral.
///
/// Constructed by both `main.rs`'s `#[cfg(feature = "usb-link-echo")]`
/// harness (WS2 Phase B) and, since WS3b (bead ai-bitwarden-hw-key-2ox.3),
/// the true-default build's real serial-sync RX thread wiring.
pub struct UsbSerialJtagLink<'d> {
    driver: UsbSerialDriver<'d>,
}

impl<'d> UsbSerialJtagLink<'d> {
    /// Installs the USB-Serial-JTAG driver and takes ownership of the
    /// peripheral (see this module's doc comment on exclusive ownership).
    ///
    /// `usb_d_minus`/`usb_d_plus` are typed as the exact GPIO pins
    /// `esp-idf-hal` pins to this role on `esp32s3`
    /// (`UsbDMinGpio`/`UsbDPlusGpio` = `Gpio19`/`Gpio20`) so a caller can't
    /// accidentally pass the wrong pins -- there is only one `Gpio19` and
    /// one `Gpio20` value in the whole `Peripherals` singleton.
    ///
    /// # Errors
    ///
    /// Returns `EspError` if the underlying `usb_serial_jtag_driver_install`
    /// ESP-IDF call fails -- for example (UNCONFIRMED, hypothesis only) if
    /// the ESP-IDF console has already claimed this peripheral via
    /// `CONFIG_ESP_CONSOLE_USB_SERIAL_JTAG`. Whether that conflict actually
    /// occurs on this board is exactly what Phase B on real hardware is
    /// for -- do not assume either outcome from reading this comment.
    pub fn new(
        usb_serial: impl Peripheral<P = USB_SERIAL> + 'd,
        usb_d_minus: impl Peripheral<P = Gpio19> + 'd,
        usb_d_plus: impl Peripheral<P = Gpio20> + 'd,
    ) -> Result<Self, EspError> {
        let driver = UsbSerialDriver::new(
            usb_serial,
            usb_d_minus,
            usb_d_plus,
            &UsbSerialConfig::new()
                .tx_buffer_size(TX_BUFFER_SIZE)
                .rx_buffer_size(RX_BUFFER_SIZE),
        )?;
        Ok(Self { driver })
    }

    /// Reads whatever bytes are currently available into `buf`, without
    /// blocking. Returns `Ok(0)` if nothing is available right now (NOT an
    /// error) -- callers must not treat `Ok(0)` as EOF or a fault, unlike
    /// e.g. `std::io::Read`'s convention. This matches
    /// `usb_serial_jtag_read_bytes`'s own `timeout_ticks = 0` behavior,
    /// which `esp_idf_hal::delay::NON_BLOCK` (`0`) selects.
    ///
    /// Safe to call every iteration of a tight poll loop: it never blocks
    /// the caller waiting for host data, which matters for a
    /// display-render-loop-adjacent context where blocking on I/O would
    /// stall rendering (see this crate's real-time render-loop standard).
    pub fn read_nonblocking(&mut self, buf: &mut [u8]) -> Result<usize, EspError> {
        #[cfg(all(feature = "usb-otg-spike", not(feature = "usb-link-echo")))]
        if super::usb_otg_spike::active() {
            return Ok(super::usb_otg_ffi::cdc_read(buf));
        }
        #[cfg(all(feature = "usb-otg-spike", not(feature = "usb-link-echo")))]
        if super::usb_otg_spike::pending() {
            return Ok(0);
        }
        self.driver.read(buf, NON_BLOCK)
    }

    /// Writes `bytes`, blocking (indefinitely, via
    /// `esp_idf_hal::delay::BLOCK`) until the underlying USB-CDC TX buffer
    /// has accepted all of them.
    ///
    /// **Do not call this from anything a real host connection can stall,
    /// including the sync-reply path** -- confirmed on real T-Embed CC1101
    /// hardware (`ai-bitwarden-hw-key-1u9`): `main.rs`'s
    /// `serial_sync_rx_loop` used to reply via this method, and a host that
    /// gave up on a stalled multi-chunk push (its own timeout elapsed, it
    /// stopped reading) left the device permanently unresponsive to even a
    /// trivial `Ping` on every later connection, because this call blocked
    /// forever while holding `SharedUsbLink`'s lock, wedging every other
    /// user of the link (the RX loop's own next read, the framed logger)
    /// too. The RX loop now uses [`Self::write_timeout`] in a
    /// lock-releasing retry loop instead (`main.rs`'s
    /// `write_reply_with_retry`), the same fix already applied to the
    /// framebuffer capture path (bead ai-bitwarden-hw-key-2ox.5) -- see
    /// that fix's doc comment for the general pattern. This method is only
    /// still used by the `usb-link-echo` Phase-B test harness, which has no
    /// real host-can-abandon-mid-transfer scenario to wedge on. Kept
    /// (rather than deleted) for that harness and any future caller that
    /// genuinely wants "block until sent, no partial-write handling" for a
    /// context where stalling this thread has no downstream cost.
    #[cfg_attr(not(feature = "usb-link-echo"), allow(dead_code))]
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, EspError> {
        self.driver.write(bytes, esp_idf_hal::delay::BLOCK)
    }

    /// Writes as many of `bytes` as fit into the TX ring buffer within
    /// `timeout` ticks, returning the number of bytes actually written --
    /// which may be FEWER than `bytes.len()` (see
    /// `usb_serial_jtag_write_bytes`'s own "returns the number of bytes
    /// written" contract). Unlike [`Self::write`], this never blocks
    /// longer than `timeout`.
    ///
    /// **Why this exists** (bead ai-bitwarden-hw-key-2ox.5's on-hardware
    /// finding): the agent verify-seam's `FramebufferData` capture
    /// (`board::remote_verify::capture_handler`) pushes a ~100KB payload
    /// in chunks through this link while holding `SharedUsbLink`'s
    /// `Mutex` for each write -- with [`Self::write`]'s unbounded `BLOCK`
    /// timeout, a chunk larger than the TX ring buffer stalls until the
    /// host drains it, and since the lock is held for the whole stall,
    /// every OTHER user of the same link (the framed logger, a concurrent
    /// sync reply) blocks too, which is indistinguishable from the whole
    /// device hanging -- confirmed on real T-Embed CC1101 hardware.
    /// Callers that need "all bytes eventually sent" must loop on the
    /// remainder themselves, RELEASING the lock between attempts (see
    /// `capture_handler`), so a slow-to-drain host only ever blocks other
    /// link users for at most one `timeout` at a time, never indefinitely.
    ///
    /// # Errors
    ///
    /// Returns `EspError` under the same conditions as [`Self::write`].
    pub fn write_timeout(&mut self, bytes: &[u8], timeout: TickType_t) -> Result<usize, EspError> {
        #[cfg(all(feature = "usb-otg-spike", not(feature = "usb-link-echo")))]
        if super::usb_otg_spike::active() {
            let ms = u64::from(timeout) * 1000 / u64::from(esp_idf_hal::sys::configTICK_RATE_HZ);
            return Ok(super::usb_otg_ffi::cdc_write(bytes, u32::try_from(ms).unwrap_or(u32::MAX)));
        }
        self.driver.write(bytes, timeout)
    }

    /// Whether the USB-CDC host side is currently connected (per
    /// `usb_serial_jtag_is_connected`). Not yet exercised on hardware --
    /// see this module's doc comment on verification status.
    ///
    /// `#[allow(dead_code)]`: only called today by `main.rs`'s
    /// `#[cfg(feature = "usb-link-echo")]` harness's heartbeat log line --
    /// WS3b's serial-sync RX loop (bead ai-bitwarden-hw-key-2ox.3) doesn't
    /// need it (a disconnected host just means `read_nonblocking` keeps
    /// returning `Ok(0)`), so the default build genuinely never calls it.
    #[allow(dead_code)]
    pub fn is_connected(&self) -> bool {
        #[cfg(all(feature = "usb-otg-spike", not(feature = "usb-link-echo")))]
        if super::usb_otg_spike::active() {
            return super::usb_otg_ffi::mounted();
        }
        self.driver.is_connected()
    }
}
