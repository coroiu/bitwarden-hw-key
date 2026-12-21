use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use fido_core::authenticator::Authenticator;
use fido_core::test_client::{MakeCredentialRequest, MemStore};
use rand_core::{CryptoRng, RngCore};

use embedded_graphics::prelude::Point;

use super::*;
use crate::app::App;
use crate::fido::test_support::*;
use crate::fido::{now_ms, FidoLink, NoFido, Transport};
use crate::input::NavIntent::{self, Activate, Back, Next, Prev};
use crate::platform::DisplayPower;
use crate::render::theme::palette;
use crate::run::{run, serve_security_key};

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
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *byte = (self.0 >> 33) as u8;
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for TestRng {}

pub(crate) fn rng(seed: u64) -> PinRng {
    Rc::new(RefCell::new(TestRng(seed)))
}

type Done = Rc<RefCell<Vec<String>>>;

fn recorder() -> (Done, impl FnOnce(String) -> Action + 'static) {
    let done = Done::default();
    let record = Rc::clone(&done);
    (done, move |pin| {
        record.borrow_mut().push(pin);
        Action::PopView
    })
}

/// The detents that move the wheel from where it is to `target`.
fn turn_to(view: &mut PinEntryView, target: u8) {
    for _ in 0..WHEEL {
        if view.selected == target {
            return;
        }
        view.on_intent(Next);
    }
    panic!("position {target} is not reachable from {}", view.selected);
}

fn take(view: &mut PinEntryView, target: u8) -> Action {
    turn_to(view, target);
    view.on_focus(FocusEvent::Activated)
}

fn enter(view: &mut PinEntryView, pin: &str) -> Action {
    for digit in pin.bytes() {
        assert!(matches!(take(view, digit - b'0'), Action::None));
    }
    take(view, CONFIRM)
}

fn requested(action: Action) -> PinRequest {
    match action {
        Action::Pin(request) => request,
        _ => panic!("expected a PIN request"),
    }
}

fn wrong(retries_left: u8) -> FidoError {
    FidoError::Pin(PinError::Wrong { retries_left })
}

/// The first `count` digits `seed` puts the wheel on.
fn draws(seed: u64, count: usize) -> Vec<u8> {
    let source = rng(seed);
    (0..count).map(|_| random_digit(&source)).collect()
}

#[test]
fn an_entry_starts_at_a_random_digit_from_the_injected_rng() {
    let starts: Vec<u8> = (0..8)
        .map(|seed| PinEntryView::verify(rng(seed), |_| Action::None).selected)
        .collect();
    let expected: Vec<u8> = (0..8).map(|seed| draws(seed, 1)[0]).collect();
    assert_eq!(starts, expected);
    assert!(starts.windows(2).any(|w| w[0] != w[1]), "{starts:?}");
}

#[test]
fn the_wheel_stays_on_a_digit_until_the_pin_is_full() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    turn_to(&mut view, 6);
    for _ in 0..7 {
        view.on_focus(FocusEvent::Activated);
        assert_eq!(view.selected, 6);
    }
    view.on_focus(FocusEvent::Activated);
    assert_eq!((view.digits.as_str(), view.selected), ("66666666", CONFIRM));
}

#[test]
fn the_wheel_stays_on_delete_while_there_is_something_to_delete() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    for _ in 0..8 {
        take(&mut view, 2);
    }
    turn_to(&mut view, DELETE);
    for left in (1..8).rev() {
        view.on_focus(FocusEvent::Activated);
        assert_eq!((view.digits.len(), view.selected), (left, DELETE));
    }
    // Nothing left: the first slot again, on a fresh random digit.
    view.on_focus(FocusEvent::Activated);
    assert!(view.digits.is_empty());
    assert_eq!(view.selected, draws(1, 2)[1]);
}

#[test]
fn every_new_step_and_restart_draws_a_new_digit() {
    let expected = draws(1, 8);
    let mut view = PinEntryView::change(rng(1), |_| Action::None);
    let mut drawn = 1;
    let mut fresh = |view: &PinEntryView, when: &str| {
        assert_eq!(view.selected, expected[drawn], "{when}");
        drawn += 1;
    };

    enter(&mut view, "1234");
    fresh(&view, "confirmed");
    view.on_fido_result(Err(&wrong(7)));
    fresh(&view, "wrong PIN");
    enter(&mut view, "1234");
    fresh(&view, "confirmed again");
    view.on_fido_result(Ok(()));
    fresh(&view, "new PIN step");
    enter(&mut view, "5678");
    fresh(&view, "repeat step");
    view.on_sleep();
    fresh(&view, "sleep");

    let start = Instant::now();
    view.on_fido_status(&cooling(30), start);
    view.tick(start + Duration::from_secs(30));
    fresh(&view, "cooldown over");
}

#[test]
fn a_mismatch_restarts_on_a_new_digit() {
    let mut view = PinEntryView::set_new(rng(1), |_| Action::None);
    enter(&mut view, "1234");
    enter(&mut view, "1235");
    // Start, repeat step, the second confirm, the restart.
    assert_eq!(view.selected, draws(1, 4)[3]);
}

#[test]
fn the_wheel_cycles_digits_delete_and_confirm_both_ways() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    turn_to(&mut view, 0);
    let mut seen = Vec::new();
    for _ in 0..13 {
        seen.push(view.selected);
        view.on_intent(Next);
    }
    assert_eq!(seen, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, DELETE, CONFIRM, 0]);
    turn_to(&mut view, 0);
    view.on_intent(Prev);
    assert_eq!(view.selected, CONFIRM);
    view.on_intent(NavIntent::NextN(3));
    assert_eq!(view.selected, 2);
}

#[test]
fn confirm_needs_four_digits() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    for digit in [1, 2, 3] {
        take(&mut view, digit);
        assert!(matches!(take(&mut view, CONFIRM), Action::None));
        assert_eq!(view.digits.len(), usize::from(digit), "Confirm did nothing");
    }
    take(&mut view, 4);
    assert_eq!(
        requested(take(&mut view, CONFIRM)),
        PinRequest::Verify("1234".into())
    );
}

#[test]
fn at_eight_digits_only_delete_and_confirm_are_reachable() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    for _ in 0..8 {
        take(&mut view, 7);
    }
    assert_eq!(view.selected, CONFIRM);
    let mut seen = Vec::new();
    for intent in [Next, Next, Prev, Prev, Prev] {
        view.on_intent(intent);
        seen.push(view.selected);
    }
    assert_eq!(seen, [DELETE, CONFIRM, DELETE, CONFIRM, DELETE]);
    assert_eq!(
        requested(take(&mut view, CONFIRM)),
        PinRequest::Verify("77777777".into())
    );
}

#[test]
fn delete_removes_the_last_digit_and_does_nothing_when_empty() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    assert!(!view.is_enabled(DELETE));
    take(&mut view, DELETE);
    assert!(view.digits.is_empty());
    for digit in [1, 2, 3, 4, 5] {
        take(&mut view, digit);
    }
    take(&mut view, DELETE);
    take(&mut view, DELETE);
    take(&mut view, 9);
    take(&mut view, 8);
    assert_eq!(
        requested(take(&mut view, CONFIRM)),
        PinRequest::Verify("12398".into())
    );
}

#[test]
fn long_press_cancels_even_while_input_is_ignored() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    assert!(view.captures_back());
    assert!(matches!(view.on_intent(Back), Action::PopView));
    view.on_fido_status(&cooling(30), Instant::now());
    assert!(matches!(view.on_intent(Back), Action::PopView));
}

#[test]
fn input_is_ignored_until_the_outcome_arrives() {
    let (done, on_done) = recorder();
    let mut view = PinEntryView::verify(rng(1), on_done);
    requested(enter(&mut view, "1234"));
    let before = (view.selected, view.digits.clone());
    for intent in [Next, Activate] {
        view.on_intent(intent);
    }
    assert!(matches!(view.on_focus(FocusEvent::Activated), Action::None));
    assert_eq!((view.selected, view.digits.clone()), before);

    assert!(matches!(view.on_fido_result(Ok(())), Action::PopView));
    assert_eq!(*done.borrow(), ["1234"]);
    // A second outcome is nobody's.
    assert!(matches!(view.on_fido_result(Ok(())), Action::None));
}

#[test]
fn a_wrong_pin_says_how_many_tries_are_left() {
    let (done, on_done) = recorder();
    let mut view = PinEntryView::verify(rng(1), on_done);
    requested(enter(&mut view, "1111"));
    view.on_fido_result(Err(&wrong(7)));
    assert_eq!(view.message.as_deref(), Some("Wrong PIN - 7 tries left"));
    assert!(view.digits.is_empty());
    requested(enter(&mut view, "1111"));
    view.on_fido_result(Err(&wrong(1)));
    assert_eq!(view.message.as_deref(), Some("Wrong PIN - 1 try left"));
    assert!(done.borrow().is_empty());
}

#[test]
fn setting_a_pin_takes_it_twice_and_a_mismatch_restarts() {
    let (done, on_done) = recorder();
    let mut view = PinEntryView::set_new(rng(1), on_done);
    assert_eq!(view.step, Step::New);
    assert!(matches!(enter(&mut view, "1234"), Action::None));
    assert_eq!(view.step, Step::Repeat);
    assert!(matches!(enter(&mut view, "1235"), Action::None));
    assert_eq!(
        (view.step, view.message.as_deref()),
        (Step::New, Some(MISMATCH))
    );
    assert!(view.digits.is_empty());

    // Nothing of the failed round counts.
    assert!(matches!(enter(&mut view, "5678"), Action::None));
    assert_eq!(view.message, None);
    assert_eq!(
        requested(enter(&mut view, "5678")),
        PinRequest::Set("5678".into())
    );
    view.on_fido_result(Ok(()));
    assert_eq!(*done.borrow(), ["5678"]);
}

#[test]
fn changing_a_pin_verifies_the_current_one_before_taking_the_new_one_twice() {
    let (done, on_done) = recorder();
    let mut view = PinEntryView::change(rng(1), on_done);
    assert_eq!(view.step, Step::Current);
    assert_eq!(
        requested(enter(&mut view, "0000")),
        PinRequest::Verify("0000".into())
    );
    view.on_fido_result(Err(&wrong(7)));
    assert_eq!(view.step, Step::Current);

    requested(enter(&mut view, "1234"));
    assert!(matches!(view.on_fido_result(Ok(())), Action::None));
    assert_eq!(view.step, Step::New);
    enter(&mut view, "5678");
    enter(&mut view, "8765");
    assert_eq!(
        (view.step, view.message.as_deref()),
        (Step::New, Some(MISMATCH))
    );
    enter(&mut view, "5678");
    assert_eq!(
        requested(enter(&mut view, "5678")),
        PinRequest::Change {
            current: "1234".into(),
            new: "5678".into()
        }
    );
    assert!(done.borrow().is_empty());
    view.on_fido_result(Ok(()));
    assert_eq!(*done.borrow(), ["5678"]);
}

#[test]
fn an_approval_carries_the_pin_for_the_link_to_verify() {
    let mut view = PinEntryView::approve(9, Some(1), rng(1));
    match enter(&mut view, "4321") {
        Action::Answer { prompt_id, answer } => {
            assert_eq!(prompt_id, 9);
            assert_eq!(
                answer,
                PromptAnswer::Approve {
                    account: Some(1),
                    pin: Some("4321".into())
                }
            );
        }
        _ => panic!("expected an answer"),
    }
}

#[test]
fn pins_never_show_in_debug_output() {
    let request = PinRequest::Change {
        current: "1234".into(),
        new: "5678".into(),
    };
    let printed = format!(
        "{request:?} {:?} {:?}",
        PinRequest::Verify("1234".into()),
        PinRequest::Set("5678".into())
    );
    assert!(
        !printed.contains("1234") && !printed.contains("5678"),
        "{printed}"
    );
}

fn cooling(seconds: u64) -> FidoStatus {
    FidoStatus {
        pin_set: true,
        pin_cooldown: Duration::from_secs(seconds),
        ..FidoStatus::default()
    }
}

#[test]
fn a_cooldown_counts_down_on_tick_and_ignores_input() {
    let start = Instant::now();
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    assert!(view.on_fido_status(&cooling(30), start));
    assert_eq!(view.cooldown_secs, 30);
    assert_eq!(
        view.chrome_contribution().unwrap().hint.as_deref(),
        Some(HINT_COOLDOWN)
    );

    let selected = view.selected;
    for intent in [Next, Next, Prev] {
        view.on_intent(intent);
    }
    view.on_focus(FocusEvent::Activated);
    assert_eq!((view.selected, view.digits.as_str()), (selected, ""));

    assert!(!view.tick(start), "same second");
    assert!(view.tick(start + Duration::from_millis(1500)));
    assert_eq!(view.cooldown_secs, 29);
    assert!(view.tick(start + Duration::from_secs(30)));
    assert!(view.cooldown_until.is_none());
    take(&mut view, 3);
    assert_eq!(view.digits, "3");
}

#[test]
fn sleep_drops_a_partly_typed_pin_and_restarts_the_flow() {
    let mut view = PinEntryView::change(rng(1), |_| Action::None);
    requested(enter(&mut view, "1234"));
    view.on_fido_result(Ok(()));
    enter(&mut view, "5678");
    take(&mut view, 9);
    assert_eq!((view.step, view.digits.as_str()), (Step::Repeat, "9"));

    view.on_sleep();

    assert_eq!(view.step, Step::Current);
    assert!(view.digits.is_empty() && view.current.is_empty() && view.first.is_empty());
}

#[test]
fn a_locked_pin_takes_no_input() {
    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    let locked = FidoStatus {
        pin_set: true,
        pin_locked: true,
        ..FidoStatus::default()
    };
    assert!(view.on_fido_status(&locked, Instant::now()));
    assert!(!view.on_fido_status(&locked, Instant::now()), "unchanged");
    let selected = view.selected;
    view.on_intent(Next);
    view.on_focus(FocusEvent::Activated);
    assert_eq!((view.selected, view.digits.as_str()), (selected, ""));
    assert_eq!(
        view.chrome_contribution().unwrap().hint.as_deref(),
        Some(HINT_LOCKED)
    );
    assert!(matches!(view.on_intent(Back), Action::PopView));
}

// Through the app and the run loop, against the real authenticator.

type Real = fido_core::Shared<MemStore, TestRng>;

fn real(pin: Option<&str>) -> Real {
    let link: Real = Arc::new(Mutex::new(Authenticator::new(
        MemStore::default(),
        TestRng(1),
        now_ms(),
    )));
    if let Some(pin) = pin {
        link.clone().set_pin(pin).unwrap();
    }
    link
}

/// The intents that enter `digits` and confirm, given the view's RNG seed.
pub(crate) fn typing(seed: u64, digits: &str) -> Vec<NavIntent> {
    let mut shadow = PinEntryView::verify(rng(seed), |_| Action::None);
    let mut intents = Vec::new();
    for target in digits.bytes().map(|d| d - b'0').chain([CONFIRM]) {
        while shadow.selected != target {
            shadow.on_intent(Next);
            intents.push(Next);
        }
        intents.push(Activate);
        if target != CONFIRM {
            shadow.press();
        }
    }
    intents
}

/// The intents that type every entry of a flow into `shadow`, a view like the
/// one under test and on an equal RNG. Every PIN is assumed accepted.
pub(crate) fn typing_flow(mut shadow: PinEntryView, pins: &[&str]) -> Vec<NavIntent> {
    let mut intents = Vec::new();
    for pin in pins {
        for target in pin.bytes().map(|d| d - b'0').chain([CONFIRM]) {
            while shadow.selected != target {
                shadow.on_intent(Next);
                intents.push(Next);
            }
            intents.push(Activate);
            shadow.press();
        }
        let _ = shadow.on_fido_result(Ok(()));
    }
    intents
}

/// Runs the loop, feeding one intent per iteration, then `spare` more.
fn feed<F: FidoLink>(
    platform: &mut TestPlatform<F>,
    app: &mut App,
    intents: &[NavIntent],
    spare: usize,
) {
    let input = platform.input.clone();
    let mut i = 0;
    run(
        platform,
        app,
        &mut LiveSync::default(),
        Duration::ZERO,
        None,
        None,
        || {
            if let Some(&intent) = intents.get(i) {
                input.0.borrow_mut().push(intent);
            }
            i += 1;
            i <= intents.len() + spare
        },
    );
}

#[test]
fn run_verifies_the_pin_and_hands_the_outcome_back_to_the_widget() {
    let link = real(Some("1234"));
    let mut app = App::new(320, 170, Vec::new());
    let (done, on_done) = recorder();
    app.push_screen_for_test(pin_entry_screen(PinEntryView::verify(rng(5), on_done)));
    let mut platform = TestPlatform::new(link.clone());

    // The RNG keeps going after a wrong PIN, so both rounds are typed at once.
    let mut shadow_digits = typing(5, "1111");
    feed(&mut platform, &mut app, &shadow_digits, 1);
    assert_eq!(link.clone().status().pin_retries_left, 7);
    assert_eq!(app.navigator_depth(), 2);
    assert!(done.borrow().is_empty());

    // Back out and in again for a fresh, known RNG.
    shadow_digits = typing(6, "1234");
    app.handle_input(vec![Back]);
    let (done, on_done) = recorder();
    app.push_screen_for_test(pin_entry_screen(PinEntryView::verify(rng(6), on_done)));
    feed(&mut platform, &mut app, &shadow_digits, 1);
    assert_eq!(*done.borrow(), ["1234"]);
    assert_eq!(app.navigator_depth(), 1);
    let status = link.clone().status();
    assert!(status.pin_unlocked);
    assert_eq!(status.pin_retries_left, 8);
}

/// Whether the wrong-PIN line (the only red text) is on screen.
fn shows_an_error(app: &mut App) -> bool {
    let frame = app.render();
    (0..320).any(|x| (40..56).any(|y| frame.pixel(Point::new(x, y)) == palette::STATUS_ERROR))
}

#[test]
fn an_approval_with_a_wrong_pin_keeps_the_request_and_says_so() {
    let mut fido = FakeFido::default();
    fido.0.borrow_mut().refusals.push_back(wrong(7));
    fido.ask(4, "example.com");
    let mut app = App::new(320, 170, Vec::new());
    // The request screen will open this over itself.
    app.present_interrupt(pin_entry_screen(PinEntryView::approve(4, None, rng(3))));

    app.handle_input(typing(3, "1111"));
    serve_security_key(&mut fido, &mut app);
    assert!(fido.0.borrow().prompt.is_some());
    assert!(shows_an_error(&mut app));

    assert_eq!(
        fido.0.borrow().answers,
        vec![(
            4,
            PromptAnswer::Approve {
                account: None,
                pin: Some("1111".into())
            }
        )]
    );
    // The view takes input again: the wheel turns.
    let wheel = |app: &mut App| {
        let frame = app.render();
        (0..320)
            .flat_map(|x| (84..140).map(move |y| Point::new(x, y)))
            .map(|at| frame.pixel(at))
            .collect::<Vec<_>>()
    };
    let before = wheel(&mut app);
    app.handle_input(vec![Next]);
    assert_ne!(before, wheel(&mut app));
}

#[test]
fn the_unlock_window_survives_screen_sleep_but_nfc_mode_does_not() {
    let mut link = real(Some("1234"));
    // Opens the window, and NFC mode.
    link.start_nfc_mode("1234").unwrap();
    assert!(link.status().pin_unlocked && link.status().nfc_mode);

    let needs_pin = |link: &mut Real, rp: &str| {
        let mut request = MakeCredentialRequest::new(rp, b"user");
        request.uv = Some(true);
        let _ = link
            .lock()
            .unwrap()
            .begin(&request.to_bytes(), Transport::Usb, now_ms());
        let pending = link.pending_prompt().unwrap();
        link.resolve(pending.prompt.id, PromptAnswer::Deny).unwrap();
        pending.prompt.needs_pin
    };
    assert!(
        !needs_pin(&mut link, "a.example"),
        "inside the window a press is enough"
    );

    let mut app = App::new(320, 170, Vec::new());
    let mut platform = TestPlatform::new(link.clone());
    let (clock, shown) = (platform.clock.clone(), platform.display.clone());
    let mut i = 0;
    run(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Duration::ZERO,
        Some(Duration::from_secs(10)),
        None,
        || {
            i += 1;
            if i == 2 {
                clock.advance(Duration::from_secs(11));
            }
            i <= 3
        },
    );

    // NFC mode holds the screen on until it ends, so end it and sleep again.
    link.end_nfc_mode();
    let mut i = 0;
    run(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Duration::ZERO,
        Some(Duration::from_secs(10)),
        None,
        || {
            i += 1;
            if i == 2 {
                clock.advance(Duration::from_secs(11));
            }
            i <= 3
        },
    );
    assert!(shown.0.borrow().power.contains(&DisplayPower::Off));
    assert!(link.status().pin_unlocked);
    assert!(!link.status().nfc_mode);
    assert!(!needs_pin(&mut link, "b.example"));
}

#[test]
fn the_link_supplies_the_wheel_rng() {
    let mut link = real(None);
    let source = link.pin_rng().unwrap();
    let digits: Vec<u8> = (0..32).map(|_| random_digit(&source)).collect();
    assert!(digits.iter().all(|&d| d < 10));
    assert!(digits.windows(2).any(|w| w[0] != w[1]));
    assert!(NoFido.pin_rng().is_none());
}

#[test]
fn the_request_screen_follows_the_time_left() {
    let fido = FakeFido::default();
    fido.ask(1, "example.com");
    let mut app = App::new(320, 170, Vec::new());
    let mut platform = TestPlatform::new(fido.clone());
    let shown = platform.display.clone();

    let script = fido.clone();
    let mut first = Vec::new();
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
            if i == 3 {
                first = shown.0.borrow().frame.clone();
                script.0.borrow_mut().prompt.as_mut().unwrap().remaining = Duration::from_secs(12);
            }
            i <= 3
        },
    );
    assert_ne!(first, shown.0.borrow().frame);
}

// Screenshots.

fn dump(app: &mut App, name: &str) -> PathBuf {
    dump_screen(app, &format!("pin-{name}"))
}

fn showing(view: PinEntryView, status: FidoStatus) -> App {
    let mut app = App::new(320, 170, Vec::new());
    app.present_interrupt(pin_entry_screen(view));
    app.deliver_fido_status(&status, Instant::now());
    app
}

#[test]
fn screenshots() {
    let ok = FidoStatus {
        pin_set: true,
        pin_retries_left: 8,
        ..FidoStatus::default()
    };
    let at = |digits: &str, selected: u8| {
        let mut view = PinEntryView::verify(rng(1), |_| Action::None);
        view.digits = digits.to_owned();
        view.selected = selected;
        view
    };
    dump(&mut showing(at("", 8), ok), "01-empty");
    dump(&mut showing(at("12", 0), ok), "02-two-digits");
    dump(&mut showing(at("12", CONFIRM), ok), "03-confirm-disabled");
    dump(&mut showing(at("1234", CONFIRM), ok), "04-confirm");
    dump(&mut showing(at("1234", DELETE), ok), "05-delete");
    dump(&mut showing(at("12345678", CONFIRM), ok), "06-full");

    let mut view = PinEntryView::set_new(rng(1), |_| Action::None);
    enter(&mut view, "1234");
    enter(&mut view, "4321");
    dump(&mut showing(view, ok), "07-mismatch");

    let mut view = PinEntryView::change(rng(1), |_| Action::None);
    enter(&mut view, "1234");
    view.on_fido_result(Err(&wrong(7)));
    dump(&mut showing(view, ok), "08-wrong-current");

    let mut view = PinEntryView::verify(rng(1), |_| Action::None);
    enter(&mut view, "1234");
    view.on_fido_result(Err(&wrong(5)));
    dump(&mut showing(view, cooling(30)), "09-cooldown");
    dump(
        &mut showing(PinEntryView::verify(rng(1), |_| Action::None), cooling(300)),
        "10-cooldown-long",
    );
    let locked = FidoStatus {
        pin_locked: true,
        ..ok
    };
    dump(
        &mut showing(PinEntryView::verify(rng(1), |_| Action::None), locked),
        "11-locked",
    );

    let mut app = showing(PinEntryView::change(rng(1), |_| Action::None), ok);
    app.set_test_build(true);
    dump(&mut app, "12-test-build");
}
