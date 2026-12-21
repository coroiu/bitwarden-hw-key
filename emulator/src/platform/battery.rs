//! A simulated battery, so every run mode shows the indicator. Set over HTTP
//! (`POST /api/battery`).

use std::sync::{Arc, Mutex, PoisonError};

use bhk_core::battery::{BatteryReading, ChargeState, BOARD_CAPACITY_MAH};

/// Clones share the same battery.
#[derive(Clone)]
pub struct SimulatedBattery(Arc<Mutex<BatteryReading>>);

impl SimulatedBattery {
    #[must_use]
    pub fn new() -> Self {
        let battery = Self(Arc::new(Mutex::new(BatteryReading {
            sample: 0,
            percent: 0,
            estimated: false,
            voltage_mv: 0,
            current_ma: 0,
            external_power: false,
            charge: ChargeState::NotCharging,
            design_mah: BOARD_CAPACITY_MAH,
            full_mah: BOARD_CAPACITY_MAH,
        })));
        battery.set(72, false, false);
        battery
    }

    /// Makes up a voltage and current to match.
    pub fn set(&self, percent: u8, external_power: bool, charging: bool) {
        let mut reading = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let percent = percent.min(100);
        reading.sample += 1;
        reading.percent = percent;
        reading.external_power = external_power || charging;
        reading.charge = match (charging, external_power) {
            (true, _) => ChargeState::Charging,
            (false, true) if percent == 100 => ChargeState::Done,
            _ => ChargeState::NotCharging,
        };
        reading.voltage_mv = 3300 + u16::from(percent) * 9;
        reading.current_ma = match (charging, reading.external_power) {
            (true, _) => 480,
            (false, true) => 0,
            (false, false) => -110,
        };
    }

    #[must_use]
    pub fn reading(&self) -> BatteryReading {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for SimulatedBattery {
    fn default() -> Self {
        Self::new()
    }
}
