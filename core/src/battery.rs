//! Platform-neutral battery capability: what a platform reports
//! ([`BatteryReading`]), what the title bar draws ([`BatteryIndicator`]), and
//! what the app remembers about it ([`BatteryMonitor`]).

/// Capacity of the T-Embed CC1101's cell (`LilyGo`'s README: "3.7V-1300mAh").
pub const BOARD_CAPACITY_MAH: u16 = 1300;

/// What the charger is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeState {
    NotCharging,
    Charging,
    /// Charge terminated: the battery is full.
    Done,
}

/// One battery sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryReading {
    /// Changes with every new sample, so two identical measurements are
    /// still two samples.
    pub sample: u32,
    pub percent: u8,
    /// `percent` was derived from the voltage because the fuel gauge's own
    /// figure cannot be trusted (see [`gauge_is_trustworthy`]).
    pub estimated: bool,
    pub voltage_mv: u16,
    /// Positive into the battery, negative out of it.
    pub current_ma: i16,
    pub external_power: bool,
    pub charge: ChargeState,
    pub design_mah: u16,
    pub full_mah: u16,
}

/// What the title bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryIndicator {
    pub percent: u8,
    pub external_power: bool,
    pub charging: bool,
}

impl BatteryReading {
    #[must_use]
    pub fn indicator(&self) -> BatteryIndicator {
        BatteryIndicator {
            percent: self.percent,
            external_power: self.external_power,
            charging: self.charge == ChargeState::Charging,
        }
    }
}

/// `VBUS_STAT` value (BQ25896 `REG0B` bits 7:5) while the charger itself
/// boosts the battery onto VBUS.
const VBUS_STAT_OTG: u8 = 0b111;

/// Whether `REG0B` reports an input source: neither "no input" nor OTG boost.
#[must_use]
pub fn has_input_source(reg0b: u8) -> bool {
    !matches!(reg0b >> 5, 0 | VBUS_STAT_OTG)
}

/// Whether the board is on external power, from `REG0B` and `REG11`. `REG11`'s
/// `VBUS_GD` counts too, as it stays set with the input in high impedance.
/// VBUS the charger drives itself (OTG) is not external.
#[must_use]
pub fn on_external_power(reg0b: u8, reg11: u8) -> bool {
    reg0b >> 5 != VBUS_STAT_OTG && (has_input_source(reg0b) || reg11 & 0x80 != 0)
}

/// Whether a fuel gauge's state of charge means anything for this board. An
/// unconfigured BQ27220 assumes a 3000 mAh cell, so its percentage is only
/// used when it has been told the real capacity and what it learned since is
/// plausible.
#[must_use]
pub fn gauge_is_trustworthy(design_mah: u16, full_mah: u16, percent: u16) -> bool {
    design_mah == BOARD_CAPACITY_MAH
        && (BOARD_CAPACITY_MAH / 2..=BOARD_CAPACITY_MAH + BOARD_CAPACITY_MAH / 5).contains(&full_mah)
        && percent <= 100
}

/// Assumed cell plus path resistance, used to take the current's voltage drop
/// (or rise, while charging) out of the measurement. Not measured.
const RESISTANCE_MILLIOHM: i32 = 150;

/// A typical single-cell `LiPo` resting-voltage curve, millivolts to percent.
const CURVE: [(i32, i32); 13] = [
    (3300, 0),
    (3610, 5),
    (3690, 10),
    (3730, 20),
    (3770, 30),
    (3800, 40),
    (3840, 50),
    (3870, 60),
    (3950, 70),
    (3980, 75),
    (4020, 80),
    (4110, 90),
    (4180, 100),
];

/// A rough state of charge from the terminal voltage.
#[must_use]
pub fn percent_from_voltage(voltage_mv: u16, current_ma: i16) -> u8 {
    let resting = i32::from(voltage_mv) - i32::from(current_ma) * RESISTANCE_MILLIOHM / 1000;
    let percent = match CURVE.iter().position(|&(mv, _)| resting < mv) {
        Some(0) => 0,
        Some(above) => {
            let (low_mv, low) = CURVE[above - 1];
            let (high_mv, high) = CURVE[above];
            low + (resting - low_mv) * (high - low) / (high_mv - low_mv)
        }
        None => 100,
    };
    u8::try_from(percent).unwrap_or(0)
}

/// The latest reading, plus the average current over the last time the display
/// was off (which cannot be read off the screen while it happens).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatteryMonitor {
    latest: Option<BatteryReading>,
    off_sum_ma: i64,
    off_samples: u32,
    was_off: bool,
}

impl BatteryMonitor {
    #[must_use]
    pub fn latest(&self) -> Option<BatteryReading> {
        self.latest
    }

    /// Average current and sample count of the last display-off period.
    #[must_use]
    pub fn display_off_average_ma(&self) -> Option<(i64, u32)> {
        (self.off_samples > 0).then(|| (self.off_sum_ma / i64::from(self.off_samples), self.off_samples))
    }

    /// Takes the platform's newest reading. The first sample of a display-off
    /// period is left out: it may date from before the display went off.
    pub fn record(&mut self, reading: Option<BatteryReading>, display_off: bool) {
        let new_sample = reading.map(|r| r.sample) != self.latest.map(|r| r.sample);
        self.latest = reading;
        if !display_off {
            self.was_off = false;
            return;
        }
        let Some(reading) = reading.filter(|_| new_sample) else {
            return;
        };
        if self.was_off {
            self.off_sum_ma += i64::from(reading.current_ma);
            self.off_samples += 1;
        } else {
            self.was_off = true;
            self.off_sum_ma = 0;
            self.off_samples = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(sample: u32, current_ma: i16) -> BatteryReading {
        BatteryReading {
            sample,
            percent: 50,
            estimated: true,
            voltage_mv: 3840,
            current_ma,
            external_power: false,
            charge: ChargeState::NotCharging,
            design_mah: 3000,
            full_mah: 3000,
        }
    }

    #[test]
    fn otg_boost_is_not_external_power() {
        assert!(!on_external_power(0b000_00_000, 0x00));
        assert!(on_external_power(0b001_10_100, 0x00));
        assert!(on_external_power(0b010_11_110, 0x80));
        assert!(on_external_power(0b000_00_000, 0x80), "VBUS_GD alone");
        assert!(!on_external_power(0b111_00_000, 0x00));
        assert!(!on_external_power(0b111_00_000, 0x80));
        assert!(!has_input_source(0b111_00_000));
    }

    #[test]
    fn voltage_estimate_covers_the_range_and_is_monotonic() {
        assert_eq!(percent_from_voltage(0, 0), 0);
        assert_eq!(percent_from_voltage(3300, 0), 0);
        assert_eq!(percent_from_voltage(3840, 0), 50);
        assert_eq!(percent_from_voltage(4180, 0), 100);
        assert_eq!(percent_from_voltage(4400, 0), 100);
        let mut last = 0;
        for mv in (3200..4300).step_by(5) {
            let percent = percent_from_voltage(mv, 0);
            assert!(percent >= last, "not monotonic at {mv}");
            last = percent;
        }
    }

    #[test]
    fn charging_reads_lower_and_load_reads_higher_than_the_terminal_voltage() {
        let rest = percent_from_voltage(3900, 0);
        assert!(percent_from_voltage(3900, 500) < rest);
        assert!(percent_from_voltage(3900, -300) > rest);
    }

    #[test]
    fn an_unconfigured_gauge_is_not_trusted() {
        assert!(!gauge_is_trustworthy(3000, 3000, 50));
        assert!(!gauge_is_trustworthy(1300, 3000, 50));
        assert!(!gauge_is_trustworthy(1300, 1300, 101));
        assert!(gauge_is_trustworthy(1300, 1210, 50));
    }

    #[test]
    fn display_off_average_skips_the_first_sample_and_restarts_each_time() {
        let mut monitor = BatteryMonitor::default();
        monitor.record(Some(reading(1, -100)), false);
        monitor.record(Some(reading(2, -90)), true);
        assert_eq!(monitor.display_off_average_ma(), None);
        monitor.record(Some(reading(3, -40)), true);
        monitor.record(Some(reading(3, -40)), true);
        monitor.record(Some(reading(4, -60)), true);
        monitor.record(Some(reading(5, -110)), false);
        assert_eq!(monitor.display_off_average_ma(), Some((-50, 2)));
        monitor.record(Some(reading(6, -10)), true);
        monitor.record(Some(reading(7, -20)), true);
        assert_eq!(monitor.display_off_average_ma(), Some((-20, 1)));
    }
}
