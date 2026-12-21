use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use embedded_graphics::prelude::{Point, Size};
use fido_core::test_client::{MakeCredentialRequest, MemStore};
use rand_core::{CryptoRng, RngCore};
use uuid::Uuid;

use super::test_support::*;
use super::*;
use crate::app::App;
use crate::input::NavIntent::{self, Activate, Back, Next};
use crate::platform::{DisplayPower, FrameBuffer565, Rectangle, Storage};
use crate::render::theme::palette;
use crate::render::{Screen, Widget};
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

fn real(store: MemStore) -> Real {
    Arc::new(Mutex::new(Authenticator::new(store, TestRng(1), now_ms())))
}

/// Starts a registration and returns its prompt ID.
fn begin(link: &Real, rp_id: &str, uv: bool) -> u32 {
    let mut request = MakeCredentialRequest::new(rp_id, b"user");
    request.rk = Some(true);
    request.uv = uv.then_some(true);
    let _ = lock(link).begin(&request.to_bytes(), Transport::Usb, now_ms());
    let mut link = link.clone();
    link.pending_prompt().expect("a prompt").prompt.id
}

fn approve(pin: Option<&str>) -> PromptAnswer {
    PromptAnswer::Approve {
        account: None,
        pin: pin.map(str::to_owned),
    }
}

fn register_device_passkey(link: &mut Real, rp_id: &str) {
    let id = begin(link, rp_id, false);
    link.resolve(id, approve(None)).unwrap();
}

fn item(name: &str, passkey_rp: Option<&str>) -> VaultItem {
    VaultItem {
        id: Uuid::new_v4(),
        name: name.to_owned(),
        username: format!("{name}-user"),
        password: "hunter2".to_owned(),
        uri: None,
        notes: None,
        passkeys: passkey_rp
            .map(|rp_id| VaultPasskey {
                credential_id: vec![9; 16],
                rp_id: rp_id.to_owned(),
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
    }
}

/// Runs `run`, calling `script` with the 1-based number of each iteration
/// before it starts.
fn drive<F: FidoLink>(
    platform: &mut TestPlatform<F>,
    app: &mut App,
    sync: &mut LiveSync,
    idle_timeout: Option<Duration>,
    iterations: u32,
    mut script: impl FnMut(u32),
) {
    let mut i = 0;
    run(platform, app, sync, Duration::ZERO, idle_timeout, None, || {
        i += 1;
        script(i);
        i <= iterations
    });
}

#[test]
fn an_interrupt_over_the_detail_view_restores_it_after_the_answer() {
    let items = vec![item("GitHub", None)];
    let mut app = App::new(320, 170, items.clone());
    let mut sync = LiveSync::default();
    *sync.0.borrow_mut() = items;
    let fido = FakeFido::default();
    let mut platform = TestPlatform::new(fido.clone());
    let (input, shown) = (platform.input.clone(), platform.display.clone());
    let clock = platform.clock.clone();

    let mut detail = Vec::new();
    let mut interrupt = Vec::new();
    drive(&mut platform, &mut app, &mut sync, None, 8, |i| match i {
        1 | 2 => input.0.borrow_mut().push(Activate),
        // The press arrives together with the request: it must not count.
        4 => {
            detail = shown.0.borrow().frame.clone();
            fido.ask(7, "example.com");
            input.0.borrow_mut().push(Back);
        }
        5 => {
            interrupt = shown.0.borrow().frame.clone();
            assert!(fido.0.borrow().answers.is_empty());
            clock.advance(crate::fido_request_view::INPUT_DELAY);
            input.0.borrow_mut().push(Back);
        }
        _ => {}
    });

    assert_eq!(fido.0.borrow().answers, vec![(7, PromptAnswer::Deny)]);
    assert_eq!(app.navigator_depth(), 3, "Home, Vault, detail");
    assert_ne!(detail, interrupt);
    assert_eq!(detail, shown.0.borrow().frame);
}

#[test]
fn a_wink_blanks_the_display_briefly_and_wakes_a_sleeping_one() {
    let mut app = App::new(320, 170, Vec::new());
    let fido = FakeFido::default();
    let mut platform = TestPlatform::new(fido.clone());
    let (clock, shown) = (platform.clock.clone(), platform.display.clone());

    let mut flushes_while_dark = 0;
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Some(Duration::from_secs(10)),
        9,
        |i| match i {
            2 => fido.0.borrow_mut().wink = true,
            3 => {
                flushes_while_dark = shown.0.borrow().full_flushes;
                clock.advance(Duration::from_secs(1));
            }
            // Asleep, then winked awake.
            5 => clock.advance(Duration::from_secs(11)),
            7 => fido.0.borrow_mut().wink = true,
            _ => {}
        },
    );

    let shown = shown.0.borrow();
    assert_eq!(
        shown.power,
        vec![DisplayPower::Off, DisplayPower::On, DisplayPower::Off, DisplayPower::On]
    );
    assert!(shown.full_flushes > flushes_while_dark, "redrawn after the blink");
}

#[test]
fn a_prompt_while_asleep_wakes_the_display_and_is_presented() {
    let mut app = App::new(320, 170, Vec::new());
    let fido = FakeFido::default();
    let mut platform = TestPlatform::new(fido.clone());
    let (clock, shown) = (platform.clock.clone(), platform.display.clone());

    let mut flushes_while_asleep = 0;
    drive(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Some(Duration::from_secs(10)),
        8,
        |i| match i {
            2 => clock.advance(Duration::from_secs(11)),
            4 => {
                flushes_while_asleep = shown.0.borrow().full_flushes;
                fido.ask(1, "example.com");
            }
            // Far past the idle timeout: a waiting request keeps it awake.
            6 => clock.advance(Duration::from_secs(20)),
            _ => {}
        },
    );

    let shown = shown.0.borrow();
    assert_eq!(shown.power, vec![DisplayPower::Off, DisplayPower::On]);
    assert!(shown.full_flushes > flushes_while_asleep);
    assert_eq!(app.navigator_depth(), 2);
    assert_eq!(fido.0.borrow().nfc_ends, 1, "sleeping ends NFC mode");
    assert_eq!(fido.0.borrow().pin_locks, 0, "but not the PIN cache");
}

#[test]
fn an_expired_prompt_is_dismissed_and_a_new_one_replaces_the_old() {
    let mut app = App::new(320, 170, Vec::new());
    let fido = FakeFido::default();
    let mut platform = TestPlatform::new(fido.clone());

    let script = fido.clone();
    drive(&mut platform, &mut app, &mut LiveSync::default(), None, 6, |i| match i {
        2 => script.ask(1, "a.example"),
        3 => script.ask(2, "b.example"),
        _ => {}
    });
    assert_eq!(app.navigator_depth(), 2, "one interrupt, not two");

    let script = fido.clone();
    drive(&mut platform, &mut app, &mut LiveSync::default(), None, 2, |_| {
        script.0.borrow_mut().prompt = None;
    });
    // A fresh `run` has shown nothing yet, so it only dismisses its own.
    drive(&mut platform, &mut app, &mut LiveSync::default(), None, 4, |i| match i {
        1 => script.ask(3, "c.example"),
        3 => script.0.borrow_mut().prompt = None,
        _ => {}
    });
    assert_eq!(app.navigator_depth(), 1);
}

/// Redraws on every tick, in a strip of its own.
struct Ticker(u32);

impl Widget for Ticker {
    fn measure(&self, constraints: Size) -> Size {
        Size::new(constraints.width, 10)
    }
    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        use embedded_graphics::prelude::Primitive;
        use embedded_graphics::primitives::PrimitiveStyle;
        use embedded_graphics::Drawable;
        Rectangle::new(area.top_left, Size::new(self.0, area.size.height))
            .into_styled(PrimitiveStyle::with_fill(palette::STATUS_ERROR))
            .draw(target)
    }
    fn tick(&mut self, _now: Instant) -> bool {
        self.0 += 1;
        true
    }
}

#[test]
fn a_ticking_widget_redraws_only_its_area_without_input() {
    let mut app = App::new(320, 170, Vec::new());
    app.push_screen_for_test(Screen::new("Tick", vec![Box::new(Ticker(0))]));
    let mut platform = TestPlatform::new(NoFido);
    let shown = platform.display.clone();

    drive(&mut platform, &mut app, &mut LiveSync::default(), None, 4, |_| {});

    let shown = shown.0.borrow();
    assert_eq!(shown.full_flushes, 1, "only the first frame");
    let strip = Rectangle::new(Point::new(0, 16), Size::new(320, 10));
    assert_eq!(shown.regions, vec![strip; 3]);
}

#[test]
fn a_full_change_overrides_a_ticked_region() {
    let mut app = App::new(320, 170, Vec::new());
    app.push_screen_for_test(Screen::new("Tick", vec![Box::new(Ticker(0))]));
    app.render();
    app.tick(Instant::now());
    assert!(app.dirty());
    assert!(app.flush_region().is_some());
    app.mark_dirty();
    assert_eq!(app.flush_region(), None);
}

/// Red pixels in the title bar.
fn banner_pixels(app: &mut App) -> usize {
    let frame = app.render();
    (0..320)
        .flat_map(|x| (0..16).map(move |y| Point::new(x, y)))
        .filter(|p| frame.pixel(*p) == palette::STATUS_ERROR)
        .count()
}

#[test]
fn the_test_build_banner_is_on_every_screen_when_enabled() {
    let mut app = App::new(320, 170, vec![item("GitHub", None)]);
    assert_eq!(banner_pixels(&mut app), 0);

    app.set_test_build(true);
    assert!(banner_pixels(&mut app) > 500, "home");
    app.handle_input(vec![Activate]);
    assert!(banner_pixels(&mut app) > 500, "vault list");
    app.handle_input(vec![Activate]);
    assert!(banner_pixels(&mut app) > 500, "detail");
    app.present_interrupt(crate::fido_request_view::fido_request_screen(&pending(1, "a"), None));
    assert!(banner_pixels(&mut app) > 500, "request");
}

#[test]
fn only_dismissal_removes_an_interrupt() {
    let mut app = App::new(320, 170, Vec::new());
    app.present_interrupt(Screen::new("Ask", Vec::new()));
    app.handle_input(vec![Back, Back]);
    assert_eq!(app.navigator_depth(), 2);
    app.dismiss_interrupt();
    assert_eq!(app.navigator_depth(), 1);
    app.dismiss_interrupt();
    assert_eq!(app.navigator_depth(), 1);
}

#[derive(Default)]
struct MapStorage(std::collections::HashMap<String, Vec<u8>>);

impl Storage for MapStorage {
    type Error = Infallible;
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.get(key).cloned()
    }
    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Infallible> {
        self.0.insert(key.to_owned(), value);
        Ok(())
    }
}

#[test]
fn a_vault_persisted_without_passkeys_still_loads() {
    #[derive(serde::Serialize)]
    struct OldVaultItem {
        id: Uuid,
        name: String,
        username: String,
        password: String,
        uri: Option<String>,
        notes: Option<String>,
    }
    let old = OldVaultItem {
        id: Uuid::new_v4(),
        name: "GitHub".into(),
        username: "octocat".into(),
        password: "s3cr3t".into(),
        uri: None,
        notes: None,
    };
    let mut blob = Vec::new();
    ciborium::into_writer(&vec![old], &mut blob).unwrap();
    let mut storage = MapStorage::default();
    storage
        .set(crate::vault_persistence::VAULT_STORAGE_KEY, blob)
        .unwrap();

    let loaded = crate::vault_persistence::load(&storage);

    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "GitHub");
    assert!(loaded[0].passkeys.is_empty());
}

#[test]
fn passkeys_survive_persistence_and_debug_hides_the_key() {
    let items = vec![item("GitHub", Some("github.com"))];
    let mut storage = MapStorage::default();
    crate::vault_persistence::save(&mut storage, &items).unwrap();
    assert_eq!(crate::vault_persistence::load(&storage), items);

    let debug = format!("{items:?}");
    // The key bytes are all 0xAB. A lone "171" could also be part of the
    // random item ID, so look for two in a row, as a byte list prints them.
    assert!(debug.contains("[redacted]") && !debug.contains("171, 171"), "{debug}");
    let answer = format!("{:?}", approve(Some("1234")));
    assert!(!answer.contains("1234"), "{answer}");
}

#[test]
fn run_pushes_vault_passkeys_at_boot_and_on_change_and_clearing_spares_the_device() {
    let items = vec![item("GitHub", Some("vault.example"))];
    let mut app = App::new(320, 170, items.clone());
    let mut sync = LiveSync::default();
    *sync.0.borrow_mut() = items;
    let live = sync.clone();
    let fido = FakeFido::default();
    let device = PasskeyInfo {
        credential_id: vec![1],
        rp_id: "device.example".into(),
        user_name: None,
        user_display_name: None,
        source: Source::Device,
        created_seq: 1,
    };
    fido.0.borrow_mut().device.push(device.clone());
    let mut platform = TestPlatform::new(fido.clone());
    let input = platform.input.clone();

    // Settings, "Clear all items", "Clear everything"; the companion has
    // meanwhile stopped holding any item.
    let steps: [NavIntent; 7] = [Next, Next, Next, Activate, Next, Activate, Next];
    drive(&mut platform, &mut app, &mut sync, None, 11, |i| match i {
        1..=7 => input.0.borrow_mut().push(steps[i as usize - 1]),
        8 => {
            live.0.borrow_mut().clear();
            input.0.borrow_mut().push(Activate);
        }
        _ => {}
    });

    let state = fido.0.borrow();
    assert_eq!(state.vault_pushes.first(), Some(&vec!["vault.example".to_owned()]));
    assert_eq!(state.vault_pushes.last(), Some(&Vec::new()));
    // Boot, the empty sync, and the clear.
    assert_eq!(state.vault_pushes.len(), 3);
    assert_eq!(state.device, vec![device]);
    assert_eq!(state.destructive_calls, 0);
    assert!(app.vault_items().is_empty());
}

/// The source still holds the vault when the user clears it, as a push buffer
/// seeded at boot does.
#[test]
fn clear_all_stays_cleared_while_the_source_held_the_vault_until_the_next_push() {
    let items = vec![item("GitHub", Some("vault.example"))];
    let mut app = App::new(320, 170, items.clone());
    let mut sync = LiveSync::default();
    *sync.0.borrow_mut() = items.clone();
    let live = sync.clone();
    let mut platform = TestPlatform::new(FakeFido::default());
    let input = platform.input.clone();
    let fido = platform.fido.clone();

    // Settings, "Clear all items", "Clear everything", then idle frames.
    let steps: [NavIntent; 7] = [Next, Next, Next, Activate, Next, Activate, Next];
    drive(&mut platform, &mut app, &mut sync, None, 30, |i| match i {
        1..=7 => input.0.borrow_mut().push(steps[i as usize - 1]),
        8 => input.0.borrow_mut().push(Activate),
        _ => {}
    });

    assert!(app.vault_items().is_empty(), "the source must not replay the cleared vault");
    assert_eq!(fido.0.borrow().vault_pushes.last(), Some(&Vec::new()));

    // A later push repopulates.
    *live.0.borrow_mut() = items.clone();
    drive(&mut platform, &mut app, &mut sync, None, 2, |_| {});
    assert_eq!(app.vault_items(), items);
}

#[test]
fn an_empty_sync_and_clear_vault_leave_a_real_device_passkey() {
    let mut link = real(MemStore::default());
    register_device_passkey(&mut link, "device.example");
    link.set_vault_passkeys(&[item("GitHub", Some("vault.example"))]);
    assert_eq!(link.list_credentials().len(), 2);

    let mut app = App::new(320, 170, vec![item("GitHub", Some("vault.example"))]);
    let mut platform = TestPlatform::new(link);
    drive(&mut platform, &mut app, &mut LiveSync::default(), None, 2, |_| {});
    app.clear_vault(&mut LiveSync::default(), &mut platform.storage).unwrap();
    platform.fido.set_vault_passkeys(&app.vault_items());

    let left = platform.fido.list_credentials();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].rp_id, "device.example");
    assert_eq!(left[0].source, Source::Device);
}

#[test]
fn the_link_checks_the_pin_itself() {
    let mut link = real(MemStore::default());
    link.set_pin("1234").unwrap();
    let id = begin(&link, "example.com", true);
    let prompt = link.pending_prompt().unwrap();
    assert!(prompt.prompt.needs_pin && prompt.remaining <= Duration::from_secs(30));

    assert_eq!(link.resolve(id, approve(None)), Err(FidoError::PinRequired));
    assert_eq!(
        link.resolve(id, approve(Some("0000"))),
        Err(FidoError::Pin(PinError::Wrong { retries_left: 7 }))
    );
    // A stale prompt ID costs no retry.
    assert_eq!(link.resolve(id + 1, approve(Some("0000"))), Err(FidoError::NoSuchPrompt));
    assert_eq!(link.status().pin_retries_left, 7);
    assert_eq!(link.pending_prompt().unwrap().prompt.id, id);

    link.resolve(id, approve(Some("1234"))).unwrap();
    assert_eq!(link.pending_prompt(), None);
    assert!(link.status().pin_unlocked);
    link.lock_pin();
    assert!(!link.status().pin_unlocked);
    // The response is still there for the transport.
    assert!(lock(&link).take_response(id).is_some());
}

#[test]
fn an_approval_at_the_deadline_costs_nothing_and_opens_nothing() {
    let mut link = real(MemStore::default());
    link.set_pin("1234").unwrap();
    let id = begin(&link, "example.com", true);
    let deadline = lock(&link).pending().unwrap().deadline_ms;

    let result = resolve_at(&link, id, approve(Some("1234")), deadline);

    assert_eq!(result, Err(FidoError::NoSuchPrompt));
    assert!(!link.status().pin_unlocked);
    assert_eq!(lock(&link).take_response(id), Some(vec![0x2F]), "timed out");
}

#[test]
fn nfc_mode_starts_with_the_pin_carries_out_one_tap_and_ends() {
    let mut link = real(MemStore::default());
    let mut request = MakeCredentialRequest::new("nfc.example", b"user");
    request.rk = Some(true);
    let tap = |link: &Real| lock(link).begin(&request.to_bytes(), Transport::Nfc, now_ms());

    // Without NFC mode: refused, and the link says so.
    assert!(matches!(tap(&link), fido_core::authenticator::Outcome::Done(r) if r == [0x27]));
    assert!(matches!(
        link.take_nfc_notice(),
        Some(NfcNotice::NeedsNfcMode { .. })
    ));
    assert_eq!(link.take_nfc_notice(), None);

    assert_eq!(link.start_nfc_mode("1234"), Err(FidoError::Pin(PinError::NotSet)));
    link.set_pin("1234").unwrap();
    assert!(matches!(
        link.start_nfc_mode("0000"),
        Err(FidoError::Pin(PinError::Wrong { .. }))
    ));
    assert!(!link.status().nfc_mode);

    link.start_nfc_mode("1234").unwrap();
    let status = link.status();
    assert!(status.nfc_mode && status.nfc_mode_remaining > Duration::from_secs(59));
    link.end_nfc_mode();
    assert!(!link.status().nfc_mode && link.status().nfc_mode_remaining.is_zero());

    link.start_nfc_mode("1234").unwrap();
    let outcome = tap(&link);
    assert!(matches!(outcome, fido_core::authenticator::Outcome::Done(r) if r[0] == 0x00));
    assert!(!link.status().nfc_mode, "the tap used it");
    assert_eq!(link.list_credentials().len(), 1);
    assert!(matches!(link.take_nfc_notice(), Some(NfcNotice::Done { .. })));

    link.set_nfc_enabled(false).unwrap();
    assert_eq!(link.start_nfc_mode("1234"), Err(FidoError::NfcOff));
}

#[test]
fn polling_ends_an_expired_prompt() {
    let mut link = real(MemStore::default());
    let id = begin(&link, "example.com", false);
    let deadline = lock(&link).pending().unwrap().deadline_ms;

    assert!(poll_at(&link, deadline - 1).is_some());
    assert_eq!(poll_at(&link, deadline), None);
    assert_eq!(link.resolve(id, PromptAnswer::Deny), Err(FidoError::NoSuchPrompt));
    assert!(lock(&link).take_response(id).is_some(), "the host is answered");
}

#[test]
fn delete_and_reset_and_settings_go_through_the_link() {
    let mut link = real(MemStore::default());
    register_device_passkey(&mut link, "device.example");
    link.set_pin("1234").unwrap();
    let id = link.list_credentials()[0].credential_id.clone();

    assert!(matches!(
        link.delete_credential(&id, "9999"),
        Err(FidoError::Pin(PinError::Wrong { .. }))
    ));
    assert_eq!(link.list_credentials().len(), 1);
    link.change_pin("1234", "5678").unwrap();
    link.delete_credential(&id, "5678").unwrap();
    assert!(link.list_credentials().is_empty());

    assert!(link.status().nfc_enabled);
    link.set_nfc_enabled(false).unwrap();
    assert!(!link.status().nfc_enabled);
    link.factory_reset().unwrap();
    assert!(!link.status().pin_set);
}

#[test]
fn the_revision_follows_registration_vault_pushes_and_a_delete_request() {
    let mut link = real(MemStore::default());
    let empty = link.credentials_revision();
    register_device_passkey(&mut link, "device.example");
    let registered = link.credentials_revision();
    assert_ne!(empty, registered);
    link.set_vault_passkeys(&[item("GitHub", Some("vault.example"))]);
    assert_ne!(registered, link.credentials_revision());

    link.set_pin("1234").unwrap();
    let credential_id = link.list_credentials()[0].credential_id.clone();
    let before = link.credentials_revision();
    link.apply_pin(&PinRequest::Delete {
        credential_id,
        pin: "1234".into(),
    })
    .unwrap();
    assert_ne!(before, link.credentials_revision());
    assert_eq!(link.list_credentials().len(), 1);
}

#[test]
fn a_cloned_login_offers_its_passkey_once() {
    let original = item("original", Some("vault.example"));
    let mut clone = original.clone();
    clone.id = Uuid::new_v4();
    let records = vault_records(&[original.clone(), clone]);
    assert_eq!(records.len(), 1);
    assert!(matches!(
        &records[0].source,
        fido_core::credential::Source::Vault { item_id: Some(id) } if *id == original.id.to_string()
    ));
}

#[test]
fn a_host_answer_goes_through_the_same_consent_path_as_a_press() {
    let mut link = real(MemStore::default());
    assert_eq!(answer_pending(&mut link, approve(None)), Err(FidoError::NoSuchPrompt));

    link.set_pin("2468").unwrap();
    link.lock_pin();
    begin(&link, "example.com", true);
    assert_eq!(answer_pending(&mut link, approve(None)), Err(FidoError::PinRequired));
    assert!(matches!(answer_pending(&mut link, approve(Some("1111"))), Err(FidoError::Pin(_))));
    assert!(link.pending_prompt().is_some(), "a refused answer leaves the prompt up");
    assert!(link.list_credentials().is_empty());

    assert_eq!(answer_pending(&mut link, approve(Some("2468"))), Ok(()));
    assert!(link.pending_prompt().is_none());
    assert_eq!(link.list_credentials().len(), 1);

    begin(&link, "other.example", false);
    assert_eq!(answer_pending(&mut link, PromptAnswer::Deny), Ok(()));
    assert_eq!(link.list_credentials().len(), 1);
}

#[test]
fn deep_sleep_ends_the_pin_cache() {
    let fido = FakeFido::default();
    let mut app = App::new(320, 170, Vec::new());
    let mut platform = TestPlatform::new(fido.clone());
    platform.power.on_battery = true;
    let clock = platform.clock.clone();
    let mut i = 0;
    run(
        &mut platform,
        &mut app,
        &mut LiveSync::default(),
        Duration::ZERO,
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
        || {
            i += 1;
            if i == 2 || i == 4 {
                clock.advance(Duration::from_secs(11));
            }
            if i == 4 {
                assert_eq!(fido.0.borrow().pin_locks, 0, "screen sleep alone");
            }
            i <= 5
        },
    );
    assert_eq!(fido.0.borrow().pin_locks, 1);
}

#[test]
fn the_extra_button_skips_the_pin_while_it_is_cached() {
    for (unlocked, direct) in [(true, 1), (false, 0)] {
        let fido = FakeFido::default();
        {
            let mut state = fido.0.borrow_mut();
            state.status.nfc_enabled = true;
            state.status.pin_set = true;
            state.status.pin_unlocked = unlocked;
            state.rng = Some(crate::pin_entry::tests::rng(1));
        }
        let mut app = App::new(320, 170, Vec::new());
        let mut platform = TestPlatform::new(fido.clone());
        let extra = platform.input.2.clone();
        drive(&mut platform, &mut app, &mut LiveSync::default(), None, 4, |i| {
            if i == 2 {
                extra.set(true);
            }
        });
        assert_eq!(app.navigator_depth(), 2, "NFC mode or PIN entry");
        assert_eq!(fido.0.borrow().nfc_unlocked_starts, direct);
        assert!(fido.0.borrow().nfc_starts.is_empty());
        assert_eq!(fido.0.borrow().status.nfc_mode, unlocked);
    }
}

#[test]
fn the_link_caches_the_pin_as_set_and_deletes_with_the_cache_off() {
    let mut link = real(MemStore::default());
    link.set_pin("1234").unwrap();
    assert_eq!(link.status().pin_cache, PinCache::default());
    assert_eq!(link.start_nfc_mode_unlocked(), Err(FidoError::PinRequired));
    link.start_nfc_mode("1234").unwrap();
    link.end_nfc_mode();
    link.start_nfc_mode_unlocked().unwrap();
    link.apply_pin(&PinRequest::SetPinCache(PinCache::OFF)).unwrap();
    assert!(!link.status().pin_unlocked);

    register_device_passkey(&mut link, "a.example");
    let id = link.list_credentials()[0].credential_id.clone();
    link.delete_credential(&id, "1234").unwrap();
    assert!(link.list_credentials().is_empty());
}
