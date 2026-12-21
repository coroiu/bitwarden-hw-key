//! Idle-screensaver + deep-sleep power policy (epics `ai-bitwarden-hw-key-dje`
//! and `ai-bitwarden-hw-key-194`).
//!
//! Two tiers, both measured from the same "time since last polled input"
//! clock `crate::run::run` already tracks:
//!
//! - **Tier 1 (screensaver)**: after [`DEFAULT_IDLE_TIMEOUT`] (`Ta`) idle,
//!   `run` blanks the display via `crate::platform::DisplaySurface::
//!   set_power`. Shipped in epic `dje` (workstreams 1+2); this module
//!   originally defined only `Ta`.
//! - **Tier 2 (deep sleep)**: after [`DEFAULT_DEEP_SLEEP_TIMEOUT`] (`Tb`,
//!   `Tb` > `Ta` so the screen is already blanked by the time this tier can
//!   fire) idle, `run` additionally calls
//!   `crate::platform::PowerControl::enter_deep_sleep` — but only if
//!   [`IdlePowerSetting`] is enabled and [`DEEP_SLEEP_ARMED`].
//!
//! [`IdlePowerSetting`] is the single persisted toggle covering both tiers:
//! disabling it disables the screensaver AND deep sleep together (by
//! construction — see its `idle_timeout`/`deep_sleep_timeout` methods),
//! matching the epic's "disabling the screensaver disables deep sleep"
//! requirement. `run` itself stays platform- and setting-free: it only
//! ever sees the two `Option<Duration>` values these methods compute,
//! mirroring the existing `idle_timeout: Option<Duration>` seam.

use std::time::Duration;

use crate::platform::Storage;

/// How long the display stays on with no input before `run`'s
/// idle-screensaver tier blanks it (`Ta`). 120 seconds, per Fern's design
/// (2026-08-17) and epic `ai-bitwarden-hw-key-dje`'s stated "~2min" target.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the device stays idle (from the same last-input clock as
/// [`DEFAULT_IDLE_TIMEOUT`], not from when the screen blanked) before
/// `run`'s deep-sleep tier fires (`Tb`), once armed. 600 seconds (10
/// minutes): an arbitrary, conservative `PoC` value — comfortably longer
/// than `Ta` so the screen is always already blanked first, but not tuned
/// against any real battery-life target. Easy to retune later; nothing
/// about the mechanism depends on the exact value.
pub const DEFAULT_DEEP_SLEEP_TIMEOUT: Duration = Duration::from_secs(600);

/// Whether the deep-sleep tier is armed at all, independent of
/// [`IdlePowerSetting::enabled`].
///
/// A deep-sleep wake is a cold boot, which the persisted vault survives.
pub const DEEP_SLEEP_ARMED: bool = true;

/// The persisted idle-power toggle: one bool controlling both power tiers
/// together (epic `ai-bitwarden-hw-key-194`'s "disabling the screensaver
/// disables deep sleep by construction" requirement). `enabled` maps to
/// `idle_timeout = Some(Ta)` (screensaver on); `!enabled` maps to
/// `idle_timeout = None` (screensaver off, matching `run`'s pre-existing
/// "`None` disables it entirely" contract) — deep sleep can never be armed
/// without the screensaver also being on, but the screensaver can be on
/// without deep sleep being armed (see [`DEEP_SLEEP_ARMED`]).
///
/// This is the settings *model* only — the Settings-screen UI toggle that
/// reads/writes it is a separate, later bead (Uma designs it; see epic
/// `194`'s scope notes). Nothing here renders anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdlePowerSetting {
    pub enabled: bool,
}

impl IdlePowerSetting {
    /// `Storage` key this setting persists under. Well under the "<=15
    /// bytes" budget the bead calls for (8 ASCII bytes).
    pub const STORAGE_KEY: &'static str = "idle_pwr";

    /// The `idle_timeout` to hand `crate::run::run`: `Some(Ta)` if enabled
    /// (today's always-on screensaver behavior), `None` if disabled.
    #[must_use]
    pub const fn idle_timeout(&self) -> Option<Duration> {
        if self.enabled {
            Some(DEFAULT_IDLE_TIMEOUT)
        } else {
            None
        }
    }

    /// The `deep_sleep_timeout` to hand `crate::run::run`: `Some(Tb)` only
    /// if this setting is enabled **and** the deep-sleep tier is armed
    /// (see [`DEEP_SLEEP_ARMED`]) — `None` in every other case.
    #[must_use]
    pub fn deep_sleep_timeout(&self) -> Option<Duration> {
        deep_sleep_timeout_for(self.enabled, DEEP_SLEEP_ARMED)
    }

    /// Loads the setting from `storage`, defaulting to
    /// [`IdlePowerSetting::default`] (`enabled: true`, matching the
    /// pre-existing always-on screensaver behavior) if the key is absent
    /// or its value isn't the single-byte shape this type writes —
    /// corrupt/legacy/foreign data under this key is treated the same as
    /// "never saved," never as a hard error (there is nothing sensible to
    /// propagate a `Storage`-read error into here; `get` itself is
    /// infallible per the `Storage` trait).
    #[must_use]
    pub fn load<S: Storage>(storage: &S) -> Self {
        match storage.get(Self::STORAGE_KEY).as_deref() {
            Some([0]) => Self { enabled: false },
            Some([1]) => Self { enabled: true },
            _ => Self::default(),
        }
    }

    /// Persists the setting as a single byte (`0`/`1`) under
    /// [`Self::STORAGE_KEY`].
    ///
    /// # Errors
    ///
    /// Returns `S::Error` if the underlying `Storage::set` write fails
    /// (e.g. an NVS write failure on real hardware).
    pub fn save<S: Storage>(&self, storage: &mut S) -> Result<(), S::Error> {
        storage.set(Self::STORAGE_KEY, vec![u8::from(self.enabled)])
    }
}

impl Default for IdlePowerSetting {
    /// `enabled: true` — reproduces the exact behavior every build had
    /// before this setting existed (`run` always received
    /// `Some(DEFAULT_IDLE_TIMEOUT)` unconditionally), so a fresh device
    /// (or a `Storage` that has never had this key written) is
    /// indistinguishable from earlier firmware.
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// The pure decision [`IdlePowerSetting::deep_sleep_timeout`] delegates
/// to, factored out so it's testable independent of
/// [`DEEP_SLEEP_ARMED`].
fn deep_sleep_timeout_for(enabled: bool, armed: bool) -> Option<Duration> {
    if enabled && armed {
        Some(DEFAULT_DEEP_SLEEP_TIMEOUT)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    #[derive(Default)]
    struct StubStorage {
        value: Option<Vec<u8>>,
    }
    impl Storage for StubStorage {
        type Error = Infallible;
        fn get(&self, key: &str) -> Option<Vec<u8>> {
            assert_eq!(key, IdlePowerSetting::STORAGE_KEY, "must read/write under the documented key");
            self.value.clone()
        }
        fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
            assert_eq!(key, IdlePowerSetting::STORAGE_KEY, "must read/write under the documented key");
            self.value = Some(value);
            Ok(())
        }
    }

    #[test]
    fn default_is_enabled_matching_pre_existing_always_on_behavior() {
        assert_eq!(IdlePowerSetting::default(), IdlePowerSetting { enabled: true });
    }

    #[test]
    fn load_with_no_stored_value_defaults_to_enabled() {
        let storage = StubStorage::default();
        assert_eq!(IdlePowerSetting::load(&storage), IdlePowerSetting { enabled: true });
    }

    #[test]
    fn load_with_a_corrupt_or_foreign_value_falls_back_to_the_default_rather_than_erroring() {
        let storage = StubStorage { value: Some(vec![9, 9, 9]) };
        assert_eq!(IdlePowerSetting::load(&storage), IdlePowerSetting::default());
    }

    #[test]
    fn save_then_load_round_trips_disabled() {
        let mut storage = StubStorage::default();
        IdlePowerSetting { enabled: false }.save(&mut storage).unwrap();
        assert_eq!(IdlePowerSetting::load(&storage), IdlePowerSetting { enabled: false });
    }

    #[test]
    fn save_then_load_round_trips_enabled() {
        let mut storage = StubStorage::default();
        IdlePowerSetting { enabled: true }.save(&mut storage).unwrap();
        assert_eq!(IdlePowerSetting::load(&storage), IdlePowerSetting { enabled: true });
    }

    #[test]
    fn enabled_maps_to_the_screensaver_idle_timeout() {
        assert_eq!(IdlePowerSetting { enabled: true }.idle_timeout(), Some(DEFAULT_IDLE_TIMEOUT));
    }

    #[test]
    fn disabled_maps_to_no_idle_timeout_at_all() {
        assert_eq!(IdlePowerSetting { enabled: false }.idle_timeout(), None);
    }

    #[test]
    fn the_setting_alone_decides_whether_deep_sleep_is_on() {
        assert_eq!(IdlePowerSetting { enabled: true }.deep_sleep_timeout(), Some(DEFAULT_DEEP_SLEEP_TIMEOUT));
        assert_eq!(IdlePowerSetting { enabled: false }.deep_sleep_timeout(), None);
    }

    #[test]
    fn disabled_never_arms_deep_sleep_regardless_of_the_armed_flag() {
        assert_eq!(deep_sleep_timeout_for(false, true), None, "disabling the screensaver must disable deep sleep too");
    }

    #[test]
    fn enabled_and_armed_together_yield_the_deep_sleep_timeout() {
        assert_eq!(deep_sleep_timeout_for(true, true), Some(DEFAULT_DEEP_SLEEP_TIMEOUT));
    }

    #[test]
    fn enabled_but_not_armed_yields_no_deep_sleep_timeout() {
        assert_eq!(deep_sleep_timeout_for(true, false), None);
    }

    #[test]
    fn not_enabled_and_not_armed_yields_no_deep_sleep_timeout() {
        assert_eq!(deep_sleep_timeout_for(false, false), None);
    }
}
