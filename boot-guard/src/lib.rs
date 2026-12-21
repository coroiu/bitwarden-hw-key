//! The record that survives a reset: how many times in a row the firmware
//! crashed, whether USB safe mode was requested, and the last panic message.
//!
//! The firmware places one [`BootRecord`] in RTC no-init memory, so its
//! contents are arbitrary after power-up. Every field is a plain integer
//! (any bit pattern is a valid value) and a magic word says whether the
//! contents are ours.

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};

use device_link::MAX_LAST_PANIC_CHARS;

mod usb_watchdog;

pub use usb_watchdog::{
    Fault, LinkStatus, UsbWatchdog, ENUMERATION_TIMEOUT, FIRST_FRAME_TIMEOUT, IDLE_TIMEOUT,
    RX_STALL_TIMEOUT, TASK_STALL_TIMEOUT,
};

/// Consecutive crash resets after which USB stays on USB-Serial-JTAG.
pub const SAFE_MODE_CRASHES: u8 = 3;

/// Whether this boot leaves USB on USB-Serial-JTAG instead of starting the
/// composite device.
#[must_use]
pub fn usb_safe_mode(crash_count: u8, safe_requested: bool) -> bool {
    safe_requested || crash_count >= SAFE_MODE_CRASHES
}

/// What a boot starts besides the parts needed to reflash the device (the
/// display, storage and the serial link).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Optional {
    pub ble: bool,
    pub nfc: bool,
    /// Loading the persisted vault. Skipping it leaves storage untouched.
    pub vault: bool,
}

/// Safe mode leaves NFC out. BLE typing stays when safe mode was only asked
/// for (by the host, or the USB watchdog), and goes on a crash loop: then
/// anything that can fail at startup is suspect, the stored vault included (a
/// large one can exhaust internal RAM).
#[must_use]
pub fn optional_subsystems(crash_count: u8, safe_requested: bool) -> Optional {
    Optional {
        ble: crash_count < SAFE_MODE_CRASHES,
        nfc: !usb_safe_mode(crash_count, safe_requested),
        vault: crash_count < SAFE_MODE_CRASHES,
    }
}

/// Marks an initialised record. Change it whenever the layout changes.
const MAGIC: u32 = 0x4248_4B01;
/// Room for [`MAX_LAST_PANIC_CHARS`] characters of any UTF-8 width.
const PANIC_CAPACITY: usize = MAX_LAST_PANIC_CHARS * 4;

/// Why the chip last reset (mirrors `esp_reset_reason_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetReason {
    Unknown,
    PowerOn,
    External,
    Software,
    Panic,
    InterruptWatchdog,
    TaskWatchdog,
    Watchdog,
    DeepSleep,
    Brownout,
    Sdio,
    Usb,
    Jtag,
}

impl ResetReason {
    /// Short name reported to the host.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::PowerOn => "poweron",
            Self::External => "ext",
            Self::Software => "sw",
            Self::Panic => "panic",
            Self::InterruptWatchdog => "int_wdt",
            Self::TaskWatchdog => "task_wdt",
            Self::Watchdog => "wdt",
            Self::DeepSleep => "deepsleep",
            Self::Brownout => "brownout",
            Self::Sdio => "sdio",
            Self::Usb => "usb",
            Self::Jtag => "jtag",
        }
    }

    fn is_crash(self) -> bool {
        matches!(
            self,
            Self::Panic | Self::InterruptWatchdog | Self::TaskWatchdog | Self::Watchdog
        )
    }

    /// A reset a person caused: whatever the record holds is discarded.
    fn discards_record(self) -> bool {
        matches!(self, Self::PowerOn | Self::External)
    }
}

/// What [`BootRecord::boot`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootState {
    /// Consecutive crash resets, including the one just taken.
    pub crash_count: u8,
    /// Whether the previous run asked for USB safe mode.
    pub safe_requested: bool,
    /// The most recent panic message, at most [`MAX_LAST_PANIC_CHARS`] long.
    pub last_panic: Option<String>,
}

/// The persisted record. See the crate docs.
#[repr(C)]
pub struct BootRecord {
    magic: u32,
    panic_len: u16,
    crash_count: u8,
    safe_request: u8,
    panic: [u8; PANIC_CAPACITY],
}

impl BootRecord {
    /// A freshly initialised record.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            magic: MAGIC,
            panic_len: 0,
            crash_count: 0,
            safe_request: 0,
            panic: [0; PANIC_CAPACITY],
        }
    }

    /// Call once per boot. Re-initialises an invalid record (or any record
    /// after a power-on or external reset), counts a crash reset, and takes
    /// the safe-mode request so it applies to this boot only.
    pub fn boot(&mut self, reason: ResetReason) -> BootState {
        if self.magic != MAGIC || reason.discards_record() {
            self.reset();
        }
        if reason.is_crash() {
            self.crash_count = self.crash_count.saturating_add(1);
        }
        let safe_requested = self.safe_request == 1;
        self.safe_request = 0;
        BootState {
            crash_count: self.crash_count,
            safe_requested,
            last_panic: self.last_panic(),
        }
    }

    /// Forgets earlier crashes, once the firmware has stayed up long enough.
    pub fn clear_crash_count(&mut self) {
        self.crash_count = 0;
    }

    /// Asks the next boot to come up in USB safe mode.
    pub fn request_safe_mode(&mut self) {
        self.safe_request = 1;
    }

    /// Stores `message`, truncated to [`MAX_LAST_PANIC_CHARS`] characters.
    /// Does not allocate: it runs inside the panic hook.
    pub fn record_panic(&mut self, message: &dyn fmt::Display) {
        if self.magic != MAGIC {
            self.reset();
        }
        self.panic_len = 0;
        let mut writer = PanicWriter {
            record: self,
            chars: 0,
        };
        // An error only means the message was truncated.
        let _ = write!(writer, "{message}");
    }

    fn reset(&mut self) {
        self.magic = MAGIC;
        self.panic_len = 0;
        self.crash_count = 0;
        self.safe_request = 0;
    }

    fn last_panic(&self) -> Option<String> {
        let len = usize::from(self.panic_len).min(PANIC_CAPACITY);
        (len > 0).then(|| {
            String::from_utf8_lossy(&self.panic[..len])
                .chars()
                .take(MAX_LAST_PANIC_CHARS)
                .collect()
        })
    }
}

impl Default for BootRecord {
    fn default() -> Self {
        Self::new()
    }
}

struct PanicWriter<'a> {
    record: &'a mut BootRecord,
    chars: usize,
}

impl fmt::Write for PanicWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            let at = usize::from(self.record.panic_len);
            if self.chars >= MAX_LAST_PANIC_CHARS || at + c.len_utf8() > PANIC_CAPACITY {
                return Err(fmt::Error);
            }
            c.encode_utf8(&mut self.record.panic[at..]);
            // `at + c.len_utf8() <= PANIC_CAPACITY`, which fits in a u16.
            self.record.panic_len += u16::try_from(c.len_utf8()).map_err(|_| fmt::Error)?;
            self.chars += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn garbage() -> BootRecord {
        BootRecord {
            magic: 0xDEAD_BEEF,
            panic_len: u16::MAX,
            crash_count: 200,
            safe_request: 1,
            panic: [0xFF; PANIC_CAPACITY],
        }
    }

    #[test]
    fn three_crashes_or_a_request_mean_safe_mode() {
        assert!(!usb_safe_mode(0, false));
        assert!(!usb_safe_mode(SAFE_MODE_CRASHES - 1, false));
        assert!(usb_safe_mode(SAFE_MODE_CRASHES, false));
        assert!(usb_safe_mode(u8::MAX, false));
        assert!(usb_safe_mode(0, true));
    }

    #[test]
    fn safe_mode_leaves_out_what_could_keep_it_from_booting() {
        let healthy = optional_subsystems(SAFE_MODE_CRASHES - 1, false);
        let requested = optional_subsystems(0, true);
        let looping = optional_subsystems(SAFE_MODE_CRASHES, false);
        assert_eq!(healthy, Optional { ble: true, nfc: true, vault: true });
        assert_eq!(requested, Optional { ble: true, nfc: false, vault: true });
        assert_eq!(looping, Optional { ble: false, nfc: false, vault: false });
    }

    #[test]
    fn a_crash_loop_reaches_safe_mode_on_the_third_boot() {
        let mut record = BootRecord::new();
        let modes: Vec<bool> = (0..3)
            .map(|_| {
                let state = record.boot(ResetReason::Panic);
                usb_safe_mode(state.crash_count, state.safe_requested)
            })
            .collect();
        assert_eq!(modes, [false, false, true]);
    }

    #[test]
    fn an_invalid_record_is_initialised() {
        let state = garbage().boot(ResetReason::Software);
        assert_eq!(
            state,
            BootState {
                crash_count: 0,
                safe_requested: false,
                last_panic: None
            }
        );
    }

    #[test]
    fn every_crash_reason_counts_and_other_resets_keep_the_count() {
        let mut record = BootRecord::new();
        for reason in [
            ResetReason::Panic,
            ResetReason::InterruptWatchdog,
            ResetReason::TaskWatchdog,
            ResetReason::Watchdog,
        ] {
            record.boot(reason);
        }
        assert_eq!(record.boot(ResetReason::Software).crash_count, 4);
        assert_eq!(record.boot(ResetReason::Usb).crash_count, 4);
        assert_eq!(record.boot(ResetReason::DeepSleep).crash_count, 4);
    }

    #[test]
    fn power_on_and_external_reset_discard_the_record() {
        for reason in [ResetReason::PowerOn, ResetReason::External] {
            let mut record = BootRecord::new();
            record.record_panic(&"boom");
            record.request_safe_mode();
            record.boot(ResetReason::Panic);
            assert_eq!(
                record.boot(reason),
                BootState {
                    crash_count: 0,
                    safe_requested: false,
                    last_panic: None
                }
            );
        }
    }

    #[test]
    fn the_crash_count_saturates_and_clears() {
        let mut record = BootRecord::new();
        for _ in 0..300 {
            record.boot(ResetReason::Panic);
        }
        assert_eq!(record.boot(ResetReason::Software).crash_count, u8::MAX);
        record.clear_crash_count();
        assert_eq!(record.boot(ResetReason::Software).crash_count, 0);
    }

    #[test]
    fn a_safe_mode_request_applies_to_one_boot() {
        let mut record = BootRecord::new();
        record.request_safe_mode();
        assert!(record.boot(ResetReason::Software).safe_requested);
        assert!(!record.boot(ResetReason::Software).safe_requested);
    }

    #[test]
    fn the_panic_message_survives_the_crash_reset() {
        let mut record = BootRecord::new();
        record.record_panic(&format_args!("panicked at {}:{}", "main.rs", 7));
        let state = record.boot(ResetReason::Panic);
        assert_eq!(state.last_panic.as_deref(), Some("panicked at main.rs:7"));
        assert_eq!(state.crash_count, 1);
    }

    #[test]
    fn long_messages_are_truncated_by_characters() {
        for c in ['a', 'é', '€', '𝄞'] {
            let mut record = BootRecord::new();
            record.record_panic(&c.to_string().repeat(MAX_LAST_PANIC_CHARS + 50));
            let stored = record.boot(ResetReason::Panic).last_panic.expect("stored");
            assert_eq!(stored, c.to_string().repeat(MAX_LAST_PANIC_CHARS));
        }
    }

    #[test]
    fn a_shorter_message_replaces_a_longer_one() {
        let mut record = BootRecord::new();
        record.record_panic(&"a long first message");
        record.record_panic(&"short");
        assert_eq!(
            record.boot(ResetReason::Panic).last_panic.as_deref(),
            Some("short")
        );
    }
}
