//! `BoardPlatform`: assembles the T-Embed board adapters (a
//! `DisplaySurface`, an `InputSource`, `EspClock`, `NvsStorage`,
//! `VaultBlobStorage` (bead `ai-bitwarden-hw-key-46o.3`), and the
//! USB/BLE `KeyboardOutput` — see
//! `super::typing::BoardKeyboard`) into a concrete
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
use bhk_core::BatteryReading;

use super::battery::BatteryCache;
use super::clock::EspClock;
use super::fido_store::BoardFidoStore;
use super::hw_rng::HardwareRng;
use super::framed_log::SharedUsbLink;
use super::nvs_storage::NvsStorage;
use super::power::BoardPowerControl;
use super::typing::BoardKeyboard;

/// The stored vault's backend.
#[cfg(not(feature = "fido-test-approve"))]
pub type BoardVaultStorage = super::vault_blob_storage::VaultBlobStorage;
/// A build the host can approve requests in never touches the stored vault.
#[cfg(feature = "fido-test-approve")]
pub type BoardVaultStorage = bhk_core::vault_persistence::NoPersistence;

/// The one authenticator, shared by the UI and the FIDO transports.
pub type BoardFido = fido_core::Shared<BoardFidoStore, HardwareRng>;

pub struct BoardPlatform<D: DisplaySurface, I: InputSource> {
    display: D,
    input: I,
    clock: EspClock,
    storage: NvsStorage,
    /// The `VaultStorage` capability (bead `ai-bitwarden-hw-key-46o.3`):
    /// a genuinely separate field from `storage` above, backed by its own
    /// dedicated raw partition rather than aliasing the shared NVS one —
    /// see [`VaultBlobStorage`]'s doc comment.
    vault_storage: BoardVaultStorage,
    /// The `KeyboardOutput` capability: USB and BLE behind one router.
    keyboard: BoardKeyboard,
    /// The `PowerControl` capability (epic `ai-bitwarden-hw-key-194`, the
    /// deep-sleep mechanism). Concrete, mirroring `keyboard` above.
    power: BoardPowerControl,
    /// The `FidoLink` capability.
    fido: BoardFido,
    /// What the battery thread last read.
    battery: BatteryCache,
}

impl<D: DisplaySurface, I: InputSource> BoardPlatform<D, I> {
    /// # Panics
    ///
    /// Panics if [`BoardKeyboard::new`] fails to initialize `NimBLE`
    /// advertising/GATT or to spawn the typing thread — mirrors
    /// how `main.rs` already treats display/encoder init failures
    /// (`St7789Surface::new(...).expect(...)`, `RotaryEncoderInput::new`'s
    /// `?`) as unrecoverable boot failures rather than something this
    /// board adapter can degrade gracefully around.
    #[must_use]
    pub fn new(display: D, input: I, storage: NvsStorage, vault_storage: BoardVaultStorage, power: BoardPowerControl, fido: BoardFido, ble_allowed: bool, bluetooth_on: bool, usb_link: Option<SharedUsbLink>) -> Self {
        let keyboard = BoardKeyboard::new(ble_allowed, bluetooth_on, usb_link).expect("failed to initialize the BLE HID keyboard actuator");
        Self { display, input, clock: EspClock, storage, vault_storage, keyboard, power, fido, battery: BatteryCache::default() }
    }

    pub fn set_battery(&mut self, battery: BatteryCache) {
        self.battery = battery;
    }
}

impl<D: DisplaySurface, I: InputSource> Platform for BoardPlatform<D, I> {
    type Display = D;
    type Input = I;
    type Clock = EspClock;
    type Storage = NvsStorage;
    type Keyboard = BoardKeyboard;
    type Power = BoardPowerControl;
    type Fido = BoardFido;
    /// Bead `ai-bitwarden-hw-key-46o.3`: a real raw-partition-backed
    /// store, no longer aliasing `Storage`/`NvsStorage` (see
    /// `vault_storage`'s doc comment below and `vault_blob_storage`'s module
    /// doc for the full design). See [`BoardVaultStorage`] for test builds.
    type VaultStorage = BoardVaultStorage;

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

    /// Returns the dedicated [`BoardVaultStorage`] field — genuinely
    /// separate from `storage()`'s `NvsStorage` since bead
    /// `ai-bitwarden-hw-key-46o.3` (see that type's doc comment for why
    /// the vault blob moved off the shared NVS partition).
    fn vault_storage(&mut self) -> &mut Self::VaultStorage {
        &mut self.vault_storage
    }

    fn keyboard(&mut self) -> &mut Self::Keyboard {
        &mut self.keyboard
    }

    fn fido(&mut self) -> &mut Self::Fido {
        &mut self.fido
    }

    fn power(&mut self) -> &mut Self::Power {
        &mut self.power
    }

    /// Never waits: the thread only holds the lock to store a sample.
    fn battery(&mut self) -> Option<BatteryReading> {
        *self.battery.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
