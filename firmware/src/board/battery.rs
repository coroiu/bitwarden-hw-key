//! The battery: BQ27220 fuel gauge and BQ25896 charger, sampled by a thread of
//! their own into a cache the main loop reads.
//!
//! Both chips are only read. Nothing here writes gauge data memory or OTP, and
//! the only charger write in the firmware is the `power-probe` feature's
//! `EN_HIZ` bit (see [`probe`]).
//!
//! Register addresses: BQ27220 technical reference SLUUBD4 ("Standard
//! Commands"), BQ25896 datasheet SLUSC76 (register map).

use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use bhk_core::battery::{gauge_is_trustworthy, percent_from_voltage, BatteryReading, ChargeState};
use esp_idf_hal::delay::{Ets, TickType};
use esp_idf_svc::sys::EspError;

use super::i2c_bus::{nfc_session_active, SharedBus};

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
/// Bit 7 `EN_HIZ`.
const REG_INPUT: u8 = 0x00;
/// Bits 5:4 I2C watchdog, 00 = disabled.
const REG_TIMERS: u8 = 0x07;
/// Bits 7:5 `VBUS_STAT`, bits 4:3 `CHRG_STAT`, bit 2 `PG_STAT`.
const REG_STATUS: u8 = 0x0B;
/// Bit 7 `VBUS_GD`.
const REG_VBUS: u8 = 0x11;

const SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// Every so many samples are logged; a change of power source always is.
const LOG_EVERY: u32 = 2;
const TRANSFER_TIMEOUT_MS: u64 = 20;
const STACK_BYTES: usize = 6 * 1024;

pub type BatteryCache = Arc<Mutex<Option<BatteryReading>>>;

/// Why a register could not be read.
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
        // `VBUS_GD` stays set in HIZ, where `VBUS_STAT` reads "no input".
        let external_power = raw.status >> 5 != 0 || raw.vbus & 0x80 != 0;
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
    match monitor.charger(REG_TIMERS) {
        Ok(timers) => log::info!("battery: charger reg07=0x{timers:02x}"),
        Err(Error::Bus(e)) => log::warn!("battery: charger not answering: {e}"),
        Err(Error::Busy) => {}
    }
    #[cfg(feature = "power-probe")]
    let mut probe = probe::Probe::new(monitor);
    let mut number: u32 = 0;
    let mut logged_power = None;
    let mut failing = false;
    loop {
        #[cfg(feature = "power-probe")]
        let interval = probe.step(monitor);
        #[cfg(not(feature = "power-probe"))]
        let interval = SAMPLE_EVERY;

        number = number.wrapping_add(1);
        match monitor.sample(number) {
            Ok((reading, raw)) => {
                failing = false;
                *cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(reading);
                let power = (reading.external_power, reading.charge);
                if number % LOG_EVERY == 1 || logged_power != Some(power) || interval < SAMPLE_EVERY {
                    logged_power = Some(power);
                    log_reading(&reading, &raw);
                }
            }
            Err(Error::Busy) => {}
            Err(Error::Bus(e)) => {
                if !failing {
                    log::warn!("battery: read failed: {e}");
                    failing = true;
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
/// Only `EN_HIZ` is written. Restoring does not depend on this code staying
/// alive: the probe runs only with the charger's I2C watchdog enabled, which
/// this never kicks, and its expiry (40 s by default) clears `EN_HIZ`.
#[cfg(feature = "power-probe")]
mod probe {
    use super::{
        Duration, Error, Instant, Monitor, PoisonError, TickType, CHARGER, REG_INPUT, REG_STATUS, REG_TIMERS,
        SAMPLE_EVERY, TRANSFER_TIMEOUT_MS, VOLTAGE,
    };

    const EN_HIZ: u8 = 0x80;
    /// Seconds after start: once with the screen still on, once after the
    /// 120 s screensaver has blanked it.
    const WINDOWS_AT: [u64; 2] = [45, 180];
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
    }

    impl Probe {
        pub fn new<F: Fn() -> bool>(monitor: &Monitor<F>) -> Self {
            log::warn!("power-probe: build takes the charger input away for {} s at {WINDOWS_AT:?} s", WINDOW.as_secs());
            let probe = Self { started: Instant::now(), next: 0, open_until: None };
            // Left over from a reset in the middle of a window.
            if monitor.charger(REG_INPUT).is_ok_and(|v| v & EN_HIZ != 0) {
                restore(monitor);
            }
            probe
        }

        /// Opens or closes a window as due; returns how long to wait before
        /// the next sample.
        pub fn step<F: Fn() -> bool>(&mut self, monitor: &Monitor<F>) -> Duration {
            if let Some(until) = self.open_until {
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
        if read(monitor.charger(REG_TIMERS))? & 0x30 == 0 {
            return Err("the charger watchdog is disabled, nothing would restore EN_HIZ after a crash");
        }
        if read(monitor.charger(REG_STATUS))? >> 5 == 0 {
            return Err("no USB power to take away");
        }
        if !monitor.gauge(VOLTAGE).is_ok_and(|mv| mv >= MIN_MV) {
            return Err("battery too low");
        }
        let input = read(monitor.charger(REG_INPUT))?;
        log::warn!("power-probe: EN_HIZ on (reg00 0x{input:02x}), running from the battery");
        write_input(monitor, input | EN_HIZ).map_err(|()| "write failed")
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
