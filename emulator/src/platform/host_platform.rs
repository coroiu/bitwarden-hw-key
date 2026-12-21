//! `HostPlatform<D, I>`: the minimal wiring needed to instantiate a
//! `bhk_core::platform::Platform` on the host, generic over which
//! `DisplaySurface` (`D`) and `InputSource` (`I`) back it — the headless
//! and windowed run modes plug in `HeadlessSurface`/`NoopInput` or
//! `MinifbSurface`/`WindowedInput` respectively, sharing the same `Clock`
//! and `Storage` implementations either way.
//!
//! This exists to prove the capability-bundle trait actually assembles and
//! to give `emulator/examples/render_via_surfaces.rs` and
//! `emulator/tests/surface_parity.rs` something concrete to construct. It
//! is deliberately **not** the unified main loop (W7): nothing here polls
//! input, dispatches it to a `Navigator`, and re-renders in a loop. That
//! wiring — generic over `Platform` so it's shared by all three run modes
//! — is W7's job.

use bhk_core::platform::{DisplaySurface, InputSource, Platform};
use bhk_core::BatteryReading;

use crate::fido::{self, EmulatorFido};

use super::battery::SimulatedBattery;
use super::clock::HostClock;
use super::keyboard::SharedCapturingKeyboard;
use super::power::RecordingPowerControl;
use super::storage::FileStorage;

pub struct HostPlatform<D: DisplaySurface, I: InputSource> {
    display: D,
    input: I,
    clock: HostClock,
    storage: FileStorage,
    /// The `VaultStorage` capability (bead `ai-bitwarden-hw-key-46o.1`,
    /// Ada's design on epic `ai-bitwarden-hw-key-46o`): a SECOND, distinct
    /// `FileStorage` instance backed by its own file
    /// (`./data/vault_store.json`, vs. `storage` above's
    /// `./data/kv_store.json`) so the synced vault blob lives in its own
    /// store, genuinely separate from small settings (e.g.
    /// `crate::power::IdlePowerSetting`) — not just a second accessor onto
    /// the same backing file. See `bhk_core::platform::Platform`'s doc
    /// comment for why the two capabilities are split.
    vault_storage: FileStorage,
    /// The `KeyboardOutput` capability. Concrete (not a third generic
    /// parameter like `D`/`I`), mirroring `clock`/`storage` above: there is
    /// exactly one host `KeyboardOutput` impl
    /// ([`SharedCapturingKeyboard`], bead `ai-bitwarden-hw-key-gty.5`),
    /// shared by both the headless and windowed run modes, the same way
    /// `HostClock`/`FileStorage` are. It's a *shared* handle (not owned
    /// outright) because, in headless mode, `GET /api/typed` (served on a
    /// different thread — see `emulator::desktop::http_server::SyncServer`)
    /// needs to observe the exact same captured buffer this field's
    /// `type_text` writes into, mirroring why `display` is a
    /// `SharedHeadlessSurface` rather than a plain `HeadlessSurface` there.
    keyboard: SharedCapturingKeyboard,
    /// The `PowerControl` capability (epic `ai-bitwarden-hw-key-194`, the
    /// deep-sleep mechanism). Concrete, mirroring `keyboard` above — see
    /// [`RecordingPowerControl`]'s doc comment for why the host's
    /// implementation is a recording/no-op stub rather than anything that
    /// actually sleeps the process.
    power: RecordingPowerControl,
    /// The `FidoLink` capability: in memory unless [`HostPlatform::with_fido`]
    /// supplies the one the transports share.
    fido: EmulatorFido,
    /// No battery unless [`HostPlatform::with_battery`] supplies one.
    battery: Option<SimulatedBattery>,
}

impl<D: DisplaySurface, I: InputSource> HostPlatform<D, I> {
    #[must_use]
    pub fn new(
        display: D,
        input: I,
        storage: FileStorage,
        vault_storage: FileStorage,
        keyboard: SharedCapturingKeyboard,
        power: RecordingPowerControl,
    ) -> Self {
        Self { display, input, clock: HostClock::new(), storage, vault_storage, keyboard, power, fido: fido::in_memory(), battery: None }
    }

    /// Reports `battery` as the device's battery.
    #[must_use]
    pub fn with_battery(mut self, battery: SimulatedBattery) -> Self {
        self.battery = Some(battery);
        self
    }

    /// Uses `fido` as the security key.
    #[must_use]
    pub fn with_fido(mut self, fido: EmulatorFido) -> Self {
        self.fido = fido;
        self
    }
}

impl<D: DisplaySurface, I: InputSource> Platform for HostPlatform<D, I> {
    type Display = D;
    type Input = I;
    type Clock = HostClock;
    type Storage = FileStorage;
    type Keyboard = SharedCapturingKeyboard;
    type Power = RecordingPowerControl;
    type Fido = EmulatorFido;
    type VaultStorage = FileStorage;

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

    fn battery(&mut self) -> Option<BatteryReading> {
        self.battery.as_ref().map(SimulatedBattery::reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{HeadlessSurface, NoopInput};
    use bhk_core::platform::{Clock, HidLinkState, KeyboardOutput, OutputRequest, OutputRequestBody, PowerControl, Storage};
    use bhk_core::render::{FrameBuffer565, Navigator, Screen};
    use bhk_core::vault_item::VaultItem;
    use uuid::Uuid;

    fn temp_storage_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bhk-emulator-host-platform-test-{name}-{}.json", Uuid::new_v4()))
    }

    #[test]
    fn a_headless_host_platform_can_be_assembled_and_used_through_the_platform_trait() {
        let storage = FileStorage::new(temp_storage_path("storage")).unwrap();
        let vault_storage = FileStorage::new(temp_storage_path("vault-storage")).unwrap();
        let mut platform = HostPlatform::new(
            HeadlessSurface::new(),
            NoopInput::new(),
            storage,
            vault_storage,
            SharedCapturingKeyboard::new(),
            RecordingPowerControl::new(),
        );

        // Exercise every accessor through the `Platform` trait object,
        // proving the bundle actually satisfies the trait, not just that
        // the struct compiles standalone.
        assert!(platform.input().poll().is_empty());
        let _now = platform.clock().now();
        assert_eq!(platform.storage().get("missing"), None);
        // Bead ai-bitwarden-hw-key-46o.1: `vault_storage` is a genuinely
        // separate store from `storage`, not just a second accessor onto
        // the same backing file -- prove that by writing through one and
        // confirming the other never sees it.
        assert_eq!(platform.vault_storage().get("missing"), None);
        platform.vault_storage().set("probe", vec![1, 2, 3]).unwrap();
        assert_eq!(platform.vault_storage().get("probe"), Some(vec![1, 2, 3]));
        assert_eq!(platform.storage().get("probe"), None, "storage() and vault_storage() must be distinct stores");
        assert_eq!(platform.keyboard().link_state(), HidLinkState::Connected);
        assert!(platform.keyboard().type_text(OutputRequest { body: OutputRequestBody::TypeText("hunter2".to_string()) }));
        assert!(!platform.power().on_external_power());
        platform.power().enter_deep_sleep();
        assert_eq!(platform.power().deep_sleep_call_count(), 1);

        let navigator = Navigator::new(Screen::new("Test", vec![]));
        let mut framebuffer = FrameBuffer565::new(10, 10);
        navigator.render(&mut framebuffer).unwrap();
        platform.display().flush(&framebuffer).unwrap();
    }

    /// Bead `ai-bitwarden-hw-key-46o.1`: proves the whole point of the
    /// seam -- a vault large enough to have exceeded the old shared 64KB
    /// NVS partition (see `bhk_core::vault_persistence`'s module doc's
    /// "NVS sizing" section: ~300 bytes/item with realistic field content
    /// puts 300 items at ~90KB, over the old ceiling) persists and reloads
    /// correctly through `Platform::vault_storage()` on the emulator's
    /// `FileStorage`, which has no such ceiling. 1200 items with realistic
    /// (long) field content is comfortably past that old boundary.
    #[test]
    fn a_large_vault_round_trips_through_vault_storage_past_the_old_64kb_nvs_ceiling() {
        let storage = FileStorage::new(temp_storage_path("storage-large")).unwrap();
        let vault_storage = FileStorage::new(temp_storage_path("vault-storage-large")).unwrap();
        let mut platform = HostPlatform::new(
            HeadlessSurface::new(),
            NoopInput::new(),
            storage,
            vault_storage,
            SharedCapturingKeyboard::new(),
            RecordingPowerControl::new(),
        );

        let items: Vec<VaultItem> = (0..1200)
            .map(|i| VaultItem {
                id: Uuid::new_v4(),
                name: format!("A Realistically Long Service Name For Item {i}"),
                username: format!("someone.with.a.long.username+{i}@example.com"),
                password: format!("a-fairly-long-generated-password-string-{i}!"),
                uri: Some(format!("https://login.example{i}.com/account/sign-in")),
                notes: Some("A realistic notes field with a full sentence of content, matching the heavier-field-content case the old NVS sizing writeup called out as exceeding 64KB.".to_string()),
                passkeys: Vec::new(),
            })
            .collect();

        bhk_core::vault_persistence::save(platform.vault_storage(), &items).expect("save must succeed on the emulator's FileStorage");

        let loaded = bhk_core::vault_persistence::load(platform.vault_storage());
        assert_eq!(loaded, items, "1200 realistic-content items must round-trip exactly through vault_storage()");

        // And `storage()` (settings) must remain untouched by this --
        // proving the split, not just that `vault_storage()` itself works.
        assert_eq!(platform.storage().get(bhk_core::vault_persistence::VAULT_STORAGE_KEY), None);
    }
}
