//! A [`log::Log`] sink that frames every log record as a `device_link`
//! `MessageType::Log` message and writes it through a shared
//! [`UsbSerialJtagLink`], instead of letting `log::info!`/`log::error!`
//! calls fall through to ESP-IDF's console (raw text on the same
//! USB-Serial-JTAG byte stream real sync/framebuffer traffic uses).
//!
//! # Why this exists (WS2 Phase C, bead `ai-bitwarden-hw-key-2ox.2`)
//!
//! Phase B's hardware evidence showed exactly the problem this module
//! fixes: with `esp_idf_svc::log::EspLogger::initialize_default()`
//! installed, a captured serial transcript showed ESP-IDF's own
//! ANSI-colored `log::info!` output (e.g. `"\x1b[0;32mI (43119) esp32: rx
//! 19 byte(s)...\x1b[0m"`) landing on the wire directly interleaved with
//! raw application bytes -- fine for a human watching a terminal, but a
//! real host-side `device_link::decoder::Decoder` parsing this stream for
//! framed protocol messages would see that raw text as noise to resync
//! past on every single log line, not just once at boot. Routing our own
//! log output through this sink instead means the ONLY raw (unframed)
//! text a host decoder ever has to resync past is the one-time ESP-IDF
//! ROM/bootloader boot banner that prints before `app_main()` (and this
//! logger) ever runs -- exactly what `decoder.rs`'s "resyncs past leading
//! boot text" design already exists to tolerate.
//!
//! This does NOT touch the native ESP-IDF/C-level console (still routed
//! per `CONFIG_ESP_CONSOLE_USB_SERIAL_JTAG` in the workspace-root
//! `sdkconfig.defaults`) -- boot-time ROM messages and any C-level
//! `ESP_LOGx` output this project doesn't otherwise produce still go out
//! as raw text on the same wire, tolerated by the decoder's resync. What
//! this module changes is specifically the Rust `log` crate's sink: no
//! more `EspLogger`, so no more raw text for *this crate's own*
//! `log::info!`/`log::warn!`/`log::error!` calls.

use crate::board::UsbSerialJtagLink;
use device_link::{encode_frame, MessageType};
use std::sync::{Arc, Mutex};

/// Shared handle to the one [`UsbSerialJtagLink`] instance, so both this
/// logger and any other code that also needs to write to the same
/// underlying driver (e.g. a harness's echo loop) serialize their writes
/// through the same `Mutex` rather than each independently owning (and
/// therefore fighting over) the driver.
///
/// `'static`: satisfied trivially whenever the `UsbSerialJtagLink` was
/// constructed from owned (not borrowed) peripheral values, which is the
/// only way `Peripherals::take()` hands them out.
///
/// Used by both `main.rs`'s `#[cfg(feature = "usb-link-echo")]` harness
/// and, since WS3b (bead ai-bitwarden-hw-key-2ox.3), the true-default
/// build's logger install + serial-sync RX thread, which share this exact
/// handle (there is only one `UsbSerialJtagLink` instance per process --
/// see that module's "Exclusive ownership" doc comment).
///
/// `#[cfg_attr(feature = "demo-seed", allow(dead_code))]`: the `demo-seed`
/// hardware-test aid never installs this logger (see `main.rs`'s doc
/// comment).
#[cfg_attr(feature = "demo-seed", allow(dead_code))]
pub type SharedUsbLink = Arc<Mutex<UsbSerialJtagLink<'static>>>;

/// Installs [`FramedUsbLogger`] as the global `log` sink.
///
/// Leaks a `Box` to get the `&'static dyn Log` `log::set_logger` requires
/// -- deliberate and bounded: exactly one logger is ever installed for
/// the life of the process, the same shape
/// `esp_idf_svc::log::EspLogger::initialize_default()` itself uses
/// internally (a `static` singleton), not a per-call or unbounded leak.
///
/// # Errors
///
/// Returns [`log::SetLoggerError`] if a logger (this one or another) has
/// already been installed for this process -- `log::set_logger` may only
/// succeed once.
#[cfg_attr(feature = "demo-seed", allow(dead_code))] // see `SharedUsbLink`'s doc comment
pub fn install(link: SharedUsbLink, max_level: log::LevelFilter) -> Result<(), log::SetLoggerError> {
    let logger: &'static FramedUsbLogger = Box::leak(Box::new(FramedUsbLogger { link }));
    log::set_logger(logger)?;
    log::set_max_level(max_level);
    Ok(())
}

#[cfg_attr(feature = "demo-seed", allow(dead_code))] // see `SharedUsbLink`'s doc comment
struct FramedUsbLogger {
    link: SharedUsbLink,
}

impl log::Log for FramedUsbLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        // Deliberately does NOT reproduce ESP-IDF's `EspLogger` formatting
        // (timestamp-tick prefix, ANSI color codes) -- those are
        // terminal-display conveniences with no meaning once the line is
        // a `Log` message payload read by a host-side decoder, not printed
        // to a human's terminal directly.
        let text = format!("{} {}: {}", record.level(), record.target(), record.args());

        // `encode_frame` only fails on `PayloadTooLarge` (> 8 KiB, see
        // `device_link::frame::MAX_PAYLOAD_LEN`) -- a log line that long
        // is a bug elsewhere, not something to chunk or retry here.
        // Logging must never panic or block indefinitely: drop it.
        let Ok(frame) = encode_frame(MessageType::Log, 0, text.as_bytes()) else {
            return;
        };

        // Recover from a poisoned lock (some other holder panicked while
        // holding it) rather than propagating the panic into every
        // subsequent log call -- a logger that itself starts panicking on
        // every call would make diagnosing the ORIGINAL panic much
        // harder, not easier.
        let mut link = self.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Bounded write, NOT `Self::write` (bead ai-bitwarden-hw-key-2ox.5's
        // on-hardware finding): `write`'s unbounded `BLOCK` timeout, held
        // across this same lock, does NOT actually satisfy this method's
        // own "must not hang" contract above whenever the host isn't
        // draining the TX ring buffer fast enough -- confirmed on a real
        // T-Embed CC1101 as a whole-device freeze once the agent
        // verify-seam's `FramebufferData` capture (`board::remote_verify`)
        // started pushing large payloads through the same link. A dropped
        // or partially-sent log line (this never retries a partial write:
        // the decoder resyncs past a truncated frame exactly like a
        // dropped one, see `device_link::decoder`'s docs) is an acceptable
        // price; a frozen device is not.
        let _ = link.write_timeout(&frame, esp_idf_hal::delay::TickType::new_millis(50).ticks());
    }

    fn flush(&self) {}
}
