//! The battery: BQ27220 fuel gauge and BQ25896 charger, sampled by a thread of
//! their own into a cache the main loop reads.
//!
//! The gauge is only read; nothing here writes its data memory or OTP. The
//! charger is held to [`bhk_core::charger`]'s policy (charge current and its
//! I2C watchdog), at boot by [`cap_charger`] and then on every sample. The only
//! other charger writes are the `power-probe` feature's (see [`probe`]).
//!
//! Register addresses: BQ27220 technical reference SLUUBD4 ("Standard
//! Commands"), BQ25896 datasheet SLUSC76C (register map).

use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use bhk_core::battery::{gauge_is_trustworthy, on_external_power, percent_from_voltage, BatteryReading, ChargeState};
use bhk_core::charger::{self, charge_current_ma, ChargerRegisters, Enforced, REG00 as REG_INPUT};
use esp_idf_hal::delay::{Ets, TickType};
use esp_idf_svc::sys::EspError;

use super::i2c_bus::{nfc_session_active, SharedBus};
use super::power_state;

const GAUGE: u8 = 0x55;
const VOLTAGE: u8 = 0x08;
const BATTERY_STATUS: u8 = 0x0A;
const CURRENT: u8 = 0x0C;
const FULL_CHARGE_CAPACITY: u8 = 0x12;
const STATE_OF_CHARGE: u8 = 0x2C;
const DESIGN_CAPACITY: u8 = 0x3C;
/// The gauge needs the bus free this long between packets addressed to it.
const GAUGE_BUS_FREE_US: u32 = 70;

const CHARGER: u8 = 0x6B;
/// Bits 7:5 `VBUS_STAT`, bits 4:3 `CHRG_STAT`, bit 2 `PG_STAT`.
const REG_STATUS: u8 = 0x0B;
/// Bit 7 `VBUS_GD`.
const REG_VBUS: u8 = 0x11;

const SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// Every so many samples are logged; a change of power source always is.
const LOG_EVERY: u32 = 2;
const TRANSFER_TIMEOUT_MS: u64 = 20;
const STACK_BYTES: usize = 6 * 1024;
const BOOT_ATTEMPTS: u32 = 3;
const KEEPER_EVERY: Duration = Duration::from_secs(10);
/// After this many failed samples in a row the last reading is dropped, so the
/// indicator disappears and does not show an old level.
const STALE_AFTER: u32 = 3;

/// What the first successful [`cap_charger`] of this boot found. Repeated in
/// the periodic log, as lines from before the USB switch never reach the host.
static AT_BOOT: OnceLock<Enforced> = OnceLock::new();

pub type BatteryCache = Arc<Mutex<Option<BatteryReading>>>;

/// Why a transfer did not happen.
enum Error {
    /// NFC has the bus.
    Busy,
    Bus(EspError),
}

struct Monitor<F> {
    bus: SharedBus,
    /// Whether NFC leaves the bus to us right now.
    bus_free: F,
}

impl<F: Fn() -> bool> Monitor<F> {
    /// One register read, holding the bus for just that transaction.
    fn read(&self, address: u8, register: u8, buf: &mut [u8]) -> Result<(), Error> {
        if nfc_session_active() || !(self.bus_free)() {
            return Err(Error::Busy);
        }
        let result = match self.bus.try_lock() {
            Ok(mut bus) => bus.write_read(address, &[register], buf, TickType::new_millis(TRANSFER_TIMEOUT_MS).ticks()),
            Err(TryLockError::Poisoned(bus)) => {
                bus.into_inner().write_read(address, &[register], buf, TickType::new_millis(TRANSFER_TIMEOUT_MS).ticks())
            }
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
        };
        if address == GAUGE {
            Ets::delay_us(GAUGE_BUS_FREE_US);
        }
        result.map_err(Error::Bus)
    }

    fn gauge(&self, register: u8) -> Result<u16, Error> {
        let mut buf = [0; 2];
        self.read(GAUGE, register, &mut buf)?;
        Ok(u16::from_le_bytes(buf))
    }

    /// One register write, under the same rules as [`Self::read`].
    fn write(&self, address: u8, register: u8, value: u8) -> Result<(), Error> {
        if nfc_session_active() || !(self.bus_free)() {
            return Err(Error::Busy);
        }
        let mut bus = match self.bus.try_lock() {
            Ok(bus) => bus,
            Err(TryLockError::Poisoned(bus)) => bus.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
        };
        bus.write(address, &[register, value], TickType::new_millis(TRANSFER_TIMEOUT_MS).ticks()).map_err(Error::Bus)
    }

    fn charger(&self, register: u8) -> Result<u8, Error> {
        let mut buf = [0];
        self.read(CHARGER, register, &mut buf)?;
        Ok(buf[0])
    }

    fn sample(&self, number: u32) -> Result<(BatteryReading, Raw), Error> {
        let voltage_mv = self.gauge(VOLTAGE)?;
        let current_ma = i16::from_le_bytes(self.gauge(CURRENT)?.to_le_bytes());
        let raw = Raw {
            gauge_percent: self.gauge(STATE_OF_CHARGE)?,
            gauge_flags: self.gauge(BATTERY_STATUS)?,
            input: self.charger(REG_INPUT)?,
            status: self.charger(REG_STATUS)?,
            vbus: self.charger(REG_VBUS)?,
        };
        let design_mah = self.gauge(DESIGN_CAPACITY)?;
        let full_mah = self.gauge(FULL_CHARGE_CAPACITY)?;
        let charge = match (raw.status >> 3) & 0b11 {
            0b01 | 0b10 => ChargeState::Charging,
            0b11 => ChargeState::Done,
            _ => ChargeState::NotCharging,
        };
        let external_power = on_external_power(raw.status, raw.vbus);
        let trusted = gauge_is_trustworthy(design_mah, full_mah, raw.gauge_percent);
        let percent = if trusted {
            u8::try_from(raw.gauge_percent).unwrap_or(100)
        } else if charge == ChargeState::Done {
            100
        } else {
            percent_from_voltage(voltage_mv, current_ma)
        };
        let reading = BatteryReading {
            sample: number,
            percent,
            estimated: !trusted,
            voltage_mv,
            current_ma,
            external_power,
            charge,
            design_mah,
            full_mah,
        };
        Ok((reading, raw))
    }
}

impl<F: Fn() -> bool> ChargerRegisters for &Monitor<F> {
    type Error = Error;

    fn read(&mut self, register: u8) -> Result<u8, Error> {
        self.charger(register)
    }

    fn write(&mut self, register: u8, value: u8) -> Result<(), Error> {
        Monitor::write(self, CHARGER, register, value)
    }
}

/// Applies the charger policy and logs it if anything had to change.
fn keep_capped<F: Fn() -> bool>(monitor: &Monitor<F>) -> Result<Enforced, Error> {
    let done = charger::enforce(&mut &*monitor)?;
    if done.changed() {
        log_charger("set", &done);
    }
    Ok(done)
}

fn log_charger(what: &str, done: &Enforced) {
    log::info!(
        "charger: {what}: reg04 0x{:02x} ({} mA) -> 0x{:02x} ({} mA), reg07 0x{:02x} -> 0x{:02x}{}",
        done.reg04_before,
        charge_current_ma(done.reg04_before),
        done.reg04_after,
        charge_current_ma(done.reg04_after),
        done.reg07_before,
        done.reg07_after,
        if done.hiz { ", EN_HIZ set: watchdog left on" } else { "" },
    );
}

/// Caps the charge current, before any thread shares the bus. Returns whether
/// the cap is in place for good; if not, someone has to try again
/// ([`spawn`]'s thread does, [`spawn_charger_keeper`] without it).
pub fn cap_charger(bus: &SharedBus) -> bool {
    let monitor = Monitor { bus: Arc::clone(bus), bus_free: || true };
    for attempt in 1..=BOOT_ATTEMPTS {
        match keep_capped(&monitor) {
            Ok(done) => {
                if !done.changed() {
                    log_charger("already set", &done);
                }
                let _ = AT_BOOT.set(done);
                return done.settled();
            }
            Err(Error::Bus(e)) => log::error!("charger: could not cap the current (attempt {attempt}): {e}"),
            Err(Error::Busy) => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// For a boot without the battery thread (safe mode): retries until the cap is
/// in place for good, then ends.
pub fn spawn_charger_keeper(bus: SharedBus) {
    let spawned = std::thread::Builder::new().name("charger".into()).stack_size(STACK_BYTES).spawn(move || {
        let monitor = Monitor { bus, bus_free: || true };
        loop {
            std::thread::sleep(KEEPER_EVERY);
            if keep_capped(&monitor).is_ok_and(|done| done.settled()) {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        log::error!("charger: failed to spawn the thread: {e}");
    }
}

/// Register values that only go to the log.
struct Raw {
    gauge_percent: u16,
    gauge_flags: u16,
    input: u8,
    status: u8,
    vbus: u8,
}

fn log_reading(r: &BatteryReading, raw: &Raw) {
    log::info!(
        "battery: {} mV {:+} mA {}%{} vbus={} charge={:?} (gauge {}%, full/design {}/{} mAh, flags 0x{:04x}; charger reg00=0x{:02x} reg0b=0x{:02x} reg11=0x{:02x})",
        r.voltage_mv,
        r.current_ma,
        r.percent,
        if r.estimated { " from voltage" } else { "" },
        u8::from(r.external_power),
        r.charge,
        raw.gauge_percent,
        r.full_mah,
        r.design_mah,
        raw.gauge_flags,
        raw.input,
        raw.status,
        raw.vbus,
    );
}

/// Starts the battery thread. `bus_free` says whether NFC leaves the bus
/// alone right now. A failure is logged and leaves the device without a
/// battery reading.
pub fn spawn(bus: SharedBus, bus_free: impl Fn() -> bool + Send + 'static) -> BatteryCache {
    let cache = BatteryCache::default();
    let shared = Arc::clone(&cache);
    let spawned = std::thread::Builder::new()
        .name("battery".into())
        .stack_size(STACK_BYTES)
        .spawn(move || run(&Monitor { bus, bus_free }, &shared));
    if let Err(e) = spawned {
        log::error!("battery: failed to spawn the thread: {e}");
    }
    cache
}

fn run<F: Fn() -> bool>(monitor: &Monitor<F>, cache: &BatteryCache) -> ! {
    super::mem_report::register_thread("battery");
    #[cfg(feature = "power-probe")]
    let mut probe = probe::Probe::new(monitor);
    let mut number: u32 = 0;
    let mut logged_power = None;
    let mut failures: u32 = 0;
    loop {
        #[cfg(feature = "power-probe")]
        let interval = probe.step(monitor);
        #[cfg(not(feature = "power-probe"))]
        let interval = SAMPLE_EVERY;

        number = number.wrapping_add(1);
        // A failed transfer shows up in the sample below.
        let charger = keep_capped(monitor);
        match monitor.sample(number) {
            Ok((reading, raw)) => {
                failures = 0;
                // In a probe window the board does run from the battery,
                // though VBUS stays visible to the charger.
                #[cfg(feature = "power-probe")]
                let external = reading.external_power && !probe.window_open();
                #[cfg(not(feature = "power-probe"))]
                let external = reading.external_power;
                power_state::set_external_power(Some(external));
                *cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(reading);
                let power = (reading.external_power, reading.charge);
                if number % LOG_EVERY == 1 || logged_power != Some(power) || interval < SAMPLE_EVERY {
                    logged_power = Some(power);
                    log_reading(&reading, &raw);
                    if let (Ok(now), Some(boot)) = (&charger, AT_BOOT.get()) {
                        log_charger("now", now);
                        log_charger("at boot", boot);
                    }
                }
            }
            Err(Error::Busy) => {}
            Err(Error::Bus(e)) => {
                failures = failures.saturating_add(1);
                if failures == 1 {
                    log::warn!("battery: read failed: {e}");
                } else if failures == STALE_AFTER {
                    log::warn!("battery: still failing, dropping the last reading: {e}");
                    *cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    power_state::set_external_power(None);
                }
            }
        }
        // Woken early only by time: measure from here, not from a schedule.
        let slept_from = Instant::now();
        while slept_from.elapsed() < interval {
            std::thread::sleep(interval.saturating_sub(slept_from.elapsed()));
        }
    }
}

/// **Measurement aid, never in a default build** (feature `power-probe`): for
/// a short window the charger's input is put in high impedance (`EN_HIZ`), so
/// the board runs from the battery while USB data stays connected, and the
/// gauge shows what it really draws.
///
/// Restoring does not depend on this code staying alive: before setting
/// `EN_HIZ` the probe turns the charger's I2C watchdog on (40 s) and restarts
/// it once, and never kicks it again, so its expiry clears `EN_HIZ`. The
/// charger policy leaves the watchdog on while `EN_HIZ` is set and turns it off
/// again afterwards. Should the expiry ever happen, it also puts the charge
/// current back to 2048 mA until the next sample or boot caps it.
#[cfg(feature = "power-probe")]
mod probe {
    use bhk_core::battery::has_input_source;
    use bhk_core::charger::{watchdog_enabled, with_watchdog_40s, EN_HIZ, REG03, REG07 as REG_TIMERS, WD_RST};

    use super::{
        Duration, Error, Instant, Monitor, PoisonError, TickType, CHARGER, REG_INPUT, REG_STATUS,
        SAMPLE_EVERY, TRANSFER_TIMEOUT_MS, VOLTAGE,
    };
    /// Seconds after start: once with the screen still on, twice after the
    /// 120 s screensaver has blanked it.
    const WINDOWS_AT: [u64; 3] = [45, 160, 200];
    /// Built with `BHK_PROBE_NO_RESTORE` set, the first window is left open to
    /// check that the charger's watchdog clears `EN_HIZ` on its own.
    const SELF_RESTORE_TEST: bool = option_env!("BHK_PROBE_NO_RESTORE").is_some();
    /// The firmware clears `EN_HIZ` itself after this in that check.
    const SELF_RESTORE_LIMIT: Duration = Duration::from_secs(60);
    /// Shorter than the shortest watchdog period.
    const WINDOW: Duration = Duration::from_secs(20);
    const DURING: Duration = Duration::from_secs(1);
    /// Below this, do not take the charger away.
    const MIN_MV: u16 = 3600;
    const ABORT_MV: u16 = 3500;

    pub struct Probe {
        started: Instant,
        next: usize,
        open_until: Option<Instant>,
        /// Whether `EN_HIZ` left over from a reset has been looked for.
        checked_leftover: bool,
    }

    impl Probe {
        pub fn new<F: Fn() -> bool>(monitor: &Monitor<F>) -> Self {
            log::warn!("power-probe: build takes the charger input away for {} s at {WINDOWS_AT:?} s", WINDOW.as_secs());
            let mut probe = Self { started: Instant::now(), next: 0, open_until: None, checked_leftover: false };
            probe.check_leftover(monitor);
            probe
        }

        /// Clears `EN_HIZ` left over from a reset in the middle of a window.
        fn check_leftover<F: Fn() -> bool>(&mut self, monitor: &Monitor<F>) {
            if let Ok(input) = monitor.charger(REG_INPUT) {
                if input & EN_HIZ != 0 {
                    restore(monitor);
                }
                self.checked_leftover = true;
            }
        }

        pub fn window_open(&self) -> bool {
            self.open_until.is_some()
        }

        /// Opens or closes a window as due; returns how long to wait before
        /// the next sample.
        pub fn step<F: Fn() -> bool>(&mut self, monitor: &Monitor<F>) -> Duration {
            if !self.checked_leftover {
                self.check_leftover(monitor);
                if !self.checked_leftover {
                    return DURING;
                }
            }
            if let Some(until) = self.open_until {
                let until = if SELF_RESTORE_TEST && self.next == 1 {
                    if monitor.charger(REG_INPUT).is_ok_and(|input| input & EN_HIZ == 0) {
                        log::warn!("power-probe: EN_HIZ cleared by the charger watchdog");
                        self.open_until = None;
                        return SAMPLE_EVERY;
                    }
                    until + SELF_RESTORE_LIMIT.saturating_sub(WINDOW)
                } else {
                    until
                };
                let low = monitor.gauge(VOLTAGE).is_ok_and(|mv| mv < ABORT_MV);
                if Instant::now() >= until || low {
                    restore(monitor);
                    self.open_until = None;
                    return SAMPLE_EVERY;
                }
                return DURING;
            }
            let Some(&at) = WINDOWS_AT.get(self.next) else {
                return SAMPLE_EVERY;
            };
            if self.started.elapsed() < Duration::from_secs(at) {
                return SAMPLE_EVERY;
            }
            self.next += 1;
            match open(monitor) {
                Ok(()) => {
                    self.open_until = Some(Instant::now() + WINDOW);
                    DURING
                }
                Err(why) => {
                    log::warn!("power-probe: window {} skipped: {why}", self.next);
                    SAMPLE_EVERY
                }
            }
        }
    }

    fn open<F: Fn() -> bool>(monitor: &Monitor<F>) -> Result<(), &'static str> {
        let read = |r: Result<u8, Error>| r.map_err(|_| "charger not readable now");
        if !has_input_source(read(monitor.charger(REG_STATUS))?) {
            return Err("no USB power to take away");
        }
        // The bus may be busy for a moment.
        let mut voltage = monitor.gauge(VOLTAGE);
        for _ in 0..10 {
            if voltage.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            voltage = monitor.gauge(VOLTAGE);
        }
        if voltage.map_err(|_| "gauge not readable now")? < MIN_MV {
            return Err("battery too low");
        }
        arm_watchdog(monitor)?;
        let input = read(monitor.charger(REG_INPUT))?;
        log::warn!("power-probe: EN_HIZ on (reg00 0x{input:02x}), running from the battery");
        write_input(monitor, input | EN_HIZ).map_err(|()| {
            // A failed transfer may still have set the bit.
            restore(monitor);
            "write failed"
        })
    }

    /// Turns the charger watchdog on with a full period ahead of it.
    fn arm_watchdog<F: Fn() -> bool>(monitor: &Monitor<F>) -> Result<(), &'static str> {
        const FAILED: &str = "could not arm the charger watchdog";
        let write = |register, value| monitor.write(CHARGER, register, value).map_err(|_| FAILED);
        let timers = monitor.charger(REG_TIMERS).map_err(|_| FAILED)?;
        write(REG_TIMERS, with_watchdog_40s(timers))?;
        let config = monitor.charger(REG03).map_err(|_| FAILED)?;
        write(REG03, config | WD_RST)?;
        if monitor.charger(REG_TIMERS).is_ok_and(watchdog_enabled) {
            Ok(())
        } else {
            Err(FAILED)
        }
    }

    /// Clears `EN_HIZ`, retrying: this write ignores NFC priority, once.
    fn restore<F: Fn() -> bool>(monitor: &Monitor<F>) {
        for _ in 0..50 {
            let mut input = [0];
            let read = monitor.bus.lock().unwrap_or_else(PoisonError::into_inner).write_read(
                CHARGER,
                &[REG_INPUT],
                &mut input,
                TickType::new_millis(TRANSFER_TIMEOUT_MS).ticks(),
            );
            if read.is_ok() && write_input(monitor, input[0] & !EN_HIZ).is_ok() {
                log::warn!("power-probe: EN_HIZ off (reg00 0x{:02x})", input[0] & !EN_HIZ);
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        log::error!("power-probe: could not clear EN_HIZ; the charger watchdog will");
    }

    fn write_input<F: Fn() -> bool>(monitor: &Monitor<F>, value: u8) -> Result<(), ()> {
        monitor
            .bus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(CHARGER, &[REG_INPUT, value], TickType::new_millis(TRANSFER_TIMEOUT_MS).ticks())
            .map_err(|_| ())
    }
}
