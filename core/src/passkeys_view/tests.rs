use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rand_core::RngCore;

use super::*;
use crate::app::App;
use crate::fido::test_support::*;
use crate::fido::{FidoError, PinError};
use crate::input::NavIntent::{Activate, Back, Next, Prev};
use crate::run::run;

/// Every PIN entry starts at digit 0.
struct ZeroRng;

impl RngCore for ZeroRng {
    fn next_u32(&mut self) -> u32 {
        0
    }
    fn next_u64(&mut self) -> u64 {
        0
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        dest.fill(0);
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

fn passkey(id: u8, rp_id: &str, user: &str, source: Source) -> PasskeyInfo {
    let device = source == Source::Device;
    PasskeyInfo {
        credential_id: vec![id],
        rp_id: rp_id.to_owned(),
        user_name: Some(user.to_owned()),
        user_display_name: Some(format!("{user} Example")),
        source,
        created_seq: if device { u64::from(id) } else { 0 },
    }
}

fn device(id: u8, rp_id: &str, user: &str) -> PasskeyInfo {
    passkey(id, rp_id, user, Source::Device)
}

fn vault(id: u8, rp_id: &str, user: &str) -> PasskeyInfo {
    passkey(id, rp_id, user, Source::Vault { item_id: None })
}

fn fake(passkeys: Vec<PasskeyInfo>) -> FakeFido {
    let fido = FakeFido::default();
    {
        let mut state = fido.0.borrow_mut();
        state.device = passkeys;
        state.rng = Some(Rc::new(RefCell::new(ZeroRng)));
        state.status.pin_set = true;
        state.status.pin_unlocked = true;
        state.status.pin_retries_left = 8;
    }
    fido
}

/// The app driven the way the run loop drives it.
struct Bench {
    app: App,
    fido: FakeFido,
}

impl Bench {
    fn new(passkeys: Vec<PasskeyInfo>) -> Self {
        let mut bench = Self {
            app: App::new(320, 170, Vec::new()),
            fido: fake(passkeys),
        };
        bench.settle();
        bench
    }

    fn settle(&mut self) {
        crate::run::serve_security_key(&mut self.fido, &mut self.app);
        if self.app.wants_fido_status() {
            let status = self.fido.status();
            self.app.deliver_fido_status(&status, Instant::now());
        }
        self.app.refresh_passkeys(&mut self.fido);
        self.app.tick(Instant::now());
    }

    fn send(&mut self, intents: &[NavIntent]) {
        for &intent in intents {
            self.app.handle_input(vec![intent]);
            self.settle();
        }
    }

    /// Home -> Passkeys.
    fn open_list(&mut self) {
        self.send(&[Next, Activate]);
    }

    fn enter_pin(&mut self, pin: &str) {
        // The wheel stays where it was pressed; Confirm is position 11 of 12.
        let mut at = 0;
        for target in pin.bytes().map(|digit| digit - b'0').chain([11]) {
            self.send(&vec![Next; usize::from((target + 12 - at) % 12)]);
            self.send(&[Activate]);
            at = target;
        }
    }

    fn deletes(&self) -> Vec<(Vec<u8>, String)> {
        self.fido.0.borrow().deletes.clone()
    }

    fn has_color(&mut self, color: Rgb565) -> bool {
        self.app.render().pixels().any(|pixel| pixel.1 == color)
    }
}

#[test]
fn the_list_is_sorted_by_relying_party_and_keeps_its_selection_when_it_changes() {
    let fido = fake(vec![
        vault(1, "zulu.example", "zed"),
        device(2, "mike.example", "bob"),
        device(3, "alpha.example", "amy"),
    ]);
    let mut link = fido.clone();
    let shared = Rc::new(RefCell::new(Passkeys::default()));
    assert!(shared.borrow_mut().refresh(&mut link));
    let order: Vec<u8> = shared
        .borrow()
        .list
        .iter()
        .map(|p| p.credential_id[0])
        .collect();
    assert_eq!(order, [3, 2, 1]);

    let mut view = PasskeyListView::new(Rc::clone(&shared));
    view.on_intent(Next);
    fido.0
        .borrow_mut()
        .device
        .push(device(4, "aaa.example", "new"));
    fido.0.borrow_mut().revision += 1;
    assert!(shared.borrow_mut().refresh(&mut link));
    assert_eq!(view.index(&shared.borrow()), 2, "still on credential 2");
    assert!(
        !shared.borrow_mut().refresh(&mut link),
        "unchanged revision"
    );
}

#[test]
fn a_vault_passkey_has_no_delete_row() {
    let mut bench = Bench::new(vec![vault(1, "vault.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate]);
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(!bench.has_color(palette::STATUS_ERROR));

    bench.send(&[Activate]);
    assert_eq!(bench.app.navigator_depth(), 3, "nothing to activate");
    assert!(bench.fido.0.borrow().pin_requests.is_empty());
    assert!(bench.deletes().is_empty());
}

#[test]
fn a_device_passkey_has_a_delete_row() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate]);
    assert!(bench.has_color(palette::STATUS_ERROR));
}

#[test]
fn delete_is_called_only_after_a_verified_pin_and_a_confirm() {
    let mut bench = Bench::new(vec![
        device(1, "device.example", "alice"),
        vault(2, "vault.example", "bob"),
    ]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    assert_eq!(bench.app.navigator_depth(), 4, "PIN entry");

    bench
        .fido
        .0
        .borrow_mut()
        .refusals
        .push_back(FidoError::Pin(PinError::Wrong { retries_left: 7 }));
    bench.enter_pin("9999");
    assert_eq!(bench.app.navigator_depth(), 4, "still asking for the PIN");
    assert!(bench.deletes().is_empty());

    bench.enter_pin("1234");
    assert_eq!(bench.app.navigator_depth(), 4, "confirm replaced PIN entry");
    assert!(bench.deletes().is_empty(), "not before the confirm");

    // Cancel is the default.
    bench.send(&[Activate]);
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(bench.deletes().is_empty());

    bench.send(&[Activate]);
    bench.enter_pin("1234");
    bench.send(&[Next, Activate]);
    assert_eq!(bench.deletes(), [(vec![1], "1234".to_owned())]);
    assert_eq!(bench.app.navigator_depth(), 2, "back on the list");
    assert_eq!(bench.fido.0.borrow().device.len(), 1);
}

#[test]
fn hold_on_the_confirm_screen_deletes_nothing() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    bench.send(&[Next]);
    // Press and hold in one batch.
    bench.app.handle_input(vec![Activate, Back]);
    bench.settle();
    assert!(bench.deletes().is_empty());
}

#[test]
fn a_refused_delete_says_so_and_stays() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    bench
        .fido
        .0
        .borrow_mut()
        .refusals
        .push_back(FidoError::Storage);
    bench.send(&[Next, Activate]);
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 4);
    assert!(bench.deletes().is_empty());
    dump(&mut bench.app, "7-not-deleted");
    bench.send(&[Activate]);
    assert_eq!(bench.app.navigator_depth(), 3);
}

#[test]
fn sleep_drops_the_accepted_pin_with_the_confirm_screen() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    bench.app.sleep();
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(bench.deletes().is_empty());
}

#[test]
fn the_end_of_the_unlock_window_drops_the_accepted_pin() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 4, "open while unlocked");
    bench.fido.0.borrow_mut().status.pin_unlocked = false;
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(bench.deletes().is_empty());
}

#[test]
fn a_refusal_stays_on_screen_after_the_unlock_window_ends() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    bench
        .fido
        .0
        .borrow_mut()
        .refusals
        .push_back(FidoError::Storage);
    bench.send(&[Next, Activate]);
    bench.fido.0.borrow_mut().status.pin_unlocked = false;
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 4);
}

#[test]
fn the_delete_confirm_names_the_user() {
    let frame = |user: &str| {
        let mut bench = Bench::new(vec![device(1, "device.example", user)]);
        bench.open_list();
        bench.send(&[Activate, Activate]);
        bench.enter_pin("1234");
        let pixels: Vec<_> = bench.app.render().pixels().collect();
        pixels
    };
    assert_ne!(frame("alice"), frame("bob"));
}

#[test]
fn passkeys_sharing_a_credential_id_can_all_be_selected() {
    let fido = fake(vec![
        vault(1, "alpha.example", "amy"),
        vault(1, "bravo.example", "bob"),
        vault(2, "charlie.example", "cat"),
    ]);
    let mut link = fido.clone();
    let shared = Rc::new(RefCell::new(Passkeys::default()));
    shared.borrow_mut().refresh(&mut link);
    let mut view = PasskeyListView::new(Rc::clone(&shared));
    for expected in 1..3 {
        view.on_intent(Next);
        assert_eq!(view.index(&shared.borrow()), expected);
    }
}

/// Puts a security key request over whatever is on screen, lets frames pass,
/// and takes it away again.
fn interrupted(bench: &mut Bench, meanwhile: impl FnOnce(&mut Bench)) {
    let depth = bench.app.navigator_depth();
    bench
        .app
        .present_interrupt(crate::fido_request_view::nfc_mode_screen(
            Duration::from_secs(20),
        ));
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), depth + 1);
    meanwhile(bench);
    bench.app.dismiss_interrupt();
    bench.settle();
}

#[test]
fn an_interrupt_returns_to_each_passkeys_screen() {
    let mut bench = Bench::new(vec![
        device(1, "alpha.example", "amy"),
        device(2, "bravo.example", "bob"),
    ]);
    bench.open_list();
    bench.send(&[Next]);
    interrupted(&mut bench, |_| {});
    assert_eq!(bench.app.navigator_depth(), 2);
    bench.send(&[Activate]);
    interrupted(&mut bench, |_| {});
    assert_eq!(bench.app.navigator_depth(), 3);
    bench.send(&[Activate]);
    interrupted(&mut bench, |_| {});
    assert_eq!(bench.app.navigator_depth(), 4, "PIN entry");
    bench.enter_pin("1234");
    interrupted(&mut bench, |_| {});
    assert_eq!(bench.app.navigator_depth(), 4, "confirm");
    bench.send(&[Next, Activate]);
    assert_eq!(bench.deletes(), [(vec![2], "1234".to_owned())]);
}

#[test]
fn a_passkey_that_goes_away_under_an_interrupt_closes_its_detail() {
    let mut bench = Bench::new(vec![vault(1, "vault.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate]);
    interrupted(&mut bench, |bench| {
        bench.fido.0.borrow_mut().device.clear();
        bench.fido.0.borrow_mut().revision += 1;
        bench.settle();
    });
    assert_eq!(bench.app.navigator_depth(), 2);
}

#[test]
fn an_unlock_window_ending_under_an_interrupt_closes_the_confirm() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate, Activate]);
    bench.enter_pin("1234");
    interrupted(&mut bench, |bench| {
        bench.fido.0.borrow_mut().status.pin_unlocked = false;
    });
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(bench.deletes().is_empty());
}

#[test]
fn without_a_pin_delete_only_explains() {
    let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
    bench.fido.0.borrow_mut().status.pin_set = false;
    bench.open_list();
    bench.send(&[Activate, Activate]);
    dump(&mut bench.app, "8-no-pin");
    assert_eq!(bench.app.navigator_depth(), 4);
    bench.send(&[Activate, Back]);
    assert_eq!(bench.app.navigator_depth(), 3);
    assert!(bench.fido.0.borrow().pin_requests.is_empty());
}

#[test]
fn an_open_detail_leaves_when_its_passkey_goes_away() {
    let mut bench = Bench::new(vec![vault(1, "vault.example", "alice")]);
    bench.open_list();
    bench.send(&[Activate]);
    bench.fido.0.borrow_mut().device.clear();
    bench.fido.0.borrow_mut().revision += 1;
    bench.app.render();
    bench.settle();
    assert_eq!(bench.app.navigator_depth(), 2);
    assert!(bench.app.dirty());
}

#[test]
fn the_run_loop_keeps_the_passkeys_current() {
    let fido = fake(vec![device(1, "device.example", "alice")]);
    let mut platform = TestPlatform::new(fido.clone());
    let input = platform.input.clone();
    let shown = platform.display.clone();
    let mut app = App::new(320, 170, Vec::new());
    let mut frames = Vec::new();
    let mut i = 0;
    run(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Duration::ZERO,
        None,
        None,
        || {
            i += 1;
            match i {
                3 => {
                    frames.push(shown.0.borrow().frame.clone());
                    // As a transport thread would: behind the UI's back.
                    let mut state = fido.0.borrow_mut();
                    state.device.push(device(2, "new.example", "bob"));
                    state.revision += 1;
                }
                5 => {
                    frames.push(shown.0.borrow().frame.clone());
                    input.0.borrow_mut().extend([Next, Activate]);
                }
                _ => {}
            }
            i <= 7
        },
    );
    assert_ne!(frames[0], frames[1], "the Home count changed on screen");
    assert_eq!(app.navigator_depth(), 2);
}

// Screenshots.

fn dump(app: &mut App, name: &str) {
    dump_screen(app, &format!("passkeys-{name}"));
}

#[test]
fn screenshots() {
    let long = "a-very-long-subdomain-name.accounts.eu-central.login.example-company.com";
    let many = vec![
        device(1, "github.com", "octocat"),
        vault(
            2,
            "google.com",
            "someone.with.a.really.long.address@example-company.com",
        ),
        device(3, long, "alice"),
        vault(4, "webauthn.io", "tester"),
        device(5, "xn--bcher-kva.example", "M\u{fc}ller"),
    ];
    let mut bench = Bench::new(many);
    bench.send(&[Next]);
    dump(&mut bench.app, "1-home");
    bench.send(&[Activate]);
    dump(&mut bench.app, "2-list");
    bench.send(&[Next, Next, Next, Next]);
    dump(&mut bench.app, "3-list-end");
    bench.send(&[Prev, Prev, Prev, Prev]);
    bench.send(&[Activate]);
    dump(&mut bench.app, "4-detail-device-long");
    bench.send(&[Activate]);
    bench.enter_pin("1234");
    dump(&mut bench.app, "6-confirm");
    bench.send(&[Activate, Back]);
    bench.send(&[Next, Next, Next, Activate]);
    dump(&mut bench.app, "5-detail-vault");

    let mut empty = Bench::new(Vec::new());
    empty.open_list();
    dump(&mut empty.app, "9-empty");
}

#[test]
fn with_the_pin_cache_off_delete_still_works_and_the_confirm_times_out() {
    for wait in [false, true] {
        let mut bench = Bench::new(vec![device(1, "device.example", "alice")]);
        {
            let mut state = bench.fido.0.borrow_mut();
            state.status.pin_cache = PinCache::OFF;
            state.status.pin_unlocked = false;
        }
        bench.open_list();
        bench.send(&[Activate, Activate]);
        bench.enter_pin("1234");
        bench.settle();
        assert_eq!(bench.app.navigator_depth(), 4, "the confirm stays open");
        if wait {
            let later = std::time::Instant::now() + std::time::Duration::from_secs(61);
            let status = bench.fido.0.borrow().status;
            bench.app.deliver_fido_status(&status, later);
            bench.settle();
            assert_eq!(bench.app.navigator_depth(), 3);
            assert!(bench.deletes().is_empty());
        } else {
            bench.send(&[Next, Activate]);
            assert_eq!(bench.deletes().len(), 1);
        }
    }
}
