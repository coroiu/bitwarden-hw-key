//! The `desktop` binary: the emulator entry point for the two host run
//! modes (windowed, headless) per
//! `.planning/decisions/2026-08-11-three-mode-testability.md`. Both modes
//! share the exact same `bhk_core::App` + `bhk_core::run` loop; they differ
//! only in which concrete `DisplaySurface`/`InputSource` they hand to a
//! `platform::HostPlatform` (see the presentation-surface ADR).
//!
//! Replaces the old 128x32 `simple_gui` pipeline this file used to run
//! directly (retired in W7 — see `lib.rs`).
//!
//! # Usage
//!
//! Windowed (default): `cargo run --bin desktop --target <host-triple>`
//!
//! Headless: `cargo run --bin desktop --target <host-triple> -- --headless
//! [--dump-png PATH] [--frames N]`. `--dump-png` writes the framebuffer as
//! a PNG after `N` frames (default 1) and exits — the fast path for
//! automated/agent verification. Without `--dump-png`, headless mode runs
//! the loop until an HTTP shutdown, driven entirely over HTTP (W5): `POST
//! /api/input` injects a `NavIntent` (drained every frame by
//! `platform::HttpInput`, the `InputSource` for this mode) and `GET
//! /api/screenshot` returns a PNG of whatever `platform::
//! SharedHeadlessSurface` most recently had flushed to it — the same
//! `HeadlessSurface` PNG path `--dump-png` uses, just shared with the HTTP
//! server thread instead of read once at loop exit. This is how an agent
//! drives and observes the shell with no window and no hardware; see
//! `.planning/decisions/2026-08-11-three-mode-testability.md`.
//!
//! # Security key
//!
//! Both modes serve `CTAPHID` (raw 64-byte reports) on `127.0.0.1:8081` and,
//! over HTTP, `POST /api/nfc/field` (`on`/`off`), `POST /api/nfc/apdu` (raw
//! APDU in and out), `GET /api/fido/state` and `POST /api/fido/decision`
//! (`{"decision":"approve","account":0,"pin":"1234"}` or
//! `{"decision":"deny"}`). The last one needs `--fido-test-approve`, which
//! also shows the test build banner. Passkeys persist in `./data/fido.json`.
//! `--http-addr` and `--ctaphid-addr` override the listen addresses (port 0
//! picks a free one; the bound addresses are printed); only loopback ones are
//! accepted. Web pages cannot use the security key endpoints.
//!
//! The HTTP push server (`POST /api/sync`, `/api/status`, `/api/clear`,
//! `/api/input`, `GET /api/screenshot`, `GET /api/typed`, `/api/shutdown`)
//! keeps running in both modes exactly as before — it's how a companion
//! (or `curl`, or the Web Vault dev harness) gets credentials onto the
//! device; `PushSyncSource` wraps it as the app's `SyncSource`.
//! `/api/screenshot` only does anything in headless mode (404 otherwise);
//! `/api/input` is always accepted, but windowed mode's `WindowedInput`
//! never drains the queue it feeds, so injecting there is a harmless
//! no-op. `/api/typed` — the M2 output-seam analog of `/api/screenshot`
//! (bead `ai-bitwarden-hw-key-gty.5`) — works in *both* modes: it returns
//! a JSON array of every `type_text` request's text captured so far by
//! `platform::SharedCapturingKeyboard`, which every run of the App's
//! `Platform::Keyboard` capability actually is, regardless of run mode.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bhk_core::{run, App, BluetoothSetting, IdlePowerSetting, SyncSource};
use emulator::credentials::vault_item_to_credential;
use emulator::desktop::{DesktopStorage, PushSyncSource, SyncServer};
use emulator::fido::{self, EmulatorFido, FidoEndpoints};
use emulator::platform::{
    FileStorage, HeadlessSurface, HostPlatform, HttpInput, MinifbSurface, RecordingPowerControl, SharedCapturingKeyboard,
    SharedHeadlessSurface, SimulatedBattery, WindowedInput,
};
use minifb::{Window, WindowOptions};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 170;
const WINDOW_SCALE: u32 = 3;
/// ~30fps: generous for a credential list (no animation), light on CPU for
/// a background/agent-driven headless run.
const FRAME_BUDGET: Duration = Duration::from_millis(33);

struct Args {
    headless: bool,
    dump_png: Option<String>,
    frames: u32,
    http_addr: String,
    ctaphid_addr: String,
    fido_test_approve: bool,
}

fn parse_args() -> Args {
    let raw: Vec<String> = std::env::args().collect();
    let headless = raw.iter().any(|a| a == "--headless");
    let dump_png = raw
        .iter()
        .position(|a| a == "--dump-png")
        .and_then(|i| raw.get(i + 1))
        .cloned();
    let frames = raw
        .iter()
        .position(|a| a == "--frames")
        .and_then(|i| raw.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let value = |name: &str, default: &str| {
        raw.iter()
            .position(|a| a == name)
            .and_then(|i| raw.get(i + 1))
            .map_or_else(|| default.to_string(), Clone::clone)
    };
    let http_addr = value("--http-addr", "127.0.0.1:8080");
    let ctaphid_addr = value("--ctaphid-addr", "127.0.0.1:8081");
    let fido_test_approve = raw.iter().any(|a| a == "--fido-test-approve");
    Args { headless, dump_png, frames, http_addr, ctaphid_addr, fido_test_approve }
}

fn main() {
    let args = parse_args();

    println!("Starting desktop emulator ({} mode)...", if args.headless { "headless" } else { "windowed" });

    let storage_backend = Arc::new(Mutex::new(DesktopStorage::new().expect("Failed to create credential storage")));
    let mut server = SyncServer::new(&args.http_addr, storage_backend).expect("Failed to start HTTP server");
    let shutdown_signal = server.get_shutdown_signal();
    let input_queue = server.get_input_queue_ref();
    let button = server.get_button_ref();
    let extra_key = server.get_extra_key_ref();

    // The headless screenshot surface has to be created here (before the
    // server is moved into its request-loop thread below) so the same
    // `Arc<Mutex<HeadlessSurface>>` can be registered on `server` *and*
    // handed to `run_headless`'s `HostPlatform` — that shared handle is
    // what lets `GET /api/screenshot` (served on the HTTP thread) see
    // frames the render loop (on this thread) flushes. Windowed mode never
    // constructs one, so `/api/screenshot` there stays 404.
    let screenshot_surface = if args.headless {
        let surface = SharedHeadlessSurface::new();
        server.set_screenshot_surface(surface.handle());
        Some(surface)
    } else {
        None
    };

    // The `KeyboardOutput` capability, per `HostPlatform`'s doc comment:
    // one `SharedCapturingKeyboard`, shared by both run modes (unlike
    // `screenshot_surface` above, which only exists headless) — registered
    // on `server` here for the same reason: `GET /api/typed` runs on the
    // HTTP thread and needs to see what the render-loop thread's
    // `type_text` calls capture.
    let keyboard = SharedCapturingKeyboard::new();
    server.set_typed_keyboard(keyboard.handle());

    let battery = SimulatedBattery::new();
    server.set_battery(battery.clone());

    let kv_storage = FileStorage::new_default().expect("Failed to open kv store");
    // Bead ai-bitwarden-hw-key-46o.1: the synced vault gets its own
    // large-capacity store, distinct from `kv_storage`'s settings
    // (`IdlePowerSetting`) -- a second `FileStorage` backed by its own
    // file (`./data/vault_store.json`, vs. `kv_storage`'s
    // `./data/kv_store.json`) so the two never collide. See
    // `bhk_core::platform::Platform`'s doc comment for why the vault is
    // split out of the shared `Storage`/NVS-style key/value store.
    let vault_storage = FileStorage::new("./data/vault_store.json").expect("Failed to open vault store");

    // Bead ai-bitwarden-hw-key-dh9: seed `server`'s shared credential
    // handle from the persisted vault BEFORE `server` moves into the HTTP
    // thread below (and before `PushSyncSource::sync()` is ever called),
    // exactly mirroring firmware's `SerialSyncReceiver::seed_vault` call
    // -- see `bhk_core::vault_persistence`'s module doc ("Boot-seeding,
    // not just `App::new`'s `initial_items`") for why. `seed_if_empty`
    // (not an unconditional overwrite) because `SyncServer::new` above
    // already loaded the pre-existing `DesktopStorage`/`credentials.json`
    // dev-aid persistence path -- that already-live data takes priority;
    // this is only a fallback for the case it had nothing (see
    // `seed_if_empty`'s own doc comment). Bead ai-bitwarden-hw-key-46o.1:
    // loads from `vault_storage`, not `kv_storage` -- the vault's home now.
    let persisted_vault_items = bhk_core::vault_persistence::load(&vault_storage);
    server.seed_if_empty(persisted_vault_items.iter().map(vault_item_to_credential).collect());

    // The single persisted idle-power toggle (epic `ai-bitwarden-hw-key-194`)
    // covering both the screensaver and the deep-sleep tiers, loaded once here before
    // `kv_storage` is moved into whichever `HostPlatform` gets built below.
    // Defaults to enabled (screensaver on, matching every build before this
    // setting existed) if never explicitly saved.
    let idle_power = IdlePowerSetting::load(&kv_storage);
    let bluetooth = BluetoothSetting::load(&kv_storage);
    // Bead ai-bitwarden-hw-key-gty.15: these are `run`'s POLICY CONSTANTS
    // (the magnitude to use *if* the tier is enabled), not
    // `idle_power.idle_timeout()`/`.deep_sleep_timeout()` -- those bake in
    // `idle_power.enabled` as it was AT BOOT, which would make a later
    // Settings-screen toggle (disabled -> enabled) unable to ever
    // re-enable the screensaver for the rest of this run. `run` derives
    // the live enabled/disabled gating itself, every iteration, from
    // `App::idle_power()` (seeded from `idle_power` below via `App::
    // set_idle_power`) -- see `run`'s doc comment's "Live idle-power
    // gating" section.
    let idle_timeout = Some(bhk_core::DEFAULT_IDLE_TIMEOUT);
    let deep_sleep_timeout = if bhk_core::power::DEEP_SLEEP_ARMED { Some(bhk_core::DEFAULT_DEEP_SLEEP_TIMEOUT) } else { None };

    let fido = fido::open("./data/fido.json").expect("Failed to open the passkey store");
    server.set_fido(FidoEndpoints::new(fido.clone(), args.fido_test_approve));
    let ctaphid_addr = fido::spawn_ctaphid(&args.ctaphid_addr, fido.clone()).expect("Failed to start the CTAPHID listener");
    println!("CTAPHID listening on {ctaphid_addr}");

    let http_addr = server.local_addr();
    let mut sync_source = server.sync_source();
    std::thread::spawn(move || {
        println!("HTTP server running on http://{http_addr}");
        println!("Endpoints:");
        println!("  POST /api/sync - Sync credentials (CBOR)");
        println!("  GET  /api/status - Get server status");
        println!("  POST /api/clear - Clear credentials");
        println!("  POST /api/input - Inject a NavIntent (JSON; headless mode only takes effect)");
        println!("  POST /api/button - Select button level, \"down\" or \"up\" (headless mode only)");
        println!("  GET  /api/screenshot - PNG of the current framebuffer (headless mode only)");
        println!("  POST /api/nfc/key - Press the extra button: Back, or NFC mode on the home menu (headless mode only)");
        println!("  POST /api/nfc/mode - Start NFC mode with {{\"pin\":...}}, or stop it with {{\"end\":true}} (--fido-test-approve only)");
        println!("  GET  /api/typed - JSON array of captured typed text (M2 output seam)");
        println!("  POST /api/battery - Set the simulated battery (JSON percent, external_power, charging)");
        println!("  POST /api/shutdown - Shutdown emulator");
        println!("  POST /api/nfc/field - NFC field on or off");
        println!("  POST /api/nfc/apdu - One raw APDU, response raw");
        println!("  GET  /api/fido/state - Pending security key prompt and counts");
        println!("  POST /api/fido/decision - Answer the prompt (--fido-test-approve only)");
        loop {
            if let Err(e) = server.handle_request() {
                eprintln!("HTTP server error: {e}");
            }
        }
    });

    let initial_items = sync_source.sync().expect("PushSyncSource::sync is Infallible");

    let mut app = App::new(WIDTH, HEIGHT, initial_items);
    // Bead ai-bitwarden-hw-key-gty.15: seed `App`'s live idle-power cell
    // from whatever was loaded above, so the Settings screen's "Screen
    // sleep" row reflects it (and can toggle it) from the very first
    // frame -- see `App::set_idle_power`'s doc comment.
    app.set_idle_power(idle_power);
    app.set_bluetooth(bluetooth);
    app.set_test_build(args.fido_test_approve);

    // The `PowerControl` capability, per `HostPlatform`'s doc comment: one
    // `RecordingPowerControl`, shared by both run modes the same way
    // `keyboard` above is (only one branch below actually moves it into a
    // `HostPlatform`).
    let power = RecordingPowerControl::new();

    if args.headless {
        let surface = screenshot_surface.expect("headless mode always constructs a screenshot surface above");
        // Keep a second handle to the same `HeadlessSurface` around:
        // `surface` itself is about to be moved into `platform`, but
        // `--dump-png` still needs to read the final frame back out after
        // the loop stops. Built here (rather than inside `run_headless`)
        // so `run_headless` takes a single already-assembled `platform`
        // instead of every one of its ingredients separately -- otherwise
        // it clears clippy's `too_many_arguments` threshold once `keyboard`
        // joins `storage`/`input_queue`/`surface` as a 4th `HostPlatform`
        // ingredient.
        let surface_handle = surface.handle();
        let mut platform = HostPlatform::new(surface, HttpInput::new(input_queue).with_button(button).with_extra_key(extra_key), kv_storage, vault_storage, keyboard, power)
            .with_fido(fido)
            .with_battery(battery);
        run_headless(
            &mut platform,
            &mut app,
            &mut sync_source,
            &shutdown_signal,
            &surface_handle,
            &args,
            idle_timeout,
            deep_sleep_timeout,
        );
    } else {
        run_windowed(&mut app, &mut sync_source, kv_storage, vault_storage, fido, battery, &shutdown_signal, keyboard, power, idle_timeout, deep_sleep_timeout);
    }

    println!("Emulator closed.");
}

#[allow(clippy::too_many_arguments)]
fn run_headless(
    platform: &mut HostPlatform<SharedHeadlessSurface, HttpInput>,
    app: &mut App,
    sync_source: &mut PushSyncSource,
    shutdown_signal: &Arc<std::sync::atomic::AtomicBool>,
    surface_handle: &Arc<Mutex<HeadlessSurface>>,
    args: &Args,
    idle_timeout: Option<Duration>,
    deep_sleep_timeout: Option<Duration>,
) {
    if let Some(path) = &args.dump_png {
        // Bounded run for automated/agent verification: N frames, then dump
        // and exit.
        let mut frame = 0u32;
        run(platform, app, sync_source, FRAME_BUDGET, idle_timeout, deep_sleep_timeout, || {
            frame += 1;
            frame <= args.frames
        });
        surface_handle.lock().unwrap().save_png(path).expect("failed to save headless PNG");
        println!("Wrote headless screenshot to {path} ({WIDTH}x{HEIGHT}, {} frame(s))", args.frames);
    } else {
        println!("Headless mode running. Drive it over HTTP: POST /api/input (NavIntent JSON), GET /api/screenshot (PNG).");
        run(platform, app, sync_source, FRAME_BUDGET, idle_timeout, deep_sleep_timeout, || {
            !shutdown_signal.load(Ordering::Relaxed)
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn run_windowed(
    app: &mut App,
    sync_source: &mut PushSyncSource,
    storage: FileStorage,
    vault_storage: FileStorage,
    fido: EmulatorFido,
    battery: SimulatedBattery,
    shutdown_signal: &Arc<std::sync::atomic::AtomicBool>,
    keyboard: SharedCapturingKeyboard,
    power: RecordingPowerControl,
    idle_timeout: Option<Duration>,
    deep_sleep_timeout: Option<Duration>,
) {
    println!("Controls: Arrow Up/Down (Prev/Next), Enter (Activate), Backspace/Esc (Back)");
    println!("Window size: {}x{} ({WINDOW_SCALE}x scale)", WIDTH * WINDOW_SCALE, HEIGHT * WINDOW_SCALE);

    let mut window = Window::new(
        "Bitwarden HW Key - Desktop Emulator",
        (WIDTH * WINDOW_SCALE) as usize,
        (HEIGHT * WINDOW_SCALE) as usize,
        WindowOptions::default(),
    )
    .unwrap_or_else(|e| panic!("Unable to create window: {e}"));
    window.set_target_fps(60);
    let window = Rc::new(RefCell::new(window));

    let display = MinifbSurface::new(Rc::clone(&window), WIDTH, HEIGHT, WINDOW_SCALE);
    let input = WindowedInput::new(Rc::clone(&window));
    let mut platform = HostPlatform::new(display, input, storage, vault_storage, keyboard, power).with_fido(fido).with_battery(battery);

    println!("Emulator started!");

    let window_for_should_continue = Rc::clone(&window);
    run(&mut platform, app, sync_source, FRAME_BUDGET, idle_timeout, deep_sleep_timeout, || {
        window_for_should_continue.borrow().is_open() && !shutdown_signal.load(Ordering::Relaxed)
    });
}
