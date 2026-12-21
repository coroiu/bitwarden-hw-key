//! BQ25896 charger register arithmetic (datasheet SLUSC76C, register maps)
//! and the policy the firmware holds the charger to: fast-charge current
//! capped for the board's cell.
//!
//! The charger's I2C watchdog is disabled. Its expiry puts `ICHG` back to
//! 2048 mA, so servicing it would lose the cap whenever the firmware hangs,
//! sits in safe mode or in download mode. The one exception: the watchdog
//! stays on while `EN_HIZ` is set, as its expiry is what clears `EN_HIZ` if
//! whoever set it is gone.

/// Fast-charge current for the 1300 mAh cell: what `LilyGo`'s factory firmware
/// sets (their stated maximum is 600 mA).
pub const CHARGE_CURRENT_MA: u16 = 512;

/// Bit 7 [`EN_HIZ`].
pub const REG00: u8 = 0x00;
/// Bit 6 [`WD_RST`].
pub const REG03: u8 = 0x03;
/// Bit 7 `EN_PUMPX`, bits 6:0 `ICHG`.
pub const REG04: u8 = 0x04;
/// Bits 5:4 `WATCHDOG`.
pub const REG07: u8 = 0x07;

pub const EN_HIZ: u8 = 0x80;
pub const WD_RST: u8 = 0x40;
const ICHG_MASK: u8 = 0x7f;
const ICHG_STEP_MA: u16 = 64;
const WATCHDOG_MASK: u8 = 0x30;
const WATCHDOG_40S: u8 = 0x10;

/// The fast-charge current a REG04 value selects.
#[must_use]
pub fn charge_current_ma(reg04: u8) -> u16 {
    u16::from(reg04 & ICHG_MASK) * ICHG_STEP_MA
}

/// `reg04` with `ICHG` set to the highest step not above `ma`.
#[must_use]
pub fn with_charge_current(reg04: u8, ma: u16) -> u8 {
    let steps = u8::try_from(ma / ICHG_STEP_MA).unwrap_or(ICHG_MASK).min(ICHG_MASK);
    (reg04 & !ICHG_MASK) | steps
}

#[must_use]
pub fn watchdog_enabled(reg07: u8) -> bool {
    reg07 & WATCHDOG_MASK != 0
}

#[must_use]
pub fn with_watchdog_disabled(reg07: u8) -> u8 {
    reg07 & !WATCHDOG_MASK
}

/// `reg07` with the watchdog at its default period.
#[must_use]
pub fn with_watchdog_40s(reg07: u8) -> u8 {
    with_watchdog_disabled(reg07) | WATCHDOG_40S
}

/// Byte access to the charger's registers.
pub trait ChargerRegisters {
    type Error;

    /// # Errors
    ///
    /// If the transfer fails.
    fn read(&mut self, register: u8) -> Result<u8, Self::Error>;

    /// # Errors
    ///
    /// If the transfer fails.
    fn write(&mut self, register: u8, value: u8) -> Result<(), Self::Error>;
}

/// What [`enforce`] found and left behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enforced {
    pub reg04_before: u8,
    /// Read back from the charger.
    pub reg04_after: u8,
    pub reg07_before: u8,
    /// Read back from the charger.
    pub reg07_after: u8,
    pub hiz: bool,
}

impl Enforced {
    #[must_use]
    pub fn changed(&self) -> bool {
        self.reg04_before != self.reg04_after || self.reg07_before != self.reg07_after
    }

    /// The cap is in place and nothing will undo it.
    #[must_use]
    pub fn settled(&self) -> bool {
        charge_current_ma(self.reg04_after) == CHARGE_CURRENT_MA && !watchdog_enabled(self.reg07_after)
    }
}

/// Brings the charger to the policy above, writing only registers that differ
/// and only the `ICHG` and `WATCHDOG` bits in them.
///
/// # Errors
///
/// The first failed transfer.
pub fn enforce<R: ChargerRegisters>(charger: &mut R) -> Result<Enforced, R::Error> {
    let hiz = charger.read(REG00)? & EN_HIZ != 0;
    let reg07_before = charger.read(REG07)?;
    let reg04_before = charger.read(REG04)?;

    // First, so that the watchdog cannot undo the current written next.
    let reg07 = match (hiz, watchdog_enabled(reg07_before)) {
        (false, true) => with_watchdog_disabled(reg07_before),
        // Nothing else would clear `EN_HIZ`.
        (true, false) => with_watchdog_40s(reg07_before),
        _ => reg07_before,
    };
    if reg07 != reg07_before {
        charger.write(REG07, reg07)?;
    }
    let reg04 = with_charge_current(reg04_before, CHARGE_CURRENT_MA);
    if reg04 != reg04_before {
        charger.write(REG04, reg04)?;
    }

    Ok(Enforced {
        reg04_before,
        reg04_after: charger.read(REG04)?,
        reg07_before,
        reg07_after: charger.read(REG07)?,
        hiz,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    /// Power-on values of REG00..=REG07 that matter here.
    struct Fake {
        regs: [u8; 8],
        writes: Vec<(u8, u8)>,
    }

    impl Fake {
        fn new(reg00: u8, reg04: u8, reg07: u8) -> Self {
            let mut regs = [0; 8];
            regs[usize::from(REG00)] = reg00;
            regs[usize::from(REG04)] = reg04;
            regs[usize::from(REG07)] = reg07;
            Self { regs, writes: Vec::new() }
        }
    }

    impl ChargerRegisters for Fake {
        type Error = Infallible;

        fn read(&mut self, register: u8) -> Result<u8, Infallible> {
            Ok(self.regs[usize::from(register)])
        }

        fn write(&mut self, register: u8, value: u8) -> Result<(), Infallible> {
            self.writes.push((register, value));
            self.regs[usize::from(register)] = value;
            Ok(())
        }
    }

    #[test]
    fn current_steps_keep_the_pump_bit() {
        assert_eq!(charge_current_ma(0x20), 2048);
        assert_eq!(charge_current_ma(0x88), 512);
        assert_eq!(with_charge_current(0x20, 512), 0x08);
        assert_eq!(with_charge_current(0xa0, 512), 0x88);
        assert_eq!(with_charge_current(0x20, 600), 0x09);
        assert_eq!(with_charge_current(0x00, u16::MAX), 0x7f);
    }

    #[test]
    fn watchdog_changes_touch_only_its_bits() {
        assert_eq!(with_watchdog_disabled(0x9d), 0x8d);
        assert_eq!(with_watchdog_40s(0x8d), 0x9d);
        assert_eq!(with_watchdog_40s(0xbd), 0x9d);
    }

    #[test]
    fn power_on_defaults_are_capped_with_the_watchdog_off() {
        let mut charger = Fake::new(0x08, 0x20, 0x9d);
        let done = enforce(&mut charger).unwrap();
        assert_eq!(charger.writes, [(REG07, 0x8d), (REG04, 0x08)]);
        assert_eq!((done.reg04_before, done.reg04_after), (0x20, 0x08));
        assert!(done.changed() && done.settled());

        charger.writes.clear();
        let again = enforce(&mut charger).unwrap();
        assert!(charger.writes.is_empty() && !again.changed() && again.settled());
    }

    #[test]
    fn the_watchdog_is_left_to_clear_hiz() {
        let mut charger = Fake::new(0x88, 0x20, 0x9d);
        let done = enforce(&mut charger).unwrap();
        assert_eq!(charger.writes, [(REG04, 0x08)]);
        assert!(done.hiz && !done.settled());

        let mut stuck = Fake::new(0x88, 0x08, 0x8d);
        enforce(&mut stuck).unwrap();
        assert_eq!(stuck.writes, [(REG07, 0x9d)]);
    }
}
