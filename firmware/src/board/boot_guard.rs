//! Keeps a [`boot_guard::BootRecord`] in RTC no-init memory, which survives
//! every reset short of losing power: the crash counter, the safe-mode
//! request and the last panic message. The logic is host-tested in the
//! `boot-guard` crate; this module owns only the memory, the panic hook and
//! the 60 s "it stayed up" timer.

use std::mem::MaybeUninit;
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use boot_guard::{BootRecord, ResetReason};
use device_link::BootReport;
use esp_idf_svc::sys;

/// Uptime after which earlier crashes are forgotten.
const STABLE_UPTIME: Duration = Duration::from_secs(60);

// `.rtc_noinit` is NOLOAD in ESP-IDF's linker script: neither the bootloader
// nor the app startup code writes it.
#[link_section = ".rtc_noinit.boot_guard"]
static mut RECORD: MaybeUninit<BootRecord> = MaybeUninit::uninit();

/// Serialises every access to `RECORD`.
static LOCK: Mutex<()> = Mutex::new(());

fn with_record<T>(_guard: &MutexGuard<'_, ()>, f: impl FnOnce(&mut BootRecord) -> T) -> T {
    // SAFETY: `RECORD` is only reached through this function, and holding the
    // `LOCK` guard makes the reference exclusive. `BootRecord` consists of
    // integers and byte arrays, so whatever RTC memory holds is a valid
    // value (`BootRecord::boot` then checks its magic word).
    let record = unsafe { &mut *std::ptr::addr_of_mut!(RECORD).cast::<BootRecord>() };
    f(record)
}

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Call once, first thing in `main`: accounts for the reset that got us here
/// and installs the panic hook. Returns the report for `Pong`, plus whether
/// the previous run requested USB safe mode.
pub fn init() -> (BootReport, bool) {
    let reason = reset_reason();
    let state = with_record(&lock(), |record| record.boot(reason));

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // `try_lock`: a panic hook must never block.
        let guard = match LOCK.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        if let Some(guard) = guard {
            with_record(&guard, |record| record.record_panic(info));
        }
        default_hook(info);
    }));

    let report = BootReport {
        reset_reason: reason.as_str().to_string(),
        crash_count: state.crash_count,
        last_panic: state.last_panic,
    };
    (report, state.safe_requested)
}

/// Asks the next boot to come up in USB safe mode.
pub fn request_safe_mode() {
    with_record(&lock(), BootRecord::request_safe_mode);
}

/// Clears the crash counter once the firmware has been up for
/// [`STABLE_UPTIME`].
pub fn clear_crash_count_when_stable() {
    let spawned = std::thread::Builder::new().name("boot-guard".into()).stack_size(4 * 1024).spawn(|| {
        std::thread::sleep(STABLE_UPTIME);
        with_record(&lock(), BootRecord::clear_crash_count);
    });
    if let Err(e) = spawned {
        log::error!("boot-guard: failed to spawn the uptime thread: {e}");
    }
}

fn reset_reason() -> ResetReason {
    // SAFETY: reads a value ESP-IDF latched at startup; no preconditions.
    #[allow(non_upper_case_globals)]
    match unsafe { sys::esp_reset_reason() } {
        sys::esp_reset_reason_t_ESP_RST_POWERON => ResetReason::PowerOn,
        sys::esp_reset_reason_t_ESP_RST_EXT => ResetReason::External,
        sys::esp_reset_reason_t_ESP_RST_SW => ResetReason::Software,
        sys::esp_reset_reason_t_ESP_RST_PANIC => ResetReason::Panic,
        sys::esp_reset_reason_t_ESP_RST_INT_WDT => ResetReason::InterruptWatchdog,
        sys::esp_reset_reason_t_ESP_RST_TASK_WDT => ResetReason::TaskWatchdog,
        sys::esp_reset_reason_t_ESP_RST_WDT => ResetReason::Watchdog,
        sys::esp_reset_reason_t_ESP_RST_DEEPSLEEP => ResetReason::DeepSleep,
        sys::esp_reset_reason_t_ESP_RST_BROWNOUT => ResetReason::Brownout,
        sys::esp_reset_reason_t_ESP_RST_SDIO => ResetReason::Sdio,
        sys::esp_reset_reason_t_ESP_RST_USB => ResetReason::Usb,
        sys::esp_reset_reason_t_ESP_RST_JTAG => ResetReason::Jtag,
        _ => ResetReason::Unknown,
    }
}
