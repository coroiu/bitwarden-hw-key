use std::sync::{Arc, Mutex};

use embedded_graphics::prelude::Point;
use fido_core::authenticator::Authenticator;
use fido_core::test_client::{MakeCredentialRequest, MemStore};
use rand_core::{CryptoRng, RngCore};
use uuid::Uuid;

use crate::bluetooth::BluetoothSetting;

use super::*;
use crate::app::App;
use crate::fido::test_support::*;
use crate::fido::{now_ms, FidoLink, NoFido, PromptAnswer, Source, Transport};
use crate::input::NavIntent::{self, Activate, Back, Next};
use crate::pin_entry::tests::{rng, typing_flow};
use crate::pin_entry::PinEntryView;
use crate::run::run;
use crate::vault_item::{VaultItem, VaultPasskey};

/// Deterministic, tests only.
struct TestRng(u64);

impl RngCore for TestRng {
    fn next_u32(&mut self) -> u32 {
        rand_core::impls::next_u32_via_fill(self)
    }
    fn next_u64(&mut self) -> u64 {
        rand_core::impls::next_u64_via_fill(self)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for byte in dest {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            *byte = (self.0 >> 33) as u8;
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for TestRng {}

type Real = fido_core::Shared<MemStore, TestRng>;

/// An authenticator with a PIN and one passkey of its own.
fn real() -> Real {
    let mut link: Real = Arc::new(Mutex::new(Authenticator::new(
        MemStore::default(),
        TestRng(1),
        now_ms(),
    )));
    let mut request = MakeCredentialRequest::new("device.example", b"user");
    request.rk = Some(true);
    let _ = link.lock().unwrap().begin(&request.to_bytes(), Transport::Usb, now_ms());
    let id = link.pending_prompt().expect("a prompt").prompt.id;
    let approve = PromptAnswer::Approve { account: None, pin: None };
    link.resolve(id, approve).unwrap();
    link.set_pin("1234").unwrap();
    link
}

fn items() -> Vec<VaultItem> {
    (0..3)
        .map(|n| VaultItem {
            id: Uuid::new_v4(),
            name: format!("item-{n}"),
            username: "u".into(),
            password: "p".into(),
            uri: None,
            notes: None,
            passkeys: (n == 0)
                .then(|| VaultPasskey {
                    credential_id: vec![9; 16],
                    rp_id: "vault.example".into(),
                    user_handle: vec![1],
                    user_name: None,
                    user_display_name: None,
                    rp_name: None,
                    private_key: vec![0xAB; 8],
                    discoverable: true,
                    counter: 0,
                    creation_date: None,
                })
                .into_iter()
                .collect(),
        })
        .collect()
}

fn count(link: &mut impl FidoLink, source_is_device: bool) -> usize {
    link.list_credentials()
        .iter()
        .filter(|p| (p.source == Source::Device) == source_is_device)
        .count()
}

/// The app in `run`, stepped one iteration at a time on a fake clock.
struct Device<F: FidoLink> {
    app: App,
    platform: TestPlatform<F>,
    sync: LiveSync,
}

impl<F: FidoLink> Device<F> {
    fn new(fido: F) -> Self {
        let sync = LiveSync::default();
        *sync.0.borrow_mut() = items();
        let app = App::new(320, 170, sync.0.borrow().clone());
        let mut device = Self { app, platform: TestPlatform::new(fido), sync };
        device.frame(Vec::new());
        device
    }

    fn frame(&mut self, intents: Vec<NavIntent>) {
        *self.platform.input.0.borrow_mut() = intents;
        let mut left = 1;
        run(&mut self.platform, &mut self.app, &mut self.sync, Duration::ZERO, None, None, || {
            left -= 1;
            left >= 0
        });
    }

    fn send(&mut self, intents: &[NavIntent]) {
        for &intent in intents {
            self.frame(vec![intent]);
        }
    }

    fn wait(&mut self, millis: u64) {
        for _ in 0..millis / 100 {
            self.platform.clock.advance(Duration::from_millis(100));
            self.frame(Vec::new());
        }
    }

    fn button(&mut self, down: bool) {
        self.platform.input.1.set(down);
        self.frame(Vec::new());
    }

    /// Home, Settings, Security key.
    fn open_security(&mut self) {
        self.send(&[Next, Next, Next, Activate, Next, Next, Activate]);
        assert_eq!(self.app.navigator_depth(), 3);
    }

    fn open_reset(&mut self) {
        self.open_security();
        self.send(&[Next, Next, Activate]);
        assert_eq!(self.app.navigator_depth(), 4);
    }

    fn shot(&mut self, name: &str) {
        self.app.mark_dirty();
        dump_screen(&mut self.app, name);
    }

    /// Pixels of the reset bar filled.
    fn fill(&mut self) -> usize {
        self.app.mark_dirty();
        let frame = self.app.render();
        (20..300)
            .filter(|&x| frame.pixel(Point::new(x, 16 + 97)) == palette::STATUS_ERROR)
            .count()
    }
}

fn fake() -> FakeFido {
    let fido = FakeFido::default();
    {
        let mut state = fido.0.borrow_mut();
        state.rng = Some(rng(5));
        state.status.pin_retries_left = 8;
        state.status.nfc_enabled = true;
    }
    fido
}

#[test]
fn a_hold_under_two_seconds_does_not_reset() {
    for trailing in [Some(Activate), Some(Back), None] {
        let mut device = Device::new(fake());
        let fido = device.platform.fido.clone();
        device.open_reset();

        device.button(true);
        device.wait(1900);
        assert!(device.fill() > 250, "the bar follows the hold");
        device.shot("security-04-reset-holding");
        device.button(false);
        device.shot("security-05-reset-cancelled");
        // What the release produces on the device must not reopen anything.
        if let Some(intent) = trailing {
            device.wait(100);
            device.frame(vec![intent]);
        }
        device.wait(1000);

        assert_eq!(fido.0.borrow().destructive_calls, 0, "{trailing:?}");
        assert_eq!(device.app.navigator_depth(), 3, "{trailing:?}: back on Security key");
    }
}

#[test]
fn two_holds_do_not_add_up() {
    let mut device = Device::new(fake());
    let fido = device.platform.fido.clone();
    device.open_reset();
    device.button(true);
    device.wait(1500);
    device.button(false);
    device.button(true);
    device.wait(1500);

    assert_eq!(fido.0.borrow().destructive_calls, 0);
}

#[test]
fn a_full_hold_resets_the_device_passkeys_and_pin_but_not_the_vault() {
    let mut device = Device::new(real());
    let items_before = device.app.vault_items().len();
    let off = BluetoothSetting { enabled: false };
    device.app.set_bluetooth(off);
    off.save(&mut device.platform.storage).unwrap();
    assert_eq!((count(&mut device.platform.fido, true), count(&mut device.platform.fido, false)), (1, 1));
    device.open_reset();
    device.shot("security-03-reset-confirm");

    device.button(true);
    device.wait(2000);

    assert_eq!(count(&mut device.platform.fido, true), 0);
    assert!(!device.platform.fido.status().pin_set);
    assert_eq!(count(&mut device.platform.fido, false), 1);
    assert_eq!(device.app.vault_items().len(), items_before);
    // The reset returns Bluetooth to on; the next frame saves it.
    assert!(device.app.bluetooth().enabled);
    device.frame(Vec::new());
    assert_eq!(BluetoothSetting::load(&device.platform.storage), BluetoothSetting::default());
    device.shot("security-06-reset-done");

    // Letting go after a long hold is a long press: the result stays up.
    device.wait(500);
    device.button(false);
    device.wait(100);
    device.send(&[Back]);
    assert_eq!(device.app.navigator_depth(), 4);
    device.wait(600);
    device.send(&[Activate]);
    assert_eq!(device.app.navigator_depth(), 3);
}

#[test]
fn a_button_already_down_when_the_screen_opens_does_not_count() {
    let mut device = Device::new(fake());
    let fido = device.platform.fido.clone();
    device.open_security();
    device.send(&[Next, Next]);
    device.platform.input.1.set(true);
    device.send(&[Activate]);
    device.wait(3000);

    assert_eq!(fido.0.borrow().destructive_calls, 0);
    assert_eq!(device.fill(), 0);
}

/// One `run` for the whole story, so the input guard stays armed across frames
/// as it does on the device: the button goes down under an interrupt screen
/// and is still down when that screen goes away.
fn hold_that_began_under_an_interrupt(show: fn(&FakeFido), hide: fn(&FakeFido)) {
    let fido = fake();
    let mut device = Device::new(fido.clone());
    device.open_reset();
    let depth = device.app.navigator_depth();
    let clock = device.platform.clock.clone();
    let button = device.platform.input.1.clone();

    let mut frame = 0_u32;
    let script = fido.clone();
    run(&mut device.platform, &mut device.app, &mut device.sync, Duration::ZERO, None, None, || {
        clock.advance(Duration::from_millis(100));
        frame += 1;
        match frame {
            3 => show(&script),
            15 => button.set(true),
            18 => hide(&script),
            _ => {}
        }
        frame < 80
    });

    assert_eq!(fido.0.borrow().destructive_calls, 0);
    assert_eq!(device.app.navigator_depth(), depth);
    assert_eq!(device.fill(), 0);

    // A real release, then a full hold, still resets.
    device.button(false);
    device.button(true);
    device.wait(2100);
    assert_eq!(fido.0.borrow().destructive_calls, 1);
}

#[test]
fn a_hold_begun_under_a_request_screen_never_resets() {
    hold_that_began_under_an_interrupt(
        |fido| fido.ask(1, "example.com"),
        |fido| fido.0.borrow_mut().prompt = None,
    );
}

#[test]
fn a_hold_begun_under_the_nfc_mode_screen_never_resets() {
    hold_that_began_under_an_interrupt(
        |fido| {
            let mut state = fido.0.borrow_mut();
            state.status.nfc_mode = true;
            state.status.nfc_mode_remaining = Duration::from_secs(20);
        },
        |fido| fido.0.borrow_mut().status.nfc_mode = false,
    );
}

#[test]
fn clear_all_items_leaves_the_device_passkeys() {
    let mut device = Device::new(real());
    let before = count(&mut device.platform.fido, true);
    // Settings, "Clear all items", "Clear everything".
    device.send(&[Next, Next, Next, Activate, Next, Activate, Next, Activate]);

    assert!(device.app.vault_items().is_empty());
    assert_eq!(count(&mut device.platform.fido, false), 0);
    assert_eq!(count(&mut device.platform.fido, true), before);
    assert_eq!(before, 1);
}

#[test]
fn the_nfc_row_toggles_the_setting_through_the_link() {
    let mut device = Device::new(real());
    device.open_security();
    device.shot("security-02-screen");
    device.send(&[Next, Activate]);
    assert!(!device.platform.fido.status().nfc_enabled);
    device.shot("security-07-nfc-off");
    device.send(&[Activate]);
    assert!(device.platform.fido.status().nfc_enabled);
}

#[test]
fn set_pin_takes_the_new_pin_twice() {
    let fido = fake();
    let mut device = Device::new(fido.clone());
    device.open_security();
    device.shot("security-08-no-pin");
    device.send(&[Activate]);
    assert_eq!(device.app.navigator_depth(), 4);

    let shadow = PinEntryView::set_new(rng(5), |_| Action::None);
    device.send(&typing_flow(shadow, &["1234", "1234"]));

    assert_eq!(fido.0.borrow().pin_requests, [PinRequest::Set("1234".into())]);
    device.shot("security-09-pin-set");
    device.send(&[Back]);
    assert_eq!(device.app.navigator_depth(), 3);
}

#[test]
fn change_pin_verifies_the_current_one_first() {
    let fido = fake();
    fido.0.borrow_mut().status.pin_set = true;
    let mut device = Device::new(fido.clone());
    device.open_security();
    device.send(&[Activate]);
    let shadow = PinEntryView::change(rng(5), |_| Action::None);
    device.send(&typing_flow(shadow, &["1111", "2222", "2222"]));

    assert_eq!(
        fido.0.borrow().pin_requests,
        [
            PinRequest::Verify("1111".into()),
            PinRequest::Change { current: "1111".into(), new: "2222".into() },
        ]
    );
}

#[test]
fn without_a_security_key_there_is_nothing_to_set() {
    let mut device = Device::new(NoFido);
    device.open_security();
    device.shot("security-10-unavailable");
    device.send(&[Activate, Back]);
    assert_eq!(device.app.navigator_depth(), 2);
}

#[test]
fn settings_screenshot_with_the_test_banner() {
    let mut device = Device::new(real());
    device.app.set_test_build(true);
    device.send(&[Next, Next, Next, Activate, Next, Next]);
    device.shot("security-01-settings");
    device.send(&[Activate, Next, Next, Activate]);
    device.shot("security-11-reset-test-build");
}
