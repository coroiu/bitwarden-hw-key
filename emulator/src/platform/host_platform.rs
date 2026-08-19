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

use super::clock::HostClock;
use super::keyboard::SharedCapturingKeyboard;
use super::power::RecordingPowerControl;
use super::storage::FileStorage;

pub struct HostPlatform<D: DisplaySurface, I: InputSource> {
    display: D,
    input: I,
    clock: HostClock,
    storage: FileStorage,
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
}

impl<D: DisplaySurface, I: InputSource> HostPlatform<D, I> {
    #[must_use]
    pub fn new(display: D, input: I, storage: FileStorage, keyboard: SharedCapturingKeyboard, power: RecordingPowerControl) -> Self {
        Self { display, input, clock: HostClock::new(), storage, keyboard, power }
    }
}

impl<D: DisplaySurface, I: InputSource> Platform for HostPlatform<D, I> {
    type Display = D;
    type Input = I;
    type Clock = HostClock;
    type Storage = FileStorage;
    type Keyboard = SharedCapturingKeyboard;
    type Power = RecordingPowerControl;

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

    fn keyboard(&mut self) -> &mut Self::Keyboard {
        &mut self.keyboard
    }

    fn power(&mut self) -> &mut Self::Power {
        &mut self.power
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{HeadlessSurface, NoopInput};
    use bhk_core::platform::{Clock, HidLinkState, KeyboardOutput, OutputRequest, OutputRequestBody, PowerControl, Storage};
    use bhk_core::render::{FrameBuffer565, Navigator, Screen};

    #[test]
    fn a_headless_host_platform_can_be_assembled_and_used_through_the_platform_trait() {
        let storage = FileStorage::new(std::env::temp_dir().join(format!(
            "bhk-emulator-host-platform-test-{}.json",
            uuid::Uuid::new_v4()
        )))
        .unwrap();
        let mut platform = HostPlatform::new(
            HeadlessSurface::new(),
            NoopInput::new(),
            storage,
            SharedCapturingKeyboard::new(),
            RecordingPowerControl::new(),
        );

        // Exercise every accessor through the `Platform` trait object,
        // proving the bundle actually satisfies the trait, not just that
        // the struct compiles standalone.
        assert!(platform.input().poll().is_empty());
        let _now = platform.clock().now();
        assert_eq!(platform.storage().get("missing"), None);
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
}
