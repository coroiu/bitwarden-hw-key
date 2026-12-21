use std::sync::{Arc, Mutex};

use fido_core::authenticator::Authenticator;
use fido_core::test_client::{MakeCredentialRequest, MemStore};
use rand_core::{CryptoRng, RngCore};
use uuid::Uuid;

use super::*;
use crate::app::App;
use crate::fido::test_support::*;
use crate::fido::{now_ms, FidoLink, Transport};
use crate::input::NavIntent::{self, Activate, Back, Next, NextN, Prev};
use crate::pin_entry::tests::{rng, typing};
use crate::run::{run, serve_security_key};
use crate::sync_source::SyncSource;
use crate::vault_item::VaultItem;

const LONG_SITE: &str = "secure.accounts.very-long-subdomain-name.login.example.com";

fn account(user: Option<&str>, display: Option<&str>, source: Source) -> Account {
    Account {
        user_name: user.map(str::to_owned),
        user_display_name: display.map(str::to_owned),
        source,
    }
}

fn request(kind: PromptKind) -> PendingPrompt {
    let mut pending = pending(7, "login.example.com");
    pending.prompt.kind = kind;
    pending.prompt.user_name = Some("alex@example.com".into());
    pending.prompt.user_display_name = Some("Alex".into());
    if matches!(kind, PromptKind::SignIn | PromptKind::SignInPick) {
        pending.prompt.accounts = vec![account(
            Some("alex@example.com"),
            Some("Alex"),
            Source::Device,
        )];
    }
    pending
}

fn picker(accounts: usize) -> PendingPrompt {
    let mut pending = request(PromptKind::SignInPick);
    pending.prompt.accounts = (0..accounts)
        .map(|i| {
            let source = if i % 2 == 0 {
                Source::Device
            } else {
                Source::Vault { item_id: None }
            };
            let name = format!("user{i}@example.com");
            account(Some(&name), Some(&format!("Person {i}")), source)
        })
        .collect();
    pending
}

/// Runs the loop. `script` gets the iteration number (from 1) and the clock,
/// and returns what was pressed before that iteration.
fn drive<F: FidoLink>(
    platform: &mut TestPlatform<F>,
    app: &mut App,
    sync: &mut LiveSync,
    idle_timeout: Option<Duration>,
    iterations: u32,
    mut script: impl FnMut(u32, &TestClock) -> Vec<NavIntent>,
) {
    let (input, clock) = (platform.input.clone(), platform.clock.clone());
    let mut i = 0;
    run(
        platform,
        app,
        sync,
        Duration::ZERO,
        idle_timeout,
        None,
        || {
            i += 1;
            if i <= iterations {
                input.0.borrow_mut().extend(script(i, &clock));
            }
            i <= iterations
        },
    );
}

fn asking(pending: PendingPrompt) -> (FakeFido, App, TestPlatform<FakeFido>) {
    let fido = FakeFido::default();
    fido.0.borrow_mut().prompt = Some(pending);
    let platform = TestPlatform::new(fido.clone());
    (fido, App::new(320, 170, Vec::new()), platform)
}

/// Shows `pending`, then presses `intent` `after` it first appeared.
fn press_after(pending: PendingPrompt, after: Duration, intent: NavIntent) -> Vec<PromptAnswer> {
    let (fido, mut app, mut platform) = asking(pending);
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        3,
        |i, clock| match i {
            2 => {
                clock.advance(after);
                vec![intent]
            }
            _ => Vec::new(),
        },
    );
    let answers = fido.0.borrow().answers.clone();
    answers.into_iter().map(|(_, answer)| answer).collect()
}

const APPROVE: PromptAnswer = PromptAnswer::Approve {
    account: None,
    pin: None,
};

#[test]
fn input_is_ignored_for_750_ms_after_the_screen_appears() {
    let at = |ms, intent| {
        press_after(
            request(PromptKind::SignIn),
            Duration::from_millis(ms),
            intent,
        )
    };
    assert_eq!(at(0, Activate), vec![]);
    // A press begun before the screen, released just under the 500 ms hold
    // time, is reported 150 ms later, plus up to a frame.
    assert_eq!(at(683, Activate), vec![]);
    assert_eq!(at(749, Activate), vec![]);
    assert_eq!(at(749, Back), vec![]);
    assert_eq!(at(751, Activate), vec![APPROVE]);
    assert_eq!(at(751, Back), vec![PromptAnswer::Deny]);
}

/// A first sync that takes two seconds, like one followed by a flash save.
struct SlowSync(Option<TestClock>);

impl SyncSource for SlowSync {
    type Error = Infallible;
    fn clear(&mut self) {}

    fn sync(&mut self) -> Result<Vec<VaultItem>, Infallible> {
        if let Some(clock) = self.0.take() {
            clock.advance(Duration::from_secs(2));
        }
        Ok(Vec::new())
    }
}

#[test]
fn the_input_delay_starts_when_the_screen_reaches_the_display() {
    let (fido, mut app, mut platform) = asking(request(PromptKind::SignIn));
    let mut sync = SlowSync(Some(platform.clock.clone()));
    let input = platform.input.clone();
    let mut i = 0;
    run(
        &mut platform,
        &mut app,
        &mut sync,
        Duration::ZERO,
        None,
        None,
        || {
            i += 1;
            if i == 2 {
                input.0.borrow_mut().push(Activate);
            }
            i <= 2
        },
    );
    assert!(fido.0.borrow().answers.is_empty());
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Approved,
    TimedOut,
    HostCancel,
}

#[test]
fn input_is_ignored_for_750_ms_after_the_interrupt_is_gone() {
    for ending in [Ending::Approved, Ending::TimedOut, Ending::HostCancel] {
        let (fido, mut app, mut platform) = asking(request(PromptKind::SignIn));
        let script = fido.clone();
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            None,
            5,
            |i, clock| {
                match (i, ending) {
                    (2, Ending::Approved) => {
                        clock.advance(INPUT_DELAY);
                        return vec![Activate];
                    }
                    (2, Ending::TimedOut) => clock.advance(Duration::from_secs(30)),
                    (2, Ending::HostCancel) => script.0.borrow_mut().prompt = None,
                    // Home is back: these would open the vault.
                    (3, _) => return vec![Activate],
                    (4, _) => {
                        clock.advance(INPUT_DELAY - Duration::from_millis(1));
                        return vec![Activate];
                    }
                    _ => {}
                }
                Vec::new()
            },
        );
        assert_eq!(app.navigator_depth(), 1, "{ending:?}");

        // The window has passed.
        fido.0.borrow_mut().prompt = Some(request(PromptKind::SignIn));
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            None,
            5,
            |i, clock| {
                match i {
                    2 => script.0.borrow_mut().prompt = None,
                    3 => {
                        clock.advance(INPUT_DELAY);
                        return vec![Activate];
                    }
                    _ => {}
                }
                Vec::new()
            },
        );
        assert_eq!(app.navigator_depth(), 2, "{ending:?}");
    }
}

#[test]
fn the_display_stays_awake_until_the_restored_screen_is_flushed() {
    let (fido, mut app, mut platform) = asking(request(PromptKind::SignIn));
    let script = fido.clone();
    let shown = platform.display.clone();
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Some(Duration::from_secs(10)),
        7,
        |i, clock| {
            match i {
                2 => {
                    shown.0.borrow_mut().broken = true;
                    script.0.borrow_mut().prompt = None;
                }
                3 => clock.advance(Duration::from_secs(11)),
                5 => shown.0.borrow_mut().broken = false,
                6 => {
                    clock.advance(INPUT_DELAY);
                    return vec![Activate];
                }
                _ => {}
            }
            Vec::new()
        },
    );
    assert_eq!(shown.0.borrow().power, vec![]);
    assert_eq!(app.navigator_depth(), 2, "input works again");
}

#[test]
fn an_unanswered_request_times_out_after_30_seconds() {
    let after = |seconds| {
        let (fido, mut app, mut platform) = asking(request(PromptKind::Register));
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            None,
            4,
            |i, clock| {
                if i == 2 {
                    clock.advance(Duration::from_secs(seconds));
                }
                Vec::new()
            },
        );
        let answers = fido.0.borrow().answers.clone();
        answers
    };
    assert!(after(29).is_empty());
    assert_eq!(after(30), vec![(7, PromptAnswer::Timeout)]);
}

#[test]
fn the_countdown_redraws_only_its_own_strip() {
    let (_, mut app, mut platform) = asking(request(PromptKind::SignIn));
    let shown = platform.display.clone();
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        4,
        |i, clock| {
            if i > 1 {
                clock.advance(Duration::from_secs(1));
            }
            Vec::new()
        },
    );
    let shown = shown.0.borrow();
    assert_eq!(shown.full_flushes, 1);
    let strip = Rectangle::new(Point::new(0, 148), Size::new(320, BAR_HEIGHT));
    assert_eq!(shown.regions, vec![strip; 3]);
}

#[test]
fn truncation_from_the_left_keeps_the_end_of_the_site() {
    let renderer = site_font();
    let short = truncate_left(&renderer, LONG_SITE, 300);
    assert!(
        short.starts_with("...") && short.ends_with(".login.example.com"),
        "{short}"
    );
    assert!(LONG_SITE.ends_with(&short[3..]));
    assert!(width_of(&renderer, &short) <= 300);
    assert_eq!(truncate_left(&renderer, "example.com", 300), "example.com");
    assert_eq!(truncate_right(&renderer, "example.com", 300), "example.com");
    assert!(truncate_right(&renderer, LONG_SITE, 300).starts_with("secure."));
}

#[test]
fn characters_the_fonts_would_drop_are_made_visible() {
    assert_eq!(visible_rp_id("exa\u{200b}mple.c\u{43e}m"), "exa?mple.c?m");
    assert_eq!(visible_name("Zo\u{eb}\n\u{4e2d}"), "Zo\u{eb} ?");
    assert_eq!(account_name(None, Some("Display")), "Display");
    assert_eq!(account_name(Some("user"), Some("Display")), "user");
}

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

#[test]
fn the_relying_partys_name_is_never_on_screen() {
    let frame =
        |rp_name: &str| {
            let link: fido_core::Shared<MemStore, TestRng> = Arc::new(Mutex::new(
                Authenticator::new(MemStore::default(), TestRng(1), now_ms()),
            ));
            let mut request = MakeCredentialRequest::new("example.com", b"user");
            request.rp_name = Some(rp_name.to_owned());
            let _ = link
                .lock()
                .unwrap()
                .begin(&request.to_bytes(), Transport::Usb, now_ms());
            let pending = link.clone().pending_prompt().unwrap();
            assert!(!format!("{pending:?}").contains(rp_name));
            let mut app = App::new(320, 170, Vec::new());
            app.present_interrupt(fido_request_screen(&pending, None));
            app.render().pixels().map(|p| p.1).collect::<Vec<_>>()
        };
    assert_eq!(frame("Trusted Bank"), frame("Evil Corp"));
}

fn picked(intents: &[NavIntent]) -> Option<usize> {
    let (fido, mut app, mut platform) = asking(picker(5));
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        4,
        |i, clock| match i {
            2 => {
                clock.advance(INPUT_DELAY);
                intents.to_vec()
            }
            3 => vec![Activate],
            _ => Vec::new(),
        },
    );
    let answers = fido.0.borrow().answers.clone();
    assert_eq!(answers.len(), 1, "one press chooses and approves");
    match &answers[0].1 {
        PromptAnswer::Approve { account, pin: None } => *account,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_picker_starts_on_the_most_recent_account_and_a_press_approves_it() {
    assert_eq!(picked(&[]), Some(0));
    assert_eq!(picked(&[Next]), Some(1));
    assert_eq!(picked(&[Prev]), Some(0));
    assert_eq!(picked(&[NextN(40)]), Some(4));
    assert_eq!(picked(&[NextN(4), Prev]), Some(3));
}

#[test]
fn the_picker_scrolls_to_keep_the_selection_in_view() {
    let mut view = RequestView::new(picker(5).prompt, None);
    let mut tops = Vec::new();
    for forward in [true, true, true, true, false, false, false, false] {
        view.move_selection(forward, 1);
        tops.push(view.top);
    }
    assert_eq!(tops, [0, 0, 1, 2, 2, 2, 1, 0]);
}

#[test]
fn a_needs_pin_press_opens_pin_entry_and_the_pin_approves() {
    let mut pending = picker(2);
    pending.prompt.needs_pin = true;
    let (fido, mut app, mut platform) = asking(pending);
    fido.0.borrow_mut().rng = Some(rng(5));
    let digits = typing(5, "1234");
    let count = u32::try_from(digits.len()).unwrap();
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        4 + count,
        |i, clock| match i {
            2 => {
                clock.advance(INPUT_DELAY);
                vec![Next, Activate]
            }
            i if i > 2 => digits.get(i as usize - 3).copied().into_iter().collect(),
            _ => Vec::new(),
        },
    );
    assert_eq!(
        fido.0.borrow().answers,
        vec![(
            7,
            PromptAnswer::Approve {
                account: Some(1),
                pin: Some("1234".into())
            }
        )]
    );
    assert_eq!(
        app.navigator_depth(),
        1,
        "both screens left with the prompt"
    );
}

#[test]
fn a_closed_unlock_window_opens_pin_entry_after_the_press() {
    let (fido, mut app, mut platform) = asking(request(PromptKind::SignIn));
    fido.0.borrow_mut().rng = Some(rng(5));
    fido.0
        .borrow_mut()
        .refusals
        .push_back(FidoError::PinRequired);
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        3,
        |i, clock| match i {
            2 => {
                clock.advance(INPUT_DELAY);
                vec![Activate, Activate]
            }
            _ => Vec::new(),
        },
    );
    assert_eq!(fido.0.borrow().answers.len(), 1, "one approval at a time");
    assert_eq!(app.navigator_depth(), 3, "Home, request, PIN");
}

#[test]
fn cancel_in_the_same_batch_beats_an_approval() {
    // On the request screen.
    let mut fido = FakeFido::default();
    fido.ask(7, "login.example.com");
    let mut app = App::new(320, 170, Vec::new());
    app.present_interrupt(fido_request_screen(&request(PromptKind::SignIn), None));
    app.handle_input(vec![Activate, Back]);
    serve_security_key(&mut fido, &mut app);
    assert_eq!(fido.0.borrow().answers, vec![(7, PromptAnswer::Deny)]);

    // On the PIN entry screen: confirm, then hold.
    let mut fido = FakeFido::default();
    fido.ask(7, "login.example.com");
    let mut app = App::new(320, 170, Vec::new());
    app.present_interrupt(crate::pin_entry::pin_entry_screen(PinEntryView::approve(
        7,
        None,
        rng(5),
    )));
    let mut intents = typing(5, "1234");
    intents.push(Back);
    app.handle_input(intents);
    serve_security_key(&mut fido, &mut app);
    assert!(fido.0.borrow().answers.is_empty());
}

fn nfc_ready(pin_set: bool) -> (FakeFido, App, TestPlatform<FakeFido>) {
    let fido = FakeFido::default();
    {
        let mut state = fido.0.borrow_mut();
        state.status.nfc_enabled = true;
        state.status.pin_set = pin_set;
        state.rng = Some(rng(5));
    }
    let platform = TestPlatform::new(fido.clone());
    (fido, App::new(320, 170, Vec::new()), platform)
}

#[test]
fn the_extra_button_on_home_asks_for_the_pin_then_runs_nfc_mode_until_it_is_stopped() {
    for stop_with_extra in [true, false] {
        let (fido, mut app, mut platform) = nfc_ready(true);
        let extra = platform.input.2.clone();
        let shown = platform.display.clone();
        let mut frames = Vec::new();
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            Some(Duration::from_secs(10)),
            9,
            |i, clock| {
                match i {
                    1 => extra.set(true),
                    2 => {
                        clock.advance(INPUT_DELAY);
                        return typing(5, "1234");
                    }
                    // Past the idle timeout: NFC mode keeps the display on.
                    4 => clock.advance(Duration::from_secs(11)),
                    5 => frames.push(shown.0.borrow().frame.clone()),
                    6 => {
                        clock.advance(INPUT_DELAY);
                        if stop_with_extra {
                            extra.set(true);
                        } else {
                            return vec![Back];
                        }
                    }
                    _ => {}
                }
                Vec::new()
            },
        );
        let state = fido.0.borrow();
        assert_eq!(state.nfc_starts, vec!["1234".to_owned()]);
        assert_eq!(state.nfc_ends, 1, "stopped by the user");
        assert_eq!(shown.0.borrow().power, vec![], "never slept in NFC mode");
        assert_eq!(app.navigator_depth(), 1, "gone again");
        assert_ne!(frames[0], shown.0.borrow().frame);
    }
}

#[test]
fn the_extra_button_on_home_without_a_pin_says_so_and_offers_nothing() {
    for wait in [false, true] {
        let (fido, mut app, mut platform) = nfc_ready(false);
        let extra = platform.input.2.clone();
        let shown = platform.display.clone();
        let mut message = Vec::new();
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            None,
            6,
            |i, clock| {
                match i {
                    1 => extra.set(true),
                    3 => message = shown.0.borrow().frame.clone(),
                    4 if wait => clock.advance(Duration::from_secs(9)),
                    4 => {
                        clock.advance(INPUT_DELAY);
                        return vec![Back];
                    }
                    _ => {}
                }
                Vec::new()
            },
        );
        assert!(fido.0.borrow().nfc_starts.is_empty(), "nothing blind");
        assert_eq!(app.navigator_depth(), 1, "wait: {wait}");
        assert_ne!(message, shown.0.borrow().frame, "the message was up");
    }
}

#[test]
fn the_extra_button_is_back_anywhere_but_home() {
    let (_, mut app, mut platform) = nfc_ready(true);
    let extra = platform.input.2.clone();
    let mut inside = 0;
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        4,
        |i, _| match i {
            // Vault, one level down.
            1 => vec![Activate],
            3 => {
                extra.set(true);
                Vec::new()
            }
            _ => {
                inside += 1;
                Vec::new()
            }
        },
    );
    assert_eq!(app.navigator_depth(), 1);
    assert!(inside > 0);
}

#[test]
fn the_extra_button_denies_a_request_like_the_long_press() {
    let (fido, mut app, mut platform) = asking(request(PromptKind::SignIn));
    let extra = platform.input.2.clone();
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        None,
        3,
        |i, clock| {
            if i == 2 {
                clock.advance(INPUT_DELAY);
                extra.set(true);
            }
            Vec::new()
        },
    );
    let answers = fido.0.borrow().answers.clone();
    assert_eq!(answers.into_iter().map(|a| a.1).collect::<Vec<_>>(), vec![PromptAnswer::Deny]);
}

#[test]
fn a_tap_notice_shows_until_closed_or_eight_seconds_pass() {
    for close in [true, false] {
        let (fido, mut app, mut platform) = nfc_ready(true);
        fido.0.borrow_mut().notice = Some(NfcNotice::NeedsNfcMode {
            rp_id: "example.com".into(),
        });
        let mut during = 0;
        drive(
            &mut platform,
            &mut app,
            &mut LiveSync::default(),
            None,
            5,
            |i, clock| match i {
                3 if close => {
                    clock.advance(INPUT_DELAY);
                    vec![Back]
                }
                3 => {
                    clock.advance(Duration::from_secs(9));
                    Vec::new()
                }
                _ => {
                    during = i;
                    Vec::new()
                }
            },
        );
        assert_eq!(app.navigator_depth(), 1, "closed: {close}");
        assert!(during > 0);
        assert_eq!(fido.0.borrow().nfc_ends, u32::from(close));
    }
}

#[test]
fn a_revealed_password_is_masked_again_after_sleep() {
    let items = vec![VaultItem {
        id: Uuid::new_v4(),
        name: "GitHub".into(),
        username: "octocat".into(),
        password: "correct horse".into(),
        uri: None,
        notes: None,
        passkeys: Vec::new(),
    }];
    let mut app = App::new(320, 170, items.clone());
    let mut sync = LiveSync::default();
    *sync.0.borrow_mut() = items;
    let mut platform = TestPlatform::new(FakeFido::default());
    let shown = platform.display.clone();
    // Vault, the item, down to the password, its menu, "Reveal".
    let steps = [Activate, Activate, Next, Next, Activate, Activate];
    let (mut masked, mut revealed) = (Vec::new(), Vec::new());
    drive(
        &mut platform,
        &mut app,
        &mut sync,
        Some(Duration::from_secs(10)),
        12,
        |i, clock| {
            match i {
                5 => masked = shown.0.borrow().frame.clone(),
                8 => revealed = shown.0.borrow().frame.clone(),
                9 => clock.advance(Duration::from_secs(11)),
                // Only wakes the display.
                11 => return vec![Next],
                _ => {}
            }
            steps.get(i as usize - 1).copied().into_iter().collect()
        },
    );
    assert_ne!(masked, revealed);
    assert_eq!(masked, shown.0.borrow().frame);
}

// Screenshots.

fn showing(pending: &PendingPrompt) -> App {
    let mut app = App::new(320, 170, Vec::new());
    app.present_interrupt(fido_request_screen(pending, None));
    app
}

#[test]
fn screenshots() {
    let mut long = request(PromptKind::RegisterReplacesExisting);
    long.prompt.rp_id = LONG_SITE.into();
    long.prompt.user_name =
        Some("a.very.long.user.name.that.goes.on.and.on@subsidiary.example.com".into());
    let mut vault = request(PromptKind::SignIn);
    vault.prompt.accounts[0].source = Source::Vault { item_id: None };
    let mut display_only = request(PromptKind::Register);
    display_only.prompt.user_name = None;
    let mut low = request(PromptKind::SignIn);
    low.remaining = Duration::from_secs(5);
    let mut long_picker = picker(2);
    long_picker.prompt.rp_id = LONG_SITE.into();
    long_picker.prompt.accounts[0] = account(
        Some("a.very.long.user.name.that.goes.on@subsidiary.example.com"),
        Some("Somebody With A Remarkably Long Display Name Indeed"),
        Source::Device,
    );
    long_picker.prompt.accounts[1] = account(None, Some("Display name only"), Source::Device);

    let cases = [
        ("register", request(PromptKind::Register)),
        ("register-display-name", display_only),
        ("register-replaces-long", long),
        ("excluded", request(PromptKind::ExcludedMatch)),
        ("storage-full", request(PromptKind::StorageFull)),
        ("signin-device", request(PromptKind::SignIn)),
        ("signin-vault", vault),
        ("signin-low-time", low),
        ("picker", picker(3)),
        ("picker-long", long_picker),
        ("selection", request(PromptKind::Selection)),
    ];
    for (name, pending) in &cases {
        dump_screen(&mut showing(pending), &format!("request-{name}"));
    }

    let mut scrolled = showing(&picker(5));
    scrolled.handle_input(vec![NextN(3)]);
    dump_screen(&mut scrolled, "request-picker-scrolled");

    let mut test_build = showing(&request(PromptKind::Register));
    test_build.set_test_build(true);
    dump_screen(&mut test_build, "request-register-test-build");

    let mut mode = App::new(320, 170, Vec::new());
    mode.present_interrupt(nfc_mode_screen(Duration::from_secs(41)));
    dump_screen(&mut mode, "nfc-mode");

    let done = |operation, outcome, account: Option<&str>| {
        NfcMessage::Tap(NfcNotice::Done {
            operation,
            outcome,
            rp_id: LONG_SITE.to_owned(),
            account: account.map(str::to_owned),
            client_chooses: false,
        })
    };
    let choose = NfcMessage::Tap(NfcNotice::Done {
        operation: NfcOperation::SignIn,
        outcome: NfcOutcome::Succeeded,
        rp_id: LONG_SITE.to_owned(),
        account: None,
        client_chooses: true,
    });
    let messages = [
        ("registered", done(NfcOperation::Register, NfcOutcome::Succeeded, Some("alex@example.com"))),
        ("replaced", done(NfcOperation::ReplacePasskey, NfcOutcome::Succeeded, Some("alex@example.com"))),
        ("signed-in", done(NfcOperation::SignIn, NfcOutcome::Succeeded, Some("a.very.long.user.name.that.goes.on.and.on@subsidiary.example.com"))),
        ("signed-in-choose", choose),
        ("already", done(NfcOperation::Register, NfcOutcome::AlreadyRegistered, Some("alex@example.com"))),
        ("full", done(NfcOperation::Register, NfcOutcome::StorageFull, None)),
        ("not-in-mode", NfcMessage::Tap(NfcNotice::NeedsNfcMode { rp_id: "example.com".into() })),
        ("no-pin", NfcMessage::NoPin),
        ("nfc-off", NfcMessage::NfcOff),
    ];
    for (name, message) in messages {
        let mut app = App::new(320, 170, Vec::new());
        app.present_interrupt(nfc_message_screen(message));
        dump_screen(&mut app, &format!("nfc-{name}"));
    }

    let mut home = App::new(320, 170, Vec::new());
    dump_screen(&mut home, "home-nfc-hint");
}

#[test]
fn a_sign_in_the_phone_chooses_names_no_account() {
    let (headline, _, lines) = message_lines(&NfcMessage::Tap(NfcNotice::Done {
        operation: NfcOperation::SignIn,
        outcome: NfcOutcome::Succeeded,
        rp_id: "example.com".into(),
        account: None,
        client_chooses: true,
    }));
    assert_eq!(headline, "Signed in");
    assert_eq!(lines, ["example.com", "Choose the account", "on your phone"]);
}
