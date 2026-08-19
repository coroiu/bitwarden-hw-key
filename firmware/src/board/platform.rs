//! `BoardPlatform`: assembles the T-Embed board adapters (a
//! `DisplaySurface`, an `InputSource`, `EspClock`, `NvsStorage`, and the
//! real BLE HID `KeyboardOutput` — see
//! `super::ble_keyboard::BleHidKeyboard`) into a concrete
//! `bhk_core::platform::Platform`, so `main.rs` can hand a single value
//! to the unified `bhk_core::run` loop — the real-target counterpart to
//! `emulator::platform::HostPlatform`.
//!
//! Generic over `Display`/`Input` (WS5, bead ai-bitwarden-hw-key-2ox.5),
//! mirroring `HostPlatform<D, I>`: the default build instantiates
//! `BoardPlatform<St7789Surface, RotaryEncoderInput>` exactly as before,
//! while the off-by-default `remote-verify` feature instantiates
//! `BoardPlatform<remote_verify::CapturingSurface<St7789Surface>,
//! remote_verify::CompositeInput>` instead — a display/input decorator
//! pair that adds the agent verify-seam without touching this type, the
//! `Platform` trait, or `bhk_core::run` at all. Before this bead the type
//! was concrete (`St7789Surface`/`RotaryEncoderInput` only), on the
//! reasoning that "the real-target binary only ever has exactly one
//! display and one input driver" — still true per *build*, just not a
//! single fixed pair of concrete types across all builds.

use bhk_core::platform::{DisplaySurface, InputSource, Platform};

use super::ble_keyboard::BleHidKeyboard;
use super::clock::EspClock;
use super::nvs_storage::NvsStorage;
use super::power::BoardPowerControl;

pub struct BoardPlatform<D: DisplaySurface, I: InputSource> {
    display: D,
    input: I,
    clock: EspClock,
    storage: NvsStorage,
    /// The `KeyboardOutput` capability. Concrete (not a third generic
    /// parameter like `D`/`I`), mirroring `clock`/`storage` above.
    /// [`BleHidKeyboard`] is the real BLE HID actuator (bead
    /// `ai-bitwarden-hw-key-gty.9`), replacing the earlier
    /// `UnavailableKeyboard` placeholder.
    keyboard: BleHidKeyboard,
    /// The `PowerControl` capability (epic `ai-bitwarden-hw-key-194`, the
    /// deep-sleep mechanism). Concrete, mirroring `keyboard` above.
    power: BoardPowerControl,
}

impl<D: DisplaySurface, I: InputSource> BoardPlatform<D, I> {
    /// # Panics
    ///
    /// Panics if [`BleHidKeyboard::new`] fails to initialize NimBLE
    /// advertising/GATT (see that constructor's `# Errors` doc) — mirrors
    /// how `main.rs` already treats display/encoder init failures
    /// (`St7789Surface::new(...).expect(...)`, `RotaryEncoderInput::new`'s
    /// `?`) as unrecoverable boot failures rather than something this
    /// board adapter can degrade gracefully around.
    #[must_use]
    pub fn new(display: D, input: I, storage: NvsStorage, power: BoardPowerControl) -> Self {
        let keyboard = BleHidKeyboard::new().expect("failed to initialize the BLE HID keyboard actuator");
        Self { display, input, clock: EspClock, storage, keyboard, power }
    }
}

impl<D: DisplaySurface, I: InputSource> Platform for BoardPlatform<D, I> {
    type Display = D;
    type Input = I;
    type Clock = EspClock;
    type Storage = NvsStorage;
    type Keyboard = BleHidKeyboard;
    type Power = BoardPowerControl;
    // TODO(ai-bitwarden-hw-key-46o.3): `VaultStorage` is TEMPORARILY the
    // same `NvsStorage` as `Storage` above -- see `vault_storage`'s doc
    // comment below. 46o.3 replaces this with a real raw-partition-backed
    // `VaultBlobStorage` (Ada's design on epic `ai-bitwarden-hw-key-46o`:
    // a dedicated 2MB `vault` data partition via `esp_partition_*` FFI),
    // at which point this line changes to `type VaultStorage =
    // VaultBlobStorage;` and `storage`/`vault_storage` stop aliasing the
    // same field.
    type VaultStorage = NvsStorage;

    fn display(&mut self) -> &mut Self::Display {
        &mut self.display
    }

    fn input(&mut self) -> &mut Self::Input {
        &mut self.input
    }

    fn clock(&self) -> &Self::Clock {
        &self.clock
    }

    fn storage(&mut self) -> &mut Self::Storage {
        &mut self.storage
    }

    /// TEMPORARY (bead `ai-bitwarden-hw-key-46o.1`, until `46o.3` lands):
    /// returns the SAME `NvsStorage` field `storage()` does, so the vault
    /// keeps living in the shared 64KB NVS partition it always has --
    /// this bead only wires the seam + routes `crate::run::run`'s save
    /// call and the boot-load path through `Platform::vault_storage()`,
    /// it does not yet give firmware a genuinely separate large-capacity
    /// store. That's `46o.3`'s job (the raw `vault` partition + a
    /// `VaultBlobStorage` `Storage` impl over it via `esp_partition_*`
    /// FFI, per Ada's design comment on epic `ai-bitwarden-hw-key-46o`).
    /// Aliasing one field behind two accessor methods is safe here: they
    /// are never called concurrently (each call borrows `&mut self`
    /// briefly and the borrow ends before the next), only sequentially.
    fn vault_storage(&mut self) -> &mut Self::VaultStorage {
        &mut self.storage
    }

    fn keyboard(&mut self) -> &mut Self::Keyboard {
        &mut self.keyboard
    }

    fn power(&mut self) -> &mut Self::Power {
        &mut self.power
    }
}
