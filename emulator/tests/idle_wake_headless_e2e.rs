//! Headless end-to-end proof of the idle/wake state machine (bead
//! ai-bitwarden-hw-key-dje.2), reusing dje.1's headless blanking
//! (`SharedHeadlessSurface`'s all-black `encode_png` while powered off) --
//! the whole point being that a headless screenshot taken while idle must
//! be trustworthy evidence that the real display would also be dark, per
//! the same presentation-surface-parity argument
//! `emulator/tests/surface_parity.rs` makes for "on" content.
//!
//! Unlike `core/src/run.rs`'s own idle/wake acceptance tests (which use a
//! `ControllableClock` to cross the timeout deterministically in zero real
//! time), this test drives a real `bhk_core::run::run` against the real,
//! wall-clock-backed `emulator::platform::clock::HostClock` -- there is no
//! way to inject a fake clock into `HostPlatform` from outside `emulator`.
//! To keep this fast and non-flaky it uses a short `idle_timeout` (tens of
//! milliseconds) with a comfortable safety margin (the loop runs for
//! several times the timeout before checking), not the real
//! `DEFAULT_IDLE_TIMEOUT` (120s) `main.rs` wires up -- waiting out 120 real
//! seconds in a test would be its own kind of bad.
//!
//! Deliberately a *single* `run` call for the whole scenario (initial
//! render -> idle -> inject -> woken), not three separate calls: `run`'s
//! `Active`/`Asleep` state is local to each invocation (correct for
//! production, where it's called exactly once for the process's whole
//! lifetime) -- calling it again mid-scenario would silently reset that
//! state to `Active` even though the real display is still physically
//! `Off`, which would make this test pass without ever exercising the
//! wake-swallows-first-input path it exists to prove. Screenshots and the
//! injected `NavIntent` are instead taken/pushed from inside the
//! `should_continue` closure, which `run` calls once per iteration on this
//! same thread -- a legitimate inspection point *during* a single loop.
//!
//! No HTTP server is needed here (unlike `headless_http_drive.rs`):
//! `HttpInput` only ever needs the raw `Arc<Mutex<VecDeque<NavIntent>>>`
//! queue a `SyncServer` would otherwise hand out, so this test constructs
//! and pushes into one directly.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bhk_core::input::NavIntent;
use bhk_core::render::chrome::TITLE_BAR_HEIGHT;
use bhk_core::render::theme::palette;
use bhk_core::{run, App, SyncSource, VaultItem};
use embedded_graphics::prelude::RgbColor;
use emulator::platform::{FileStorage, HostPlatform, HttpInput, RecordingPowerControl, SharedCapturingKeyboard, SharedHeadlessSurface};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 170;

/// Short enough that a test loop can wait it out in real milliseconds;
/// see the module doc for why this isn't `bhk_core::DEFAULT_IDLE_TIMEOUT`.
const TEST_IDLE_TIMEOUT: Duration = Duration::from_millis(40);
const FRAME_BUDGET: Duration = Duration::from_millis(5);

/// The iteration (1-indexed) at which the closure captures the "just
/// rendered the initial, still-Active frame" screenshot -- i.e. right
/// after iteration 1's body has completed.
const CHECKPOINT_INITIAL: u32 = 2;
/// The iteration at which the closure captures the "should be blanked by
/// now" screenshot and pushes the wake-triggering `NavIntent` -- chosen so
/// that `(CHECKPOINT_IDLE - 1) * FRAME_BUDGET` (~245ms) is comfortably
/// several multiples of `TEST_IDLE_TIMEOUT` (40ms), so ordinary CI
/// scheduling jitter can't flakily leave the loop short of the timeout.
const CHECKPOINT_IDLE_AND_INJECT: u32 = 50;
/// A handful of iterations past the injection point, so the wake iteration
/// itself (and its render+flush) has definitely completed before the loop
/// stops and the final screenshot is taken.
const TOTAL_ITERATIONS: u32 = 55;

/// Mirrors `headless_http_drive.rs`'s `FixedSyncSource`: a `SyncSource`
/// that always reports the same snapshot, so every render this test
/// observes is driven by the idle/wake machine and injected `NavIntent`s,
/// not incidental sync churn.
struct FixedSyncSource(Vec<VaultItem>);
impl SyncSource for FixedSyncSource {
    fn clear(&mut self) {
        self.0.clear();
    }

    type Error = Infallible;
    fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
        Ok(self.0.clone())
    }
}

fn vault_item(name: &str) -> VaultItem {
    VaultItem { id: uuid::Uuid::new_v4(), name: name.to_string(), username: String::new(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() }
}

fn is_all_black(image: &image::RgbImage) -> bool {
    image.pixels().all(|p| *p == image::Rgb([0, 0, 0]))
}

#[test]
fn driving_to_idle_blanks_the_headless_screenshot_and_an_injected_intent_restores_it() {
    let input_queue: Arc<Mutex<VecDeque<NavIntent>>> = Arc::new(Mutex::new(VecDeque::new()));
    let surface = SharedHeadlessSurface::new();
    let surface_handle = surface.handle();
    // A second handle purely for the closure to capture into, so the
    // `surface_handle` name above stays free for the post-`run` final
    // read without fighting the closure's own capture.
    let surface_handle_for_closure = surface.handle();

    let kv_storage_path = std::env::temp_dir().join(format!("bhk-idle-wake-e2e-test-{}.json", uuid::Uuid::new_v4()));
    let kv_storage = FileStorage::new(kv_storage_path).expect("open a temp kv store");
    let vault_storage_path = std::env::temp_dir().join(format!("bhk-idle-wake-e2e-test-vault-{}.json", uuid::Uuid::new_v4()));
    let vault_storage = FileStorage::new(vault_storage_path).expect("open a temp vault store");
    let mut platform = HostPlatform::new(
        surface,
        HttpInput::new(Arc::clone(&input_queue)),
        kv_storage,
        vault_storage,
        SharedCapturingKeyboard::new(),
        RecordingPowerControl::new(),
    );

    let items = vec![vault_item("Bitwarden.com"), vault_item("GitHub")];
    let mut app = App::new(WIDTH, HEIGHT, items.clone());
    // Bead `ai-bitwarden-hw-key-mwg`: Home is the app root now; this test
    // is about the idle/wake state machine on top of the vault list, so
    // enter it first via a direct (pre-loop) `handle_input` -- doing this
    // before `run` starts keeps it out of the checkpoint-indexed iteration
    // counts (`CHECKPOINT_INITIAL` etc.) below.
    app.handle_input(vec![NavIntent::Activate]); // Home -> Vault
    let mut sync = FixedSyncSource(items);

    let row0_y = TITLE_BAR_HEIGHT + 2;
    let sample_x = 250;
    let highlight = palette::SURFACE_ELEVATED;
    let highlight_rgb8 = image::Rgb([highlight.r() << 3, highlight.g() << 2, highlight.b() << 3]);

    let mut initial_screenshot: Option<image::RgbImage> = None;
    let mut idle_screenshot: Option<image::RgbImage> = None;

    let mut iterations = 0u32;
    run(&mut platform, &mut app, &mut sync, FRAME_BUDGET, Some(TEST_IDLE_TIMEOUT), None, || {
        iterations += 1;

        if iterations == CHECKPOINT_INITIAL {
            let png = surface_handle_for_closure.lock().unwrap().encode_png().expect("iteration 1 flushed");
            initial_screenshot = Some(image::load_from_memory(&png).expect("valid PNG").to_rgb8());
        }

        if iterations == CHECKPOINT_IDLE_AND_INJECT {
            let png = surface_handle_for_closure.lock().unwrap().encode_png().expect("a frame was flushed before going idle");
            idle_screenshot = Some(image::load_from_memory(&png).expect("valid PNG").to_rgb8());

            // The wake-triggering input: queued now, so the very next
            // iteration's `poll()` (this one, about to run) sees it.
            input_queue.lock().unwrap().push_back(NavIntent::Next);
        }

        iterations <= TOTAL_ITERATIONS
    });

    let initial_screenshot = initial_screenshot.expect("checkpoint 1 must have run");
    let idle_screenshot = idle_screenshot.expect("the idle checkpoint must have run");

    assert!(!is_all_black(&initial_screenshot), "the initial render must show real content, not coincidentally start black");
    assert_eq!(*initial_screenshot.get_pixel(sample_x, row0_y), highlight_rgb8, "row 0 starts selected");

    assert!(is_all_black(&idle_screenshot), "the headless screenshot must be all-black once the idle timeout has elapsed");

    let woken_png = surface_handle.lock().unwrap().encode_png().expect("the wake iteration flushed a fresh frame");
    let woken_screenshot = image::load_from_memory(&woken_png).expect("valid PNG").to_rgb8();
    assert!(!is_all_black(&woken_screenshot), "the injected intent must restore the display, not leave it blanked");
    assert_eq!(
        woken_screenshot, initial_screenshot,
        "the wake-triggering intent must be dropped (not delivered to the app), so the restored frame is pixel-identical to the pre-idle one -- row 0 still selected, nothing navigated"
    );
}
