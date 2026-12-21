//! The unified, `Platform`-generic main loop (W7): the one piece of code
//! that drives an [`App`] regardless of which run mode (headless, windowed,
//! real-target) it's given a [`Platform`] for. Per the presentation-surface
//! ADR, the three modes must differ *only* in which concrete
//! `DisplaySurface`/`InputSource`/`Clock`/`Storage` they hand to [`run`] —
//! this function itself never branches on which mode it's in.
//!
//! ```text
//! loop {
//!     let intents = input.poll();
//!     app.handle_input(intents);
//!     app.step(sync);
//!     if app.dirty() {
//!         let fb = app.render();
//!         display.flush(&fb);
//!     }
//!     sleep(frame_budget - elapsed);
//! }
//! ```
//!
//! Note the `if app.dirty()` gate: render+flush only happen when
//! something actually changed, not unconditionally every iteration — an
//! idle loop (no input, no sync changes) still spins at `frame_budget`
//! cadence but skips the expensive part entirely. The off-by-default
//! `frame-timing` feature (bead ai-bitwarden-hw-key-ego) logs a rolling
//! average of render/flush durations for exactly the frames that *do*
//! take this path — see [`FrameTiming`].
//!
//! # Idle/wake (epic `ai-bitwarden-hw-key-dje`)
//!
//! `run` owns a second, small state machine — `Active`/`Asleep` — layered
//! on top of the above. It is entirely local to this loop: `App` and
//! `Navigator`/`NavIntent` know nothing about it, per the presentation-
//! surface ADR's "core stays platform-free" rule (`DisplaySurface::
//! set_power` is the seam, added in `ai-bitwarden-hw-key-dje.1`).
//!
//! ```text
//! if idle_timeout is None: never sleeps (the screensaver-disabled seam).
//! intents = input.poll()                 // every iteration, asleep or not
//! if intents non-empty:
//!     last_input = now
//!     if Asleep: set_power(On); Active; app.mark_dirty(); DROP intents
//!     else:      app.handle_input(intents)
//! else if Active && now - last_input >= idle_timeout:
//!     set_power(Off); Asleep
//! app.step(sync)                          // always, even while Asleep
//! if app.dirty() && Active: render + flush // blanked while Asleep
//! ```
//!
//! Two decisions worth calling out because they are easy to get backwards:
//!
//! - The wake-triggering input is **never** forwarded to `app.handle_input`
//!   — the first input after `Asleep` only wakes the display; navigation
//!   resumes on the *next* poll. This is why waking still calls
//!   `app.mark_dirty()` directly: the framebuffer's content never changed
//!   while blanked, but the display needs a fresh flush once it's back on.
//! - A sync landing while `Asleep` does **not** wake the display (only
//!   user input does) — `app.step` still runs and may set `dirty`, but the
//!   render+flush gate stays closed, so the app is left dirty and blanked;
//!   the next real wake renders that pending change immediately.
//!
//! # Deep sleep (epic `ai-bitwarden-hw-key-194`)
//!
//! A second, deeper tier layered below the display-blank tier above,
//! gated by its own `deep_sleep_timeout: Option<Duration>` parameter —
//! mirroring `idle_timeout`'s own "`None` disables it entirely" contract.
//! When `Some(Tb)`, every iteration with no polled input additionally
//! checks, using the exact same `last_input` clock the screensaver tier
//! already tracks:
//!
//! ```text
//! if keyboard().link_state() in {Connected, Pairing}
//!    or power().on_external_power()
//!    or a request or NFC screen is up:
//!     vetoed_at = now
//! else if now - last_input >= Tb and now - vetoed_at >= 60 s:
//!     power().enter_deep_sleep()
//! ```
//!
//! `Tb` is expected to be well past `Ta` (see `crate::power`'s doc
//! comment), so in practice the display is already blanked by the time
//! this can fire — but the check is independent of `PowerState`, not
//! gated on `Asleep`, so a test (or an unusual `Tb <= Ta` configuration)
//! that jumps straight past `Tb` in one step still behaves correctly.
//!
//! The link-state and external-power vetoes exist so deep sleep can never
//! pull the rug out from under an active BLE HID session or a
//! USB-connected dev/flash/charging session — see
//! `crate::platform::PowerControl`'s doc comment. The 60 s after the last one
//! clears lets a cable or a host that has just gone come back. On real
//! hardware `enter_deep_sleep` does not return: the wake is a fresh boot. It
//! returns if the platform would not sleep (a button is down), which counts as
//! input.
//!
//! # Why `should_continue` instead of an unconditional `loop`
//!
//! A bare infinite loop is exactly right for the real-target firmware
//! binary (it never exits) and is what the two host binaries use in
//! practice too — but host callers need *some* way to stop the loop
//! (closing the window, an HTTP shutdown signal, or — for headless
//! automated verification — "stop after N frames so a screenshot can be
//! taken and the process can exit"). Rather than hardcode any of those
//! conditions here (which would smuggle a run-mode-specific concept into
//! supposedly mode-generic code), the loop takes a `should_continue`
//! predicate and lets each binary decide what "keep going" means for it.
//! The firmware binary just passes `|| true`.
//!
//! # Why sleeping is `std::thread::sleep`, not a `Clock` method
//!
//! `Clock` (frozen in W1, see `crate::platform`) only exposes `now()`, not
//! a sleep primitive — deliberately: the trait models *reading* wall-clock
//! time, not scheduling. `std::thread::sleep` is available on both targets
//! today (the same `std`-on-ESP-IDF support that makes `Instant` available
//! per `crate::platform`'s doc comment covers `thread::sleep` too), so
//! there is no portability reason to route it through an injected trait.

use std::time::{Duration, Instant};

use crate::app::App;
use crate::fido::{PinRequest, FidoLink, PendingPrompt, PromptAnswer};
use crate::input::NavIntent;
use crate::fido_request_view::{
    fido_request_screen, nfc_message_screen, nfc_mode_screen, InputGuard, NfcMessage,
};
use crate::pin_entry::{nfc_pin_screen, PinEntryView};
use crate::platform::{Clock, DisplayPower, DisplaySurface, HidLinkState, InputSource, KeyboardOutput, Platform, PowerControl, Storage};
use crate::sync_source::SyncSource;
use crate::vault_persistence;

/// Rolling-average frame-timing accumulator, active only behind the
/// off-by-default `frame-timing` feature (bead ai-bitwarden-hw-key-ego).
/// Diagnostic-only: measures where a *rendered* (dirty) frame's time
/// actually goes -- render-into-framebuffer vs. flush-to-display -- using
/// the same injected [`Clock`] the loop itself uses for its frame-budget
/// sleep, so these numbers are directly comparable to `frame_budget`.
///
/// Only dirty frames are counted (a frame that skips render+flush
/// entirely has nothing meaningful to report for either duration), so
/// "30 frames" here means 30 *rendered* frames, however many total loop
/// iterations that spans.
#[cfg(feature = "frame-timing")]
struct FrameTiming {
    render_total: Duration,
    flush_total: Duration,
    count: u32,
}

/// Rate-limits `DisplaySurface` failure logging (both `flush` and
/// `set_power`) so a persistently-failing display doesn't spam the log at
/// frame rate.
///
/// Bead ai-bitwarden-hw-key-mqk: a DMA misconfiguration once made
/// `flush` fail on *every single frame*, and because `run`'s loop
/// discarded the `Result` outright, the screen just silently froze on
/// the last good frame with no signal anywhere — it looked like a hang,
/// not a failure, until someone happened to look at the actual panel.
/// The loop must still stay infallible (per the presentation-surface
/// ADR: device-specific errors are absorbed at the surface adapter, not
/// propagated into the platform-free core) — this only adds
/// *visibility*, logging a warning on the first failure (so a
/// transition from healthy to broken is never silent) and then every
/// [`FlushErrorTracker::REPEAT_INTERVAL`]th consecutive failure after
/// that (so a *persistent* failure keeps showing up over serial without
/// drowning normal operation in per-frame noise), resetting on the next
/// success so a later failure logs fresh again.
///
/// Bead ai-bitwarden-hw-key-dje.2 reuses this exact pattern (rather than
/// silently discarding the `Result`, which is the class of bug the mqk
/// fix above exists to prevent) for `DisplaySurface::set_power` failures
/// — `run` holds a second, independently-labeled instance for that.
struct FlushErrorTracker {
    consecutive_errors: u32,
    /// Identifies which `DisplaySurface` method this instance is tracking,
    /// for the log line only (e.g. `"DisplaySurface::flush"` vs.
    /// `"DisplaySurface::set_power"`).
    label: &'static str,
}

impl FlushErrorTracker {
    /// Arbitrary, not tuned against a real failure's time-to-notice
    /// requirement: at the 33ms/frame budget this is roughly every 5
    /// seconds, which is frequent enough that a human watching serial
    /// output won't wait long to see it repeat, without being frequent
    /// enough to look like per-frame spam.
    const REPEAT_INTERVAL: u32 = 150;

    const fn new(label: &'static str) -> Self {
        Self { consecutive_errors: 0, label }
    }

    /// Records a failed call and logs a warning if this is the first
    /// failure since the last success, or every `REPEAT_INTERVAL`th one
    /// after that.
    fn on_err(&mut self, error: &impl core::fmt::Debug) {
        self.consecutive_errors += 1;
        if self.consecutive_errors == 1 || self.consecutive_errors % Self::REPEAT_INTERVAL == 0 {
            log::warn!("{} failed ({} consecutive): {error:?}", self.label, self.consecutive_errors);
        }
    }

    /// Records a successful call, resetting the consecutive-error count
    /// so a later failure is treated as a fresh "just started failing"
    /// event (and logged immediately) rather than a continuation of an
    /// old, already-resolved one.
    fn on_ok(&mut self) {
        self.consecutive_errors = 0;
    }
}

/// The idle/wake state machine's two states (see the module doc). Local to
/// `run` — never exposed to `App`/`Navigator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerState {
    Active,
    Asleep,
}

/// The `Debug` value [`FlushErrorTracker::on_err`] logs when
/// `Platform::keyboard().type_text()` returns `false`. `KeyboardOutput::
/// type_text` reports failure as a plain `bool`, not a `Result<_, E>`
/// (see its doc comment — this is a non-blocking enqueue, not a fallible
/// I/O call with a rich error type), so there is no real error value to
/// pass `on_err`; this marker exists only to give the shared
/// `FlushErrorTracker` (see its doc comment on why `DisplaySurface::
/// flush`/`set_power` failures are tracked the same way) something
/// `Debug` to log.
struct KeyboardEnqueueFailed;

impl core::fmt::Debug for KeyboardEnqueueFailed {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "type_text returned false (link not Connected, or its outbound queue is full)")
    }
}

#[cfg(feature = "frame-timing")]
impl FrameTiming {
    const WINDOW: u32 = 30;

    const fn new() -> Self {
        Self { render_total: Duration::ZERO, flush_total: Duration::ZERO, count: 0 }
    }

    /// Records one dirty frame's render/flush durations; logs and resets
    /// the accumulator once `WINDOW` frames have been recorded.
    fn record(&mut self, render: Duration, flush: Duration) {
        self.render_total += render;
        self.flush_total += flush;
        self.count += 1;

        if self.count >= Self::WINDOW {
            let n = f64::from(self.count);
            let avg_render_ms = self.render_total.as_secs_f64() * 1000.0 / n;
            let avg_flush_ms = self.flush_total.as_secs_f64() * 1000.0 / n;
            let avg_total_ms = avg_render_ms + avg_flush_ms;
            let fps = if avg_total_ms > 0.0 { 1000.0 / avg_total_ms } else { 0.0 };
            log::info!(
                "frame-timing: render={avg_render_ms:.2}ms flush={avg_flush_ms:.2}ms total={avg_total_ms:.2}ms -> {fps:.1}fps (avg over {} rendered frames)",
                self.count
            );
            *self = Self::new();
        }
    }
}

/// How long deep sleep waits after the last veto clears, so that a cable or a
/// host that has just gone can come back.
const DEEP_SLEEP_GRACE: Duration = Duration::from_secs(60);

/// How long a wink blanks the display.
const WINK_DARK: Duration = Duration::from_millis(200);

/// What the security key has put above the user's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    /// The request screen of this prompt.
    Request(u32),
    /// PIN entry to start NFC mode.
    NfcPin,
    /// NFC mode is on, waiting for its tap.
    NfcMode,
    /// What NFC did, or could not do (the number tells messages apart).
    Message(u32),
}

/// How long what NFC did stays up when nobody closes it.
const MESSAGE_SHOWN: Duration = Duration::from_secs(8);
/// How long PIN entry for NFC mode waits: it would otherwise keep the display
/// on forever.
const NFC_PIN_SHOWN: Duration = Duration::from_millis(crate::fido::NFC_MODE_TIMEOUT_MS);

/// The user-driven part of the NFC screens, which the security key's own state
/// does not tell.
#[derive(Default)]
struct NfcUi {
    /// PIN entry for NFC mode is open, until this time.
    pin_until: Option<Instant>,
    message: Option<(u32, NfcMessage, Instant)>,
    posted: u32,
}

impl NfcUi {
    fn post(&mut self, message: NfcMessage, now: Instant) {
        self.posted = self.posted.wrapping_add(1);
        self.message = Some((self.posted, message, now + MESSAGE_SHOWN));
    }

    fn clear(&mut self) {
        self.pin_until = None;
        self.message = None;
    }

    /// The extra button on the home menu: start NFC mode if the PIN is
    /// cached, else ask for the PIN, or say why not.
    fn start(&mut self, fido: &mut impl FidoLink, now: Instant) {
        let status = fido.status();
        if !status.nfc_enabled {
            self.post(NfcMessage::NfcOff, now);
        } else if status.pin_set && status.pin_unlocked && fido.start_nfc_mode_unlocked().is_ok() {
            self.clear();
        } else if !status.pin_set || fido.pin_rng().is_none() {
            self.post(NfcMessage::NoPin, now);
        } else {
            self.pin_until = Some(now + NFC_PIN_SHOWN);
        }
    }
}

/// Makes the interrupt screen match the security key: its pending prompt, else
/// NFC mode, else what the user is doing with NFC, else nothing. Returns
/// whether the screen changed.
fn show_interrupt(
    app: &mut App,
    fido: &mut impl FidoLink,
    pending: Option<&PendingPrompt>,
    shown: &mut Option<Interrupt>,
    ui: &mut NfcUi,
    now: Instant,
) -> bool {
    if let Some(notice) = fido.take_nfc_notice() {
        ui.post(NfcMessage::Tap(notice), now);
    }
    if ui.message.as_ref().is_some_and(|(_, _, until)| now >= *until) {
        ui.message = None;
    }
    if ui.pin_until.is_some_and(|until| now >= until) {
        ui.pin_until = None;
    }
    let mut mode_remaining = Duration::ZERO;
    let wanted = if let Some(pending) = pending {
        Some(Interrupt::Request(pending.prompt.id))
    } else {
        let status = fido.status();
        if status.nfc_mode {
            mode_remaining = status.nfc_mode_remaining;
            // Whatever was open led here or is stale now.
            ui.clear();
            Some(Interrupt::NfcMode)
        } else if ui.pin_until.is_some() {
            Some(Interrupt::NfcPin)
        } else {
            ui.message.as_ref().map(|(id, _, _)| Interrupt::Message(*id))
        }
    };
    if wanted == *shown {
        if let Some(pending) = pending {
            app.update_prompt(pending);
        }
        return false;
    }
    match (wanted, pending) {
        (_, Some(pending)) => app.present_interrupt(fido_request_screen(pending, fido.pin_rng())),
        (Some(Interrupt::NfcMode), None) => app.present_interrupt(nfc_mode_screen(mode_remaining)),
        (Some(Interrupt::NfcPin), None) => match fido.pin_rng() {
            Some(rng) => app.present_interrupt(nfc_pin_screen(PinEntryView::nfc_mode(rng))),
            None => ui.pin_until = None,
        },
        (Some(Interrupt::Message(_)), None) => {
            if let Some((_, message, _)) = &ui.message {
                app.present_interrupt(nfc_message_screen(message.clone()));
            }
        }
        (Some(Interrupt::Request(_)) | None, None) => app.dismiss_interrupt(),
    }
    *shown = wanted;
    true
}

/// Carries out what widgets asked of the security key and hands each outcome
/// back to the widget on top. An outcome may lead to another request. Returns
/// whether the user left NFC mode (so its screens go too).
pub(crate) fn serve_security_key(fido: &mut impl FidoLink, app: &mut App) -> bool {
    let mut ended = false;
    loop {
        let requests = app.take_pin_requests();
        let answers = app.take_answers();
        let end_nfc = app.take_end_nfc_mode();
        if requests.is_empty() && answers.is_empty() && !end_nfc {
            return ended;
        }
        if end_nfc {
            fido.end_nfc_mode();
            ended = true;
        }
        for request in requests {
            let result = fido.apply_pin(&request);
            if matches!(request, PinRequest::FactoryReset) && result.is_ok() {
                app.reset_bluetooth();
            }
            app.deliver_fido_result(result.as_ref().map(|&()| ()));
        }
        for (prompt_id, answer) in answers {
            let approving = matches!(answer, PromptAnswer::Approve { .. });
            let result = fido.resolve(prompt_id, answer);
            if let Err(error) = &result {
                log::warn!("security key answer not applied: {error}");
            }
            if approving {
                app.deliver_fido_result(result.as_ref().map(|&()| ()));
            }
        }
    }
}

/// Runs the app loop against `platform` until `should_continue` returns
/// `false`. `frame_budget` is the target time per iteration (input poll +
/// app step + render + flush); if an iteration finishes early, the
/// remainder of the budget is spent asleep so the loop doesn't spin.
///
/// Takes `platform`/`app`/`sync` by `&mut` (rather than by value) so
/// callers retain ownership after `run` returns — e.g. a headless caller
/// that wants to encode a PNG from its concrete `HeadlessSurface` once the
/// loop stops.
///
/// `<P::Display as DisplaySurface>::Error: Debug` (bead
/// ai-bitwarden-hw-key-mqk) is required so a persistently-failing
/// `flush` can be logged (see [`FlushErrorTracker`]) — every concrete
/// `DisplaySurface` in this codebase already satisfies this (firmware's
/// `St7789SurfaceError` derives `Debug`; the emulator surfaces use
/// `Infallible`, which is `Debug`), so this is not expected to be a
/// breaking bound for any real caller.
///
/// `idle_timeout` is the idle-screensaver seam (epic
/// `ai-bitwarden-hw-key-dje`): `None` disables it entirely (the display
/// is never told to power off), matching today's behavior exactly; `Some`
/// blanks the display via `DisplaySurface::set_power` after that much
/// wall-clock time with no polled input, and restores it on the next
/// input (see the module doc for the full state machine). Firmware and
/// the emulator both pass `Some(bhk_core::power::DEFAULT_IDLE_TIMEOUT)`;
/// only this function's own tests exercise `None`.
///
/// `deep_sleep_timeout` is the deeper power tier's seam (epic
/// `ai-bitwarden-hw-key-194`, see the module doc's "Deep sleep" section):
/// `None` disables it entirely, mirroring `idle_timeout`'s own contract;
/// `Some` calls `PowerControl::enter_deep_sleep` after that much idle
/// time, provided the link isn't `Connected`/`Pairing` and the platform
/// isn't on external power, and neither has been so for 60 s.
///
/// # Live idle-power gating (bead `ai-bitwarden-hw-key-gty.15`)
///
/// `idle_timeout`/`deep_sleep_timeout` are **policy constants** (the
/// magnitude to use *if* a tier is enabled) — they are not, by
/// themselves, "is the screensaver on right now". That question is
/// answered live, every iteration, by `app.idle_power().enabled` (bead
/// `ai-bitwarden-hw-key-gty.15`'s Settings-screen "Screen sleep" toggle,
/// which flips `App`'s own `Rc<Cell<IdlePowerSetting>>` in place — see
/// `App::idle_power`'s doc comment): when `enabled` is `false`, **both**
/// parameters are forced to `None` for that iteration regardless of what
/// was passed in (Ada's "one toggle disables the screensaver AND deep
/// sleep together" design, `IdlePowerSetting`'s own doc comment); when
/// `true`, whatever `Option` was actually passed in is used unchanged —
/// this never *invents* a `Some` a caller didn't configure, so tests that
/// pass `None` because they don't care about idle/deep-sleep behavior
/// (the majority of this module's own test suite, which never touches
/// `App`'s idle-power setting and so sees `enabled: true`, `App::new`'s
/// default) are unaffected either way. A caller that wants a *fixed*
/// short test timeout (`emulator/tests/idle_wake_headless_e2e.rs`, which
/// cannot wait out the real 120s `DEFAULT_IDLE_TIMEOUT`) still gets it,
/// live-gated only on the boolean — deliberately NOT derived from
/// `IdlePowerSetting::idle_timeout()`/`deep_sleep_timeout()` directly
/// (which hardcode `DEFAULT_IDLE_TIMEOUT`/`DEFAULT_DEEP_SLEEP_TIMEOUT` and
/// the `DEEP_SLEEP_ARMED` gate), which would make the
/// *values* untestable independent of those constants. This makes the
/// toggle take effect live, with no restart, while every existing caller
/// (including this module's own extensive idle/deep-sleep policy tests,
/// which inject specific `Duration`s to cross timeouts deterministically
/// in zero real time) keeps working unchanged.
///
/// Whenever the setting changes (`App::take_settings_dirty`), this
/// function also persists it via `IdlePowerSetting::save(platform.
/// storage())` — see the "Settings persistence" section below.
///
/// # Settings persistence (bead `ai-bitwarden-hw-key-gty.15`)
///
/// Every iteration, after dispatching this iteration's input, `run`
/// checks `App::take_settings_dirty()` (set whenever the Settings
/// screen's toggle wrote a new `IdlePowerSetting` into `App`'s live
/// cell) and, only on `true`, persists it via `platform.storage()` —
/// mirroring the vault's own persist-on-change hook below. A save
/// failure is logged (`<P::Storage as Storage>::Error: Debug`) and
/// otherwise ignored, per the same device-specific-errors-stay-out-of-
/// the-core-loop posture `FlushErrorTracker` and the vault-persistence
/// hook already follow.
///
/// # Clear-all-items (bead `ai-bitwarden-hw-key-gty.15`)
///
/// Every iteration, after the vault-persist-on-change check below, `run`
/// checks `App::take_vault_clear_requested()` (set by the Settings
/// screen's destructive "Clear everything" confirm) and, only on `true`,
/// calls `App::clear_vault(sync, platform.vault_storage())` — which wipes
/// the sync source's buffer, the in-RAM `VaultStore` and the persisted blob (`crate::
/// vault_persistence::clear_all`). A core widget can't do this itself
/// (core is platform-free, no `Storage` access), hence the flag — mirrors
/// the settings-dirty seam immediately above it. A clear failure is
/// logged and otherwise ignored, same posture as every other `Storage`
/// failure in this loop.
///
/// # Vault persistence (bead `ai-bitwarden-hw-key-194`'s follow-up,
/// `ai-bitwarden-hw-key-dh9`)
///
/// Every iteration, after `app.step(sync)`, `run` checks that call's
/// return value (whether the vault's item set itself changed — see
/// `App::step`'s doc comment). Only on `true` does it call
/// `crate::vault_persistence::save(platform.vault_storage(), &app.
/// vault_items())`, persisting the freshly-synced vault so it survives a
/// reboot without a re-sync. This is unconditional (no setting gates it,
/// unlike the idle-power tiers above) and independent of `PowerState` —
/// it runs even while blanked, mirroring `app.step` itself. A save
/// failure is logged (`<P::VaultStorage as Storage>::Error: Debug`, added
/// below for exactly this) and otherwise ignored, per the same
/// device-specific-errors-stay-out-of-the-core-loop posture as
/// `FlushErrorTracker` above — there is nothing more this loop could do
/// about a failed flash write than log it and keep serving the
/// (unpersisted, but still correct in RAM) vault this frame.
///
/// Bead `ai-bitwarden-hw-key-46o.1`: the vault is persisted through
/// `Platform::vault_storage()`, a dedicated large-capacity store, not
/// `Platform::storage()` — see `crate::platform::Platform`'s doc comment
/// for why the two are split.
pub fn run<P: Platform, S: SyncSource>(
    platform: &mut P,
    app: &mut App,
    sync: &mut S,
    frame_budget: Duration,
    idle_timeout: Option<Duration>,
    deep_sleep_timeout: Option<Duration>,
    mut should_continue: impl FnMut() -> bool,
) where
    S::Error: std::fmt::Display,
    <P::Display as DisplaySurface>::Error: core::fmt::Debug,
    <P::Storage as Storage>::Error: core::fmt::Debug,
    <P::VaultStorage as Storage>::Error: core::fmt::Debug,
{
    #[cfg(feature = "frame-timing")]
    let mut frame_timing = FrameTiming::new();
    let mut flush_errors = FlushErrorTracker::new("DisplaySurface::flush");
    let mut power_errors = FlushErrorTracker::new("DisplaySurface::set_power");
    let mut keyboard_errors = FlushErrorTracker::new("KeyboardOutput::type_text");

    let mut power_state = PowerState::Active;
    let mut last_input = platform.clock().now();
    // When something last stood in the way of deep sleep.
    let mut deep_sleep_vetoed_at: Option<Instant> = None;
    let mut shown: Option<Interrupt> = None;
    // Set while a wink holds the display dark.
    let mut wink_until = None;
    let mut input_guard = InputGuard::default();
    let mut nfc_ui = NfcUi::default();

    platform.fido().set_vault_passkeys(&app.vault_items());
    let applied = platform.keyboard().set_bluetooth(app.bluetooth().enabled);
    app.set_bluetooth_applied(applied);

    while should_continue() {
        let frame_start = platform.clock().now();

        let mut intents = platform.input().poll();
        let mut extra_key = platform.input().take_extra_key();

        // Security key requests come before input: whatever was pressed in
        // the iteration that changes the screen was aimed at the old one.
        let pending = platform.fido().pending_prompt();
        let was_shown = shown;
        if show_interrupt(app, platform.fido(), pending.as_ref(), &mut shown, &mut nfc_ui, frame_start) {
            input_guard.arm();
        }
        let mut guarded = input_guard.blocks(frame_start);
        if guarded {
            intents.clear();
            extra_key = false;
        }
        // The extra button is Back everywhere but the home menu, where it
        // starts NFC mode. As Back it goes through the screen on top like the
        // long-press, so screens that capture Back decide what it means: a
        // request is denied, PIN entry and NFC mode are left.
        if extra_key {
            last_input = frame_start;
            if app.at_home() {
                nfc_ui.start(platform.fido(), frame_start);
                if show_interrupt(app, platform.fido(), None, &mut shown, &mut nfc_ui, frame_start) {
                    input_guard.arm();
                    guarded = true;
                    intents.clear();
                }
            } else {
                intents.push(NavIntent::Back);
            }
        }
        // Unknown, not up, while input is not reaching the screen: a hold must
        // never see a release that did not happen.
        let button_held = (!guarded && power_state == PowerState::Active)
            .then(|| platform.input().button_held());
        app.set_button_held(button_held);
        // A held button is the user being here.
        if button_held == Some(true) {
            last_input = frame_start;
        }
        if shown.is_some() || was_shown.is_some() {
            last_input = frame_start;
        }
        // Unlike a sync, a new request for the user wakes the display.
        if shown.is_some() && shown != was_shown && power_state == PowerState::Asleep {
            match platform.display().set_power(DisplayPower::On) {
                Ok(()) => power_errors.on_ok(),
                Err(error) => power_errors.on_err(&error),
            }
            power_state = PowerState::Active;
        }

        // A wink from the host flashes the screen. Waking a sleeping display
        // is flash enough.
        if platform.fido().take_wink() && wink_until.is_none() {
            let power = if power_state == PowerState::Asleep {
                power_state = PowerState::Active;
                last_input = frame_start;
                app.mark_dirty();
                DisplayPower::On
            } else {
                wink_until = Some(frame_start + WINK_DARK);
                DisplayPower::Off
            };
            match platform.display().set_power(power) {
                Ok(()) => power_errors.on_ok(),
                Err(error) => power_errors.on_err(&error),
            }
        }
        if wink_until.is_some_and(|until| frame_start >= until) {
            wink_until = None;
            if power_state == PowerState::Active {
                match platform.display().set_power(DisplayPower::On) {
                    Ok(()) => power_errors.on_ok(),
                    Err(error) => power_errors.on_err(&error),
                }
                app.mark_dirty();
            }
        }

        // Published every iteration, asleep or not, and before this
        // iteration's own input is dispatched below (bead
        // `ai-bitwarden-hw-key-gty.7`) -- a "Type X" row activated in this
        // same frame must gate on the link state as of *this* frame, not
        // whatever `set_link_state` last saw. Mirrors `app.step`'s own
        // "runs every iteration regardless of power state" contract (see
        // the module doc); `set_link_state` itself only marks the app
        // dirty when the value actually changed. Kept in a local so the
        // deep-sleep policy below (bead `ai-bitwarden-hw-key-194`) can
        // reuse this same frame's reading instead of calling
        // `platform.keyboard().link_state()` a second time.
        let link_state = platform.keyboard().link_state();
        let transport = platform.keyboard().transport();
        app.set_keyboard_indicator(crate::platform::KeyboardIndicator {
            state: link_state,
            transport: transport.unwrap_or(crate::platform::OutputTransport::Ble),
        });

        app.set_battery(platform.battery(), power_state == PowerState::Asleep);

        // Bead ai-bitwarden-hw-key-gty.15: live-gate this iteration's
        // idle/deep-sleep policy constants on the Settings screen's
        // "Screen sleep" toggle -- see this function's doc comment
        // ("Live idle-power gating") for why this reads `App`'s live cell
        // rather than deriving the *values* from `IdlePowerSetting`
        // directly.
        let idle_power_enabled = app.idle_power().enabled;
        let idle_timeout = if idle_power_enabled { idle_timeout } else { None };
        let deep_sleep_timeout = if idle_power_enabled { deep_sleep_timeout } else { None };

        if intents.is_empty() {
            // Never sleeps while a request is waiting, nor before a changed
            // screen is flushed: asleep, nothing flushes, and the input guard
            // would drop the input that wakes the display.
            let may_sleep = shown.is_none() && !input_guard.awaits_flush();
            let idle_timeout = idle_timeout.filter(|_| may_sleep);
            if let Some(idle_timeout) = idle_timeout {
                if power_state == PowerState::Active && frame_start.saturating_duration_since(last_input) >= idle_timeout {
                    match platform.display().set_power(DisplayPower::Off) {
                        Ok(()) => power_errors.on_ok(),
                        Err(error) => power_errors.on_err(&error),
                    }
                    power_state = PowerState::Asleep;
                    // NFC mode ends with the screen; the PIN cache does not.
                    platform.fido().end_nfc_mode();
                    app.sleep();
                }
            }

            // Deep sleep: see the module doc. Independent of `power_state`; in
            // practice `Tb` is well past `Ta`, so the screen is already off.
            // The vetoes are read on every iteration, to know when the last
            // one cleared.
            if let Some(deep_sleep_timeout) = deep_sleep_timeout {
                if !may_sleep
                    || matches!(link_state, HidLinkState::Connected | HidLinkState::Pairing)
                    || platform.power().on_external_power()
                {
                    deep_sleep_vetoed_at = Some(frame_start);
                } else if frame_start.saturating_duration_since(last_input) >= deep_sleep_timeout
                    && deep_sleep_vetoed_at.map_or(true, |at| frame_start.saturating_duration_since(at) >= DEEP_SLEEP_GRACE)
                {
                    // The PIN cache ends here, also if the platform turns
                    // out not to sleep.
                    platform.fido().lock_pin();
                    platform.power().enter_deep_sleep();
                    // It only returns if the platform did not sleep (a button
                    // is down): that counts as input.
                    last_input = frame_start;
                }
            }
        } else {
            last_input = frame_start;
            match power_state {
                PowerState::Asleep => {
                    // The wake-triggering input only wakes the display —
                    // it is deliberately never forwarded to
                    // `app.handle_input` (see the module doc). `App`
                    // never learns it was asleep; `mark_dirty` forces the
                    // fresh flush the just-woken display needs even
                    // though nothing on screen actually changed.
                    match platform.display().set_power(DisplayPower::On) {
                        Ok(()) => power_errors.on_ok(),
                        Err(error) => power_errors.on_err(&error),
                    }
                    power_state = PowerState::Active;
                    app.mark_dirty();
                }
                PowerState::Active => {
                    app.handle_input(intents);

                    // Drain any `Action::Emit`s the just-dispatched intents
                    // produced and forward each to the platform's keyboard
                    // sink. Only reachable here (not in the `Asleep` arm
                    // above): the wake-triggering intent is never forwarded
                    // to `app.handle_input`, so it can never itself produce
                    // output.
                    if serve_security_key(platform.fido(), app) {
                        nfc_ui.clear();
                    }

                    for request in app.take_output() {
                        if platform.keyboard().type_text(request) {
                            keyboard_errors.on_ok();
                        } else {
                            keyboard_errors.on_err(&KeyboardEnqueueFailed);
                        }
                    }
                }
            }
        }

        // Bead ai-bitwarden-hw-key-gty.15: persist the idle-power setting
        // whenever the Settings screen's toggle changed it -- see this
        // function's doc comment ("Settings persistence"). Runs every
        // iteration, asleep or not, mirroring the vault-persistence hook
        // just below (a toggle can only actually happen while `Active`,
        // but there's no harm checking the drained flag unconditionally).
        if app.take_settings_dirty() {
            if let Err(error) = app.idle_power().save(platform.storage()) {
                log::warn!("failed to persist idle-power setting to storage: {error:?}");
            }
        }

        // Saved before the radio is switched: a hang or crash in the switch
        // then comes back up in the wanted state.
        if app.take_bluetooth_dirty() {
            let setting = app.bluetooth();
            if let Err(error) = setting.save(platform.storage()) {
                log::warn!("failed to persist the Bluetooth setting to storage: {error:?}");
            }
            let applied = platform.keyboard().set_bluetooth(setting.enabled);
            app.set_bluetooth_applied(applied);
        }

        // Runs every iteration, asleep or not: a sync landing while
        // blanked does not wake the display (only user input does, per
        // the branch above), but it must still be reflected once the
        // display wakes — see the render+flush gate just below.
        //
        // `true` means the vault's item set itself changed (bead
        // ai-bitwarden-hw-key-dh9, see `App::step`'s doc comment) -- the
        // trigger to persist it, independent of `power_state`/`dirty`
        // (a sync landing while blanked must still be saved, even though
        // it isn't rendered until the next wake).
        if app.step(sync) {
            let items = app.vault_items();
            if let Err(error) = vault_persistence::save(platform.vault_storage(), &items) {
                log::warn!("failed to persist synced vault to storage: {error:?}");
            }
            platform.fido().set_vault_passkeys(&items);
        }

        // Bead ai-bitwarden-hw-key-gty.15: the Settings screen's "Clear
        // all items" confirm routes through this flag rather than a core
        // widget mutating `Storage` directly (core is platform-free) --
        // see this function's doc comment ("Clear-all-items") and
        // `App::clear_vault`'s doc comment.
        if app.take_vault_clear_requested() {
            if let Err(error) = app.clear_vault(sync, platform.vault_storage()) {
                log::warn!("failed to clear persisted vault from storage: {error:?}");
            }
            // Vault passkeys go with the vault; device passkeys stay (see the
            // isolation rule in `crate::fido`).
            platform.fido().set_vault_passkeys(&app.vault_items());
        }

        // After input, so that a screen just pushed starts from the truth.
        if app.wants_fido_status() {
            let status = platform.fido().status();
            app.deliver_fido_status(&status, frame_start);
        }

        app.refresh_passkeys(platform.fido());
        app.tick(frame_start);
        // Time alone can answer a request.
        if serve_security_key(platform.fido(), app) {
            nfc_ui.clear();
        }

        // Blanked while `Asleep`: skip render+flush entirely rather than
        // rendering into a framebuffer nothing will show. `app.dirty()`
        // deliberately stays untouched by this gate (not cleared, not
        // read via `render()`) — a sync-driven dirty flag survives
        // blanked frames so the next real wake renders it immediately.
        if app.dirty() && power_state == PowerState::Active {
            #[cfg(feature = "frame-timing")]
            let render_start = platform.clock().now();

            let region = app.flush_region();
            let framebuffer = app.render();

            #[cfg(feature = "frame-timing")]
            let render_end = platform.clock().now();

            // A flush failure (e.g. a real SPI write error on hardware) is
            // not something this loop can meaningfully recover from frame
            // to frame; per the presentation-surface ADR, device-specific
            // errors are absorbed at the surface adapter, not propagated
            // into the platform-free core. Still not panicking here (the
            // loop stays infallible) -- but no longer silently discarded
            // either: `FlushErrorTracker` makes a persistent failure
            // visible over serial (rate-limited) instead of looking like
            // an inexplicable frozen screen (bead ai-bitwarden-hw-key-mqk).
            let result = match region {
                Some(region) => platform.display().flush_region(framebuffer, region),
                None => platform.display().flush(framebuffer),
            };
            match result {
                Ok(()) => {
                    flush_errors.on_ok();
                    input_guard.flushed(platform.clock().now());
                }
                Err(error) => {
                    flush_errors.on_err(&error);
                    // A lost region would stay stale: send everything next.
                    // So would a new screen that input still waits for.
                    if region.is_some() || input_guard.awaits_flush() {
                        app.mark_dirty();
                    }
                }
            }

            #[cfg(feature = "frame-timing")]
            {
                let flush_end = platform.clock().now();
                frame_timing.record(
                    render_end.saturating_duration_since(render_start),
                    flush_end.saturating_duration_since(render_end),
                );
            }
        }

        let elapsed = platform.clock().now().saturating_duration_since(frame_start);
        if let Some(remaining) = frame_budget.checked_sub(elapsed) {
            std::thread::sleep(remaining);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fido::NoFido;

    /// `NoFido` is zero-sized, so leaking one per call allocates nothing.
    fn no_fido() -> &'static mut NoFido {
        Box::leak(Box::new(NoFido))
    }
    use crate::bluetooth::BluetoothSetting;
    use crate::power::IdlePowerSetting;
    use crate::input::NavIntent;
    use crate::platform::FrameBuffer565;
    use crate::vault_item::VaultItem;
    use std::cell::{Cell, RefCell};
    use std::convert::Infallible;
    use std::rc::Rc;
    use std::time::Instant;
    use uuid::Uuid;

    /// A `PowerControl` stub whose `on_external_power` is settable and
    /// whose `enter_deep_sleep` calls are counted, via shared `Rc` handles
    /// -- mirrors `RecordingKeyboard`'s "settable/inspectable after
    /// `platform` has been moved into `run`" shape. Used by every
    /// `Platform` test impl below (most just need *some* harmless
    /// `Power`; the deep-sleep policy tests further down are the ones that
    /// actually drive `external_power`/inspect `deep_sleep_call_count`).
    #[derive(Clone)]
    struct RecordingPower {
        external_power: Rc<Cell<bool>>,
        deep_sleep_calls: Rc<Cell<u32>>,
    }
    impl RecordingPower {
        fn new(external_power: bool) -> Self {
            Self { external_power: Rc::new(Cell::new(external_power)), deep_sleep_calls: Rc::new(Cell::new(0)) }
        }
        fn deep_sleep_call_count(&self) -> u32 {
            self.deep_sleep_calls.get()
        }
    }
    impl PowerControl for RecordingPower {
        fn on_external_power(&self) -> bool {
            self.external_power.get()
        }
        fn enter_deep_sleep(&mut self) {
            self.deep_sleep_calls.set(self.deep_sleep_calls.get() + 1);
        }
    }

    struct StubDisplay {
        flush_count: Rc<RefCell<u32>>,
    }
    impl DisplaySurface for StubDisplay {
        type Error = Infallible;
        fn flush(&mut self, _framebuffer: &FrameBuffer565) -> Result<(), Self::Error> {
            *self.flush_count.borrow_mut() += 1;
            Ok(())
        }
        fn set_power(&mut self, _power: crate::platform::DisplayPower) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    /// Error type for [`FailingStubDisplay`]. `Debug`-only (no
    /// `Display`/`std::error::Error` impl) -- deliberately the bare
    /// minimum `run`'s new trait bound requires, so this test doesn't
    /// accidentally prove more than the bound actually demands.
    #[derive(Debug)]
    struct StubFlushError;

    /// A `DisplaySurface` whose `flush` always fails -- for proving
    /// `run` tolerates a *persistently* failing display (bead
    /// ai-bitwarden-hw-key-mqk) without panicking, as opposed to
    /// `StubDisplay`'s always-succeeds `Infallible` case above.
    struct FailingStubDisplay;
    impl DisplaySurface for FailingStubDisplay {
        type Error = StubFlushError;
        fn flush(&mut self, _framebuffer: &FrameBuffer565) -> Result<(), Self::Error> {
            Err(StubFlushError)
        }
        // Mirrors `flush`'s always-fails behavior, per the bead's
        // instruction to keep this stub's `set_power` consistent with
        // its `flush` failure mode.
        fn set_power(&mut self, _power: crate::platform::DisplayPower) -> Result<(), Self::Error> {
            Err(StubFlushError)
        }
    }

    struct QueuedInput(Vec<Vec<NavIntent>>);
    impl InputSource for QueuedInput {
        fn poll(&mut self) -> Vec<NavIntent> {
            if self.0.is_empty() {
                Vec::new()
            } else {
                self.0.remove(0)
            }
        }
    }

    #[derive(Default)]
    struct StubStorage;
    impl crate::platform::Storage for StubStorage {
        type Error = Infallible;
        fn get(&self, _key: &str) -> Option<Vec<u8>> {
            None
        }
        fn set(&mut self, _key: &str, _value: Vec<u8>) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[derive(Default, Clone, Copy)]
    struct StubClock;
    impl Clock for StubClock {
        fn now(&self) -> Instant {
            Instant::now()
        }
    }

    /// A `KeyboardOutput` stub that records every `type_text` request it's
    /// handed (via a shared `Rc<RefCell<_>>` handle, so a test can inspect
    /// it after the platform has been moved into `run`) and always reports
    /// `HidLinkState::Connected`. `accept` controls what `type_text`
    /// itself returns — `true` for the "happy path" tests, `false` for the
    /// "an erroring sink must not panic the loop" test — independent of
    /// whether the request was recorded (a rejected enqueue is still
    /// recorded: `run` is expected to have *attempted* it either way).
    #[derive(Clone)]
    struct RecordingKeyboard {
        calls: Rc<RefCell<Vec<crate::platform::OutputRequest>>>,
        accept: bool,
        /// Every `set_bluetooth` call.
        radio: Rc<RefCell<Vec<bool>>>,
    }
    impl RecordingKeyboard {
        fn new(accept: bool) -> Self {
            Self { calls: Rc::new(RefCell::new(Vec::new())), accept, radio: Rc::default() }
        }
    }
    impl KeyboardOutput for RecordingKeyboard {
        fn type_text(&mut self, request: crate::platform::OutputRequest) -> bool {
            self.calls.borrow_mut().push(request);
            self.accept
        }
        fn set_bluetooth(&mut self, on: bool) -> bool {
            self.radio.borrow_mut().push(on);
            true
        }
        fn link_state(&self) -> crate::platform::HidLinkState {
            crate::platform::HidLinkState::Connected
        }
    }

    /// A `KeyboardOutput` stub whose `link_state` is *settable* from the
    /// test body (via a shared `Rc<Cell<_>>` handle), for
    /// `run_publishes_the_platforms_link_state_into_the_app_every_iteration`
    /// below (bead `ai-bitwarden-hw-key-gty.7`) — unlike `RecordingKeyboard`,
    /// which always reports a fixed `Connected` and is used by every other
    /// test in this module that doesn't care about link state.
    /// `type_text` is never exercised by that test, so it's a bare no-op
    /// stub (always accepts, never records) rather than duplicating
    /// `RecordingKeyboard`'s recording machinery.
    #[derive(Clone)]
    struct SettableLinkKeyboard(Rc<Cell<crate::platform::HidLinkState>>);
    impl KeyboardOutput for SettableLinkKeyboard {
        fn type_text(&mut self, _request: crate::platform::OutputRequest) -> bool {
            true
        }
        fn link_state(&self) -> crate::platform::HidLinkState {
            self.0.get()
        }
    }

    struct StubPlatform {
        display: StubDisplay,
        input: QueuedInput,
        clock: StubClock,
        storage: StubStorage,
        keyboard: RecordingKeyboard,
        power: RecordingPower,
    }
    impl Platform for StubPlatform {
        type Display = StubDisplay;
        type Input = QueuedInput;
        type Clock = StubClock;
        type Storage = StubStorage;
        type Keyboard = RecordingKeyboard;
        type Power = RecordingPower;
        type VaultStorage = StubStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
        // Bead ai-bitwarden-hw-key-46o.1: these stub platforms don't
        // exercise vault persistence, so `vault_storage` reuses the same
        // `StubStorage` field as `storage` rather than adding a second
        // field purely to satisfy the trait.
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
    }

    /// Mirrors `StubPlatform`, but with `FailingStubDisplay` in place of
    /// `StubDisplay` -- used only by the flush-error-tolerance test
    /// below, so `run`'s new `<P::Display as DisplaySurface>::Error:
    /// Debug` bound is exercised against a real (non-`Infallible`) error
    /// type, not just satisfied vacuously.
    struct FailingStubPlatform {
        display: FailingStubDisplay,
        input: QueuedInput,
        clock: StubClock,
        storage: StubStorage,
        keyboard: RecordingKeyboard,
        power: RecordingPower,
    }
    impl Platform for FailingStubPlatform {
        type Display = FailingStubDisplay;
        type Input = QueuedInput;
        type Clock = StubClock;
        type Storage = StubStorage;
        type Keyboard = RecordingKeyboard;
        type Power = RecordingPower;
        type VaultStorage = StubStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
    }

    struct EmptySyncSource;
    impl SyncSource for EmptySyncSource {
        fn clear(&mut self) {}

        type Error = Infallible;
        fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
            Ok(Vec::new())
        }
    }

    /// A `SyncSource` that always reports the same snapshot it was
    /// constructed with -- unlike `EmptySyncSource`, for idle/wake tests
    /// that need `App::step`'s per-iteration sync to be a genuine no-op
    /// (an always-empty sync would otherwise wipe out real seeded items on
    /// the very first iteration). Mirrors
    /// `emulator/tests/headless_http_drive.rs`'s identically-named/-purposed
    /// helper.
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

    /// A `SyncSource` that hands out one snapshot per `sync()` call from a
    /// scripted queue, then keeps repeating whatever snapshot was last in
    /// the queue once exhausted (never falling back to empty) -- so a
    /// longer-than-scripted run doesn't spuriously introduce an unrelated
    /// "vault emptied" dirty transition. Used by the "sync landing while
    /// asleep" test below to prove a sync-driven change alone never wakes
    /// the display.
    struct ScriptedSyncSource(std::collections::VecDeque<Vec<VaultItem>>);
    impl SyncSource for ScriptedSyncSource {
        fn clear(&mut self) {
            self.0.clear();
        }

        type Error = Infallible;
        fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
            let next = if self.0.len() > 1 { self.0.pop_front() } else { self.0.front().cloned() };
            Ok(next.unwrap_or_default())
        }
    }

    #[test]
    fn a_persistently_failing_flush_does_not_panic_and_the_loop_keeps_running() {
        // Bead ai-bitwarden-hw-key-mqk's actual failure mode: a display
        // that fails on EVERY frame, not just an occasional one (that's
        // what a DMA misconfiguration making every SPI transaction
        // invalid looks like). Every queued frame carries a `Next`
        // intent so `app.dirty()` is true and `flush` (which always
        // errors) is genuinely attempted on every single iteration, not
        // skipped by the dirty-gate.
        const ITERATIONS: usize = 10;
        let mut platform = FailingStubPlatform {
            display: FailingStubDisplay,
            input: QueuedInput(vec![vec![NavIntent::Next]; ITERATIONS]),
            clock: StubClock,
            storage: StubStorage,
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let items = vec![
            VaultItem { id: Uuid::new_v4(), name: "a".into(), username: "a".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
            VaultItem { id: Uuid::new_v4(), name: "b".into(), username: "b".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
        ];
        let mut app = App::new(320, 170, items);
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        // The absence of a panic across every one of these iterations
        // IS the assertion: `run` took the `Err` branch (not `Ok`)
        // `ITERATIONS` times in a row and kept going regardless, per the
        // presentation-surface ADR's "loop stays infallible" contract.
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= ITERATIONS
        });

        assert_eq!(iterations, ITERATIONS + 1, "should_continue is checked once more after the last real iteration");
    }

    #[test]
    fn run_stops_when_should_continue_returns_false() {
        let flush_count = Rc::new(RefCell::new(0));
        let mut platform = StubPlatform {
            display: StubDisplay { flush_count: Rc::clone(&flush_count) },
            input: QueuedInput(Vec::new()),
            clock: StubClock,
            storage: StubStorage,
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(10, 10, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 3
        });

        assert_eq!(iterations, 4, "should_continue is checked once more after the last real iteration");
        // Only the first iteration is dirty (fresh `App`); the rest have
        // nothing new to render.
        assert_eq!(*flush_count.borrow(), 1);
    }

    #[test]
    fn polled_intents_are_forwarded_to_the_app_and_trigger_a_flush() {
        let flush_count = Rc::new(RefCell::new(0));
        let mut platform = StubPlatform {
            display: StubDisplay { flush_count: Rc::clone(&flush_count) },
            input: QueuedInput(vec![vec![], vec![NavIntent::Next], vec![]]),
            clock: StubClock,
            storage: StubStorage,
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let items = vec![
            VaultItem { id: Uuid::new_v4(), name: "a".into(), username: "a".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
            VaultItem { id: Uuid::new_v4(), name: "b".into(), username: "b".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
        ];
        let mut app = App::new(320, 170, items);
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 3
        });

        // Frame 1: fresh app, dirty -> flush. Frame 2: `Next` intent ->
        // dirty -> flush. Frame 3: no new input -> not dirty -> no flush.
        assert_eq!(*flush_count.borrow(), 2);
    }

    // --- Idle/wake (bead ai-bitwarden-hw-key-dje.2) ---
    //
    // `StubClock` above returns real `Instant::now()`, which is useless for
    // deterministically crossing an idle timeout in a fast unit test --
    // hence `ControllableClock`, whose `now()` is scriptable from the test
    // body (typically from inside the `should_continue` closure, so the
    // clock advances exactly once per iteration, under the test's full
    // control). `RecordingDisplay` mirrors `StubDisplay` but records every
    // `set_power` call (and, like `StubDisplay`, every `flush`) so the
    // acceptance tests below can assert on the exact sequence of power
    // transitions `run` requested.

    /// A `Clock` whose `now()` is a plain `Rc<RefCell<Instant>>` the test
    /// advances explicitly with [`ControllableClock::advance`] -- unlike
    /// `StubClock`, time here only ever moves when the test says so.
    #[derive(Clone)]
    struct ControllableClock(Rc<RefCell<Instant>>);

    impl ControllableClock {
        fn new() -> Self {
            Self(Rc::new(RefCell::new(Instant::now())))
        }

        fn advance(&self, duration: Duration) {
            let mut now = self.0.borrow_mut();
            *now += duration;
        }
    }

    impl Clock for ControllableClock {
        fn now(&self) -> Instant {
            *self.0.borrow()
        }
    }

    /// A `DisplaySurface` that records every `set_power` call (in order)
    /// and counts `flush` calls, via shared handles so a test can inspect
    /// both after `platform` has been moved into `run`.
    #[derive(Default)]
    struct RecordingDisplay {
        power_calls: Rc<RefCell<Vec<crate::platform::DisplayPower>>>,
        flush_count: Rc<RefCell<u32>>,
    }

    impl DisplaySurface for RecordingDisplay {
        type Error = Infallible;
        fn flush(&mut self, _framebuffer: &FrameBuffer565) -> Result<(), Self::Error> {
            *self.flush_count.borrow_mut() += 1;
            Ok(())
        }
        fn set_power(&mut self, power: crate::platform::DisplayPower) -> Result<(), Self::Error> {
            self.power_calls.borrow_mut().push(power);
            Ok(())
        }
    }

    struct RecordingPlatform {
        display: RecordingDisplay,
        input: QueuedInput,
        clock: ControllableClock,
        storage: StubStorage,
        keyboard: RecordingKeyboard,
        power: RecordingPower,
    }
    impl Platform for RecordingPlatform {
        type Display = RecordingDisplay;
        type Input = QueuedInput;
        type Clock = ControllableClock;
        type Storage = StubStorage;
        type Keyboard = RecordingKeyboard;
        type Power = RecordingPower;
        type VaultStorage = StubStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
    }

    /// Everything [`recording_platform`] builds: the platform itself plus
    /// the shared handles a test needs to inspect it after it has been
    /// moved into `run` (`power_calls`, `flush_count`), and the
    /// `ControllableClock` handle used to advance time from the test's
    /// `should_continue` closure. A named struct rather than a tuple purely
    /// for readability at each call site (`setup.power_calls` reads better
    /// than a positional `.2`).
    struct RecordingSetup {
        platform: RecordingPlatform,
        clock: ControllableClock,
        power_calls: Rc<RefCell<Vec<crate::platform::DisplayPower>>>,
        flush_count: Rc<RefCell<u32>>,
        /// Every `OutputRequest` `run` has forwarded to `platform.keyboard()`
        /// so far, in order — the "drain forwards to the sink" proof the
        /// output-seam tests below need. `RecordingKeyboard::new(true)`
        /// (accept) is the default here; use [`recording_platform_with_keyboard`]
        /// for a test that needs a rejecting sink instead.
        keyboard_calls: Rc<RefCell<Vec<crate::platform::OutputRequest>>>,
        /// The `RecordingPower` handle sharing state with `platform.power`
        /// -- `RecordingPower::new(false)` (not on external power) by
        /// default here; unused by every test in this module except the
        /// deep-sleep policy tests further down, which don't go through
        /// this helper (they need a controllable link state too -- see
        /// `PowerTestPlatform`).
        #[allow(dead_code)]
        power: RecordingPower,
    }

    /// `inputs` is the exact per-iteration `NavIntent` script `QueuedInput`
    /// will hand back, one `Vec` per `poll()` call. Always wires an
    /// accepting (`accept: true`) `RecordingKeyboard` — see
    /// [`recording_platform_with_keyboard`] for control over that.
    fn recording_platform(inputs: Vec<Vec<NavIntent>>) -> RecordingSetup {
        recording_platform_with_keyboard(inputs, RecordingKeyboard::new(true))
    }

    /// Like [`recording_platform`], but with a caller-supplied
    /// `RecordingKeyboard` (e.g. `RecordingKeyboard::new(false)`, an
    /// always-rejecting sink) instead of always constructing an accepting
    /// one.
    fn recording_platform_with_keyboard(inputs: Vec<Vec<NavIntent>>, keyboard: RecordingKeyboard) -> RecordingSetup {
        let clock = ControllableClock::new();
        let power_calls = Rc::new(RefCell::new(Vec::new()));
        let flush_count = Rc::new(RefCell::new(0));
        let keyboard_calls = Rc::clone(&keyboard.calls);
        let power = RecordingPower::new(false);
        let platform = RecordingPlatform {
            display: RecordingDisplay { power_calls: Rc::clone(&power_calls), flush_count: Rc::clone(&flush_count) },
            input: QueuedInput(inputs),
            clock: clock.clone(),
            storage: StubStorage,
            keyboard,
            power: power.clone(),
        };
        RecordingSetup { platform, clock, power_calls, flush_count, keyboard_calls, power }
    }

    #[test]
    fn no_input_past_the_idle_timeout_blanks_the_display_exactly_once_and_stops_flushing() {
        let idle_timeout = Duration::from_secs(120);
        // Never any input at all -- every poll returns empty.
        let RecordingSetup { mut platform, clock, power_calls, flush_count, keyboard_calls: _, power: _ } = recording_platform(vec![Vec::new(); 3]);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), Some(idle_timeout), None, || {
            iterations += 1;
            // Jump the clock past the timeout right before the *second*
            // iteration's frame_start is read, so iteration 1 sees
            // elapsed == 0 (no sleep yet) and iteration 2 sees elapsed >=
            // idle_timeout (sleep triggers).
            if iterations == 2 {
                clock.advance(idle_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(*power_calls.borrow(), vec![crate::platform::DisplayPower::Off], "exactly one Off, never repeated once already asleep");
        // Only iteration 1's fresh-`App` render actually flushed;
        // iterations 2 and 3 are blanked (asleep) so their render+flush
        // gate never opens, whether or not anything would have been dirty.
        assert_eq!(*flush_count.borrow(), 1, "no flush happened once asleep");
    }

    #[test]
    fn waking_input_is_swallowed_but_the_next_input_reaches_the_app() {
        let idle_timeout = Duration::from_secs(120);
        let items = vec![
            VaultItem { id: Uuid::new_v4(), name: "a".into(), username: "a".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
            VaultItem { id: Uuid::new_v4(), name: "b".into(), username: "b".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() },
        ];

        // Iteration 1: no input (fresh render). Iteration 2: no input, but
        // the clock jumps past the timeout first -> Off. Iteration 3: a
        // `Next` intent arrives while Asleep -> should wake (On) and be
        // dropped, NOT reach `app.handle_input`.
        let RecordingSetup { mut platform, clock, power_calls, flush_count: _, keyboard_calls: _, power: _ } = recording_platform(vec![Vec::new(), Vec::new(), vec![NavIntent::Next]]);
        let mut app = App::new(320, 170, items.clone());
        // `EmptySyncSource` would be wrong here: `app.step` runs every
        // iteration regardless of idle/wake state, and an always-empty
        // sync would wipe `items` back out on the very first iteration
        // (a real "vault emptied" change), leaving nothing at row 0 to
        // assert on. `FixedSyncSource` reports the same unchanged
        // snapshot every call, so every render below is driven purely by
        // `NavIntent`s.
        let mut sync = FixedSyncSource(items);

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), Some(idle_timeout), None, || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(idle_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(*power_calls.borrow(), vec![crate::platform::DisplayPower::Off, crate::platform::DisplayPower::On], "the waking input must trigger exactly one On, after the earlier Off");

        // Row 0's selection-highlight pixel: still selected proves the
        // `Next` that woke the display was NOT forwarded to the
        // navigator -- if it had been, row 0 would no longer be selected
        // (mirrors `App`'s own
        // `handle_input_marks_dirty_and_moving_selection_changes_the_rendered_framebuffer`
        // test).
        let row0_still_selected = app.render().pixel(embedded_graphics::prelude::Point::new(250, 18));
        assert_eq!(
            row0_still_selected,
            crate::render::theme::palette::SURFACE_ELEVATED,
            "the wake-triggering intent must be dropped, not delivered to the app"
        );

        // A second `run` call (fresh Active/Asleep state, which is exactly
        // where the first call left off -- see the comment below) with one
        // more `Next` proves input delivery still works normally once
        // Active: this time the intent reaches `app.handle_input` and
        // moves the selection.
        //
        // `run`'s idle/wake state (`power_state`/`last_input`) is local to
        // each call, not persisted across separate `run` invocations --
        // that's fine here (and not a claim about cross-call persistence
        // in general): the first call already transitioned back to
        // `Active` on its last iteration before returning, so this second
        // call's fresh `Active` start matches reality exactly. This is
        // the same "call `run` more than once on the same `App`/`Platform`
        // to get an inspection point mid-scenario" technique
        // `emulator/tests/headless_http_drive.rs` already uses.
        let RecordingSetup { mut platform, clock: _, power_calls: power_calls2, flush_count: _, keyboard_calls: _, power: _ } = recording_platform(vec![vec![NavIntent::Next]]);
        // Reuse the same `App` (navigator/selection state carries over);
        // only the platform is fresh, matching call 1's already-awake
        // ending state. Shadows the outer `platform`/`clock` bindings from
        // call 1 (already consumed by that `run` call above) rather than
        // introducing `platform2`/`clock2` names.
        let mut iterations2 = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), Some(idle_timeout), None, || {
            iterations2 += 1;
            iterations2 <= 1
        });

        assert!(power_calls2.borrow().is_empty(), "already-Active state must not call set_power again just because a fresh `run` call started");
        let row0_after_second_next = app.render().pixel(embedded_graphics::prelude::Point::new(250, 18));
        assert_ne!(
            row0_after_second_next,
            crate::render::theme::palette::SURFACE_ELEVATED,
            "a Next while Active must reach the app and move the selection"
        );
    }

    #[test]
    fn a_sync_landing_while_asleep_does_not_wake_the_display_and_stays_blanked_but_dirty() {
        let idle_timeout = Duration::from_secs(120);

        // No input, ever -- only the sync source changes.
        let RecordingSetup { mut platform, clock, power_calls, flush_count, keyboard_calls: _, power: _ } = recording_platform(vec![Vec::new(); 4]);
        let mut app = App::new(320, 170, Vec::new());
        let item = VaultItem { id: Uuid::new_v4(), name: "a".into(), username: "a".into(), password: String::new(), uri: None, notes: None, passkeys: Vec::new() };
        // Iteration 1: unchanged (empty -> empty). Iteration 2: still
        // unchanged, but the clock jumps past the timeout first -> Off.
        // Iteration 3+: the vault gains an item -> `App::step` marks
        // dirty, but the display is already Asleep. Iteration 4 repeats
        // the same one-item snapshot (via `ScriptedSyncSource`'s
        // exhausted-script fallback) so nothing flips back to "emptied"
        // and reintroduces a second, unrelated dirty transition.
        let mut sync = ScriptedSyncSource(std::collections::VecDeque::from(vec![Vec::new(), Vec::new(), vec![item]]));

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), Some(idle_timeout), None, || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(idle_timeout + Duration::from_millis(1));
            }
            iterations <= 4
        });

        assert_eq!(*power_calls.borrow(), vec![crate::platform::DisplayPower::Off], "a sync change must never itself call set_power(On) -- only user input wakes");
        assert_eq!(*flush_count.borrow(), 1, "no flush happened once asleep, even though the sync change marked the app dirty");
        assert!(app.dirty(), "the sync-driven dirty flag must survive being blanked, so the next real wake renders it");
    }

    #[test]
    fn idle_timeout_none_never_sleeps_no_matter_how_much_time_passes() {
        // Ten iterations, each jumping the clock forward by a full
        // `DEFAULT_IDLE_TIMEOUT`-sized step (well past any timeout that
        // would matter) -- with `idle_timeout: None`, none of that may
        // ever result in a `set_power` call.
        let RecordingSetup { mut platform, clock, power_calls, flush_count: _, keyboard_calls: _, power: _ } = recording_platform(vec![Vec::new(); 10]);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            clock.advance(Duration::from_secs(120));
            iterations <= 10
        });

        assert!(power_calls.borrow().is_empty(), "idle_timeout: None must disable the screensaver entirely");
    }

    // --- Output seam (bead ai-bitwarden-hw-key-gty.1) ---
    //
    // Proves `run`'s drain-and-forward half of the M2 output seam: once
    // `App::handle_input` accumulates an `Action::Emit` (see `app.rs`'s
    // own tests for that half), `run` must drain it via `app.take_output()`
    // and hand it to `platform.keyboard().type_text()` -- and must NOT
    // panic or stop the loop when that sink rejects the request.

    /// Builds a single-widget `Screen` whose only row emits a
    /// `TypeText(body)` request when activated -- `App::
    /// push_screen_for_test`'s payload for these `run`-level tests, mirroring
    /// `app.rs`'s own `emit_screen` test helper (duplicated rather than
    /// shared: it's a few lines, and the two live in different modules with
    /// no existing shared test-support module to put it in).
    fn emit_screen(body: &str) -> crate::render::Screen {
        let body = body.to_string();
        let list = crate::render::list::VerticalList::new(vec![crate::render::list::ListItem::new("type")])
            .on_activate(move |_item| crate::render::Action::Emit(crate::platform::OutputRequest { body: crate::platform::OutputRequestBody::TypeText(body.clone()) }));
        crate::render::Screen::new("emit", vec![Box::new(list)])
    }

    #[test]
    fn active_input_that_emits_output_is_forwarded_to_platform_keyboard() {
        let RecordingSetup { mut platform, clock: _, power_calls: _, flush_count: _, keyboard_calls, power: _ } =
            recording_platform(vec![vec![NavIntent::Activate]]);
        let mut app = App::new(320, 170, Vec::new());
        app.push_screen_for_test(emit_screen("hunter2"));
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 1
        });

        let recorded = keyboard_calls.borrow();
        assert_eq!(recorded.len(), 1, "the Activate that triggered Action::Emit must reach platform.keyboard().type_text() exactly once");
        assert_eq!(
            recorded[0],
            crate::platform::OutputRequest { body: crate::platform::OutputRequestBody::TypeText("hunter2".to_string()) }
        );
    }

    #[test]
    fn an_erroring_keyboard_sink_does_not_panic_and_the_loop_keeps_running() {
        // Mirrors `a_persistently_failing_flush_does_not_panic_and_the_loop_
        // keeps_running` above, for the keyboard capability instead of the
        // display one: `RecordingKeyboard::new(false)` rejects every
        // `type_text` call (returns `false`), which `run` must absorb via
        // `FlushErrorTracker` (see `KeyboardEnqueueFailed`) exactly like a
        // `DisplaySurface::flush` failure -- never propagating into a panic
        // or stopping the loop.
        const ITERATIONS: usize = 5;
        let RecordingSetup { mut platform, clock: _, power_calls: _, flush_count: _, keyboard_calls, power: _ } =
            recording_platform_with_keyboard(vec![vec![NavIntent::Activate]; ITERATIONS], RecordingKeyboard::new(false));
        let mut app = App::new(320, 170, Vec::new());
        app.push_screen_for_test(emit_screen("hunter2"));
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        // The absence of a panic across every one of these iterations IS
        // part of the assertion, mirroring the display-flush-failure test's
        // own framing.
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= ITERATIONS
        });

        assert_eq!(iterations, ITERATIONS + 1, "should_continue is checked once more after the last real iteration");
        assert_eq!(
            keyboard_calls.borrow().len(),
            ITERATIONS,
            "every Activate must still attempt an enqueue even though every one was rejected"
        );
    }

    // --- Link state seam (bead ai-bitwarden-hw-key-gty.7) ---

    /// Mirrors `StubPlatform`, but with a settable [`SettableLinkKeyboard`]
    /// in place of the always-`Connected` `RecordingKeyboard` — used only
    /// by the link-state-plumbing test below.
    struct LinkStatePlatform {
        display: StubDisplay,
        input: QueuedInput,
        clock: StubClock,
        storage: StubStorage,
        keyboard: SettableLinkKeyboard,
        power: RecordingPower,
    }
    impl Platform for LinkStatePlatform {
        type Display = StubDisplay;
        type Input = QueuedInput;
        type Clock = StubClock;
        type Storage = StubStorage;
        type Keyboard = SettableLinkKeyboard;
        type Power = RecordingPower;
        type VaultStorage = StubStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
    }

    #[test]
    fn run_publishes_the_platforms_link_state_into_the_app_every_iteration() {
        // The plumbing half of bead `ai-bitwarden-hw-key-gty.7`'s BLE
        // chrome-glyph/Type-row-gating seam: `run` must copy whatever
        // `Platform::keyboard().link_state()` currently reports into `App`
        // (via `App::set_link_state`) every iteration. The rendering half
        // (glyph color/presence) is proven separately in
        // `render::screen`'s tests; the gating half in
        // `credential_detail_view`'s `link_state_gating_tests` -- both
        // drive the shared `Rc<Cell<HidLinkState>>` directly rather than
        // through a real `Platform`, since that plumbing is what *this*
        // test exists to cover on its own.
        let link_state = Rc::new(Cell::new(crate::platform::HidLinkState::Unavailable));
        let mut platform = LinkStatePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![Vec::new(), Vec::new()]),
            clock: StubClock,
            storage: StubStorage,
            keyboard: SettableLinkKeyboard(Rc::clone(&link_state)),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, Vec::new());
        assert_eq!(
            app.link_state(),
            crate::platform::HidLinkState::Unavailable,
            "App::new defaults to Unavailable before run has ever called set_link_state"
        );
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 1
        });
        assert_eq!(
            app.link_state(),
            crate::platform::HidLinkState::Unavailable,
            "still Unavailable: the stub hasn't reported anything else yet"
        );

        link_state.set(crate::platform::HidLinkState::Connected);
        let mut iterations2 = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations2 += 1;
            iterations2 <= 1
        });
        assert_eq!(
            app.link_state(),
            crate::platform::HidLinkState::Connected,
            "run must copy the platform's newly reported link state into App on the very next iteration"
        );
    }

    // --- Deep sleep (epic ai-bitwarden-hw-key-194) ---
    //
    // None of the existing test `Platform` structs above combine a
    // controllable clock (needed to deterministically cross `Tb`, which is
    // minutes-scale -- a real test can't just sleep that long) with a
    // controllable link state (needed to prove the Connected/Pairing veto)
    // and an inspectable `PowerControl` -- `PowerTestPlatform` below is
    // purpose-built for exactly that combination.

    struct PowerTestPlatform {
        display: StubDisplay,
        input: QueuedInput,
        clock: ControllableClock,
        storage: StubStorage,
        keyboard: SettableLinkKeyboard,
        power: RecordingPower,
    }
    impl Platform for PowerTestPlatform {
        type Display = StubDisplay;
        type Input = QueuedInput;
        type Clock = ControllableClock;
        type Storage = StubStorage;
        type Keyboard = SettableLinkKeyboard;
        type Power = RecordingPower;
        type VaultStorage = StubStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
    }

    /// Builds a [`PowerTestPlatform`] that polls `iterations` empty
    /// `NavIntent` vecs (these tests only ever exercise the no-input idle
    /// path -- input arriving would reset `last_input` and defeat the
    /// point), starting at `link_state` with `external_power` as given.
    /// Returns the platform plus the `ControllableClock`/`RecordingPower`
    /// handles a test needs to jump time and inspect `enter_deep_sleep`
    /// calls after `platform` has been moved into `run`.
    fn power_test_platform(iterations: usize, link_state: HidLinkState, external_power: bool) -> (PowerTestPlatform, ControllableClock, RecordingPower) {
        let clock = ControllableClock::new();
        let power = RecordingPower::new(external_power);
        let platform = PowerTestPlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![Vec::new(); iterations]),
            clock: clock.clone(),
            storage: StubStorage,
            keyboard: SettableLinkKeyboard(Rc::new(Cell::new(link_state))),
            power: power.clone(),
        };
        (platform, clock, power)
    }

    #[test]
    fn deep_sleep_fires_once_idle_past_tb_while_disconnected_and_off_external_power() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Disconnected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 1, "eligible on every condition -- must fire, and exactly once");
    }

    /// What the link reads with the "Bluetooth" setting off.
    #[test]
    fn deep_sleep_is_not_vetoed_by_an_unavailable_link() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Unavailable, false);
        let mut app = App::new(320, 170, Vec::new());

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut EmptySyncSource, Duration::ZERO, None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 1);
    }

    #[test]
    fn deep_sleep_never_fires_while_the_link_is_connected() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Connected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 0, "an active BLE HID connection must veto deep sleep even though idle time alone is eligible");
    }

    #[test]
    fn deep_sleep_never_fires_while_pairing_is_in_progress() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Pairing, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 0, "an in-progress pairing must veto deep sleep exactly like an established connection");
    }

    #[test]
    fn deep_sleep_never_fires_while_on_external_power() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Disconnected, true);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 0, "external (e.g. USB) power must veto deep sleep even though idle time and link state are both eligible");
    }

    #[test]
    fn deep_sleep_never_fires_before_idle_time_reaches_tb() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(3, HidLinkState::Disconnected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            // Advance well past `Ta` but deliberately short of `Tb`.
            if iterations == 2 {
                clock.advance(deep_sleep_timeout - Duration::from_secs(1));
            }
            iterations <= 3
        });

        assert_eq!(power.deep_sleep_call_count(), 0, "idle time short of Tb must never trigger deep sleep");
    }

    #[test]
    fn deep_sleep_never_fires_when_the_deep_sleep_timeout_is_none() {
        // The `IdlePowerSetting`-disabled path: `None` must disable the
        // tier entirely, mirroring `idle_timeout_none_never_sleeps_no_
        // matter_how_much_time_passes` above for the screensaver tier.
        let (mut platform, clock, power) = power_test_platform(5, HidLinkState::Disconnected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            clock.advance(Duration::from_secs(3600));
            iterations <= 5
        });

        assert_eq!(power.deep_sleep_call_count(), 0, "deep_sleep_timeout: None must disable the tier entirely, no matter how much idle time passes");
    }

    #[test]
    fn deep_sleep_fires_at_most_once_even_if_eligibility_persists_across_many_more_iterations() {
        let deep_sleep_timeout = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(20, HidLinkState::Disconnected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(deep_sleep_timeout), || {
            iterations += 1;
            if iterations == 2 {
                clock.advance(deep_sleep_timeout + Duration::from_millis(1));
            }
            iterations <= 20
        });

        assert_eq!(
            power.deep_sleep_call_count(),
            1,
            "a no-op host stub keeps returning from enter_deep_sleep, unlike real hardware -- run must still guard against firing on every later iteration"
        );
    }

    #[test]
    fn a_refused_deep_sleep_counts_as_input() {
        let tb = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(20, HidLinkState::Disconnected, false);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut calls = Vec::new();
        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(tb), || {
            iterations += 1;
            calls.push(power.deep_sleep_call_count());
            match iterations {
                2 => clock.advance(tb),
                3 => clock.advance(tb - Duration::from_secs(1)),
                4 => clock.advance(Duration::from_secs(1)),
                _ => {}
            }
            iterations <= 4
        });

        // Seen before each iteration: the calls made by the ones before it.
        assert_eq!(calls, [0, 0, 1, 1, 2]);
    }

    /// Stays vetoed well past `Tb`, then clears the veto: sleep comes 60 s
    /// later, not at once.
    fn deep_sleep_after_a_veto_clears(link: HidLinkState, external_power: bool) {
        let tb = Duration::from_secs(600);
        let (mut platform, clock, power) = power_test_platform(20, link, external_power);
        let link_state = platform.keyboard.0.clone();
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut calls = Vec::new();
        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, Some(tb), || {
            iterations += 1;
            calls.push(power.deep_sleep_call_count());
            match iterations {
                2 => clock.advance(tb * 2),
                3 => {
                    link_state.set(HidLinkState::Disconnected);
                    power.external_power.set(false);
                    clock.advance(DEEP_SLEEP_GRACE - Duration::from_secs(1));
                }
                4 => clock.advance(Duration::from_secs(1)),
                _ => {}
            }
            iterations <= 4
        });

        assert_eq!(calls, [0, 0, 0, 0, 1]);
    }

    #[test]
    fn deep_sleep_waits_after_external_power_goes() {
        deep_sleep_after_a_veto_clears(HidLinkState::Disconnected, true);
    }

    #[test]
    fn deep_sleep_waits_after_the_ble_link_goes() {
        deep_sleep_after_a_veto_clears(HidLinkState::Connected, false);
    }

    // Bead ai-bitwarden-hw-key-dh9: `run`'s vault-persistence hook (see
    // this function's own "# Vault persistence" doc section). These
    // tests use a dedicated `RecordingStorage` (a real, inspectable
    // in-memory map, unlike `StubStorage`'s discard-everything `get`)
    // rather than `recording_platform`'s `RecordingSetup` -- that helper
    // hardcodes `StubStorage`, and every *other* test in this module
    // relies on it being a total no-op, so a shared, storage-aware
    // variant isn't worth introducing just for these two tests.

    /// A `Storage` double that actually stores what it's given (a real
    /// `HashMap`, `Rc<RefCell<_>>`-shared so a test can inspect it after
    /// `platform` has been moved into `run`) and counts `set` calls --
    /// proves both *that* a save happened and *how many times*.
    #[derive(Clone, Default)]
    struct RecordingStorage {
        entries: Rc<RefCell<std::collections::HashMap<String, Vec<u8>>>>,
        set_calls: Rc<Cell<u32>>,
    }
    impl crate::platform::Storage for RecordingStorage {
        type Error = Infallible;
        fn get(&self, key: &str) -> Option<Vec<u8>> {
            self.entries.borrow().get(key).cloned()
        }
        fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
            self.set_calls.set(self.set_calls.get() + 1);
            self.entries.borrow_mut().insert(key.to_string(), value);
            Ok(())
        }
    }

    /// Mirrors `StubPlatform`, but with `RecordingStorage` in place of
    /// `StubStorage` -- the one field these persistence tests actually
    /// need to inspect; every other capability is the same harmless stub
    /// every other test in this module already uses.
    ///
    /// Bead `ai-bitwarden-hw-key-46o.1`: `run`'s vault-persistence hook now
    /// calls `Platform::vault_storage()`, not `Platform::storage()` -- both
    /// accessors below return the SAME `storage` field (mirroring
    /// `BoardPlatform`'s temporary "one backing store, two capabilities"
    /// shape, since these tests only need one inspectable store, not two
    /// genuinely distinct ones), so `run_persists_the_vault_to_storage_...`
    /// and `run_never_writes_to_storage_...` below keep working unchanged.
    struct RecordingStoragePlatform {
        display: StubDisplay,
        input: QueuedInput,
        clock: StubClock,
        storage: RecordingStorage,
        keyboard: RecordingKeyboard,
        power: RecordingPower,
    }
    impl Platform for RecordingStoragePlatform {
        type Display = StubDisplay;
        type Input = QueuedInput;
        type Clock = StubClock;
        type Storage = RecordingStorage;
        type Keyboard = RecordingKeyboard;
        type Power = RecordingPower;
        type VaultStorage = RecordingStorage;
        type Fido = NoFido;

        fn display(&mut self) -> &mut Self::Display {
            &mut self.display
        }
        fn input(&mut self) -> &mut Self::Input {
            &mut self.input
        }
        fn clock(&self) -> &Self::Clock {
            &self.clock
        }
        fn keyboard(&mut self) -> &mut Self::Keyboard {
            &mut self.keyboard
        }
        fn storage(&mut self) -> &mut Self::Storage {
            &mut self.storage
        }
        fn vault_storage(&mut self) -> &mut Self::VaultStorage {
            &mut self.storage
        }
        fn fido(&mut self) -> &mut Self::Fido {
            no_fido()
        }
        fn power(&mut self) -> &mut Self::Power {
            &mut self.power
        }
    }

    #[test]
    fn run_persists_the_vault_to_storage_when_the_synced_item_set_changes() {
        let storage = RecordingStorage::default();
        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![Vec::new(); 2]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, Vec::new());
        let item = VaultItem { id: Uuid::new_v4(), name: "GitHub".into(), username: "octocat".into(), password: "s3cr3t".into(), uri: None, notes: None, passkeys: Vec::new() };
        // Iteration 1: still empty (matches `App::new`'s initial empty
        // store) -- no items change. Iteration 2: a real item lands.
        let mut sync = ScriptedSyncSource(std::collections::VecDeque::from(vec![Vec::new(), vec![item.clone()]]));

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 2
        });

        assert_eq!(storage.set_calls.get(), 1, "exactly one save, for the one iteration that actually changed the item set");
        let persisted = crate::vault_persistence::load(&storage);
        assert_eq!(persisted, vec![item], "the persisted blob must decode back to exactly the newly-synced items");
    }

    #[test]
    fn run_never_writes_to_storage_when_the_synced_item_set_never_changes() {
        let storage = RecordingStorage::default();
        let item = VaultItem { id: Uuid::new_v4(), name: "GitHub".into(), username: "octocat".into(), password: "s3cr3t".into(), uri: None, notes: None, passkeys: Vec::new() };
        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![Vec::new(); 5]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        // Seeded with the SAME item `FixedSyncSource` reports every
        // iteration -- `sync()` is polled every frame per its own doc
        // comment, so an unchanging vault must never repeatedly hit
        // storage (flash wear on real NVS).
        let mut app = App::new(320, 170, vec![item.clone()]);
        let mut sync = FixedSyncSource(vec![item]);

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 5
        });

        assert_eq!(storage.set_calls.get(), 0, "an unchanged vault, synced every frame, must never be re-persisted");
    }

    // --- Settings screen: live idle-power gating + persistence, and
    // clear-all-items (bead ai-bitwarden-hw-key-gty.15) ---
    //
    // These drive REAL navigation (Home -> Settings -> toggle / -> Clear
    // all items -> confirm) through `run` via queued `NavIntent`s, the
    // same "prove it through the real `App`, not a test-only seam" style
    // `app.rs`'s own Home/Settings tests use — `run` is what's actually
    // responsible for reading the live setting, persisting it, and
    // performing the requested clear, so these tests exercise it
    // end-to-end rather than just `App`'s half of the seam.

    #[test]
    fn run_live_reads_the_idle_power_setting_and_disables_the_screensaver_the_moment_its_toggled_off() {
        let idle_timeout = Duration::from_secs(120);
        let RecordingSetup { mut platform, clock, power_calls, flush_count: _, keyboard_calls: _, power: _ } = recording_platform(vec![
            vec![NavIntent::Next; 3],                // Home -> Settings
            vec![NavIntent::Activate],              // push Settings (Screen sleep default-focused)
            vec![NavIntent::Activate],              // toggle Screen sleep OFF
            Vec::new(),
            Vec::new(),
        ]);
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), Some(idle_timeout), None, || {
            iterations += 1;
            // Cross `idle_timeout` right as the toggle-off iteration ends,
            // so the very next (empty-input) iteration would blank the
            // display IF the (fixed, `Some(idle_timeout)`) parameter this
            // function was called with were still in effect.
            if iterations == 4 {
                clock.advance(idle_timeout + Duration::from_millis(1));
            }
            iterations <= 5
        });

        assert!(!app.idle_power().enabled, "the toggle must have flipped the live setting");
        assert!(
            power_calls.borrow().is_empty(),
            "disabling the setting must live-disable the screensaver immediately -- no set_power(Off) despite crossing idle_timeout on a fixed param this function was called with"
        );
    }

    #[test]
    fn run_persists_the_idle_power_setting_to_storage_when_the_settings_toggle_changes_it() {
        let storage = RecordingStorage::default();
        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![
                vec![NavIntent::Next; 3],                // Home -> Settings
                vec![NavIntent::Activate],              // push Settings
                vec![NavIntent::Activate],              // toggle Screen sleep (row 0, default-focused)
            ]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, Vec::new());
        assert!(app.idle_power().enabled, "a fresh app defaults to the screensaver enabled");
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 3
        });

        assert!(!app.idle_power().enabled, "the toggle must have flipped the live setting");
        assert_eq!(storage.set_calls.get(), 1, "exactly one save, for the one iteration that actually toggled the setting");
        let persisted = IdlePowerSetting::load(&storage);
        assert_eq!(persisted, IdlePowerSetting { enabled: false }, "the persisted setting must reflect the toggle");
    }

    #[test]
    fn run_applies_the_bluetooth_setting_at_start_and_saves_and_applies_each_toggle() {
        let storage = RecordingStorage::default();
        let keyboard = RecordingKeyboard::new(true);
        let radio = Rc::clone(&keyboard.radio);
        let mut input = vec![
            vec![NavIntent::Next; 3],   // Home -> Settings
            vec![NavIntent::Activate], // push Settings
            vec![NavIntent::Next; 4],   // -> Bluetooth
        ];
        input.push(vec![NavIntent::Activate]); // off
        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(input),
            clock: StubClock,
            storage: storage.clone(),
            keyboard,
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, Vec::new());
        let mut iterations = 0;
        run(&mut platform, &mut app, &mut EmptySyncSource, Duration::ZERO, None, None, || {
            iterations += 1;
            iterations <= 5
        });

        assert_eq!(*radio.borrow(), [true, false]);
        assert!(!app.bluetooth().enabled);
        assert_eq!(BluetoothSetting::load(&storage), BluetoothSetting { enabled: false });
    }

    #[test]
    fn run_never_writes_the_idle_power_setting_when_it_never_changes() {
        let storage = RecordingStorage::default();
        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![Vec::new(); 5]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, Vec::new());
        let mut sync = EmptySyncSource;

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 5
        });

        assert_eq!(storage.set_calls.get(), 0, "no toggle ever happened, so the setting must never be re-persisted");
    }

    #[test]
    fn run_clears_the_in_ram_store_and_the_persisted_vault_when_the_settings_confirm_requests_it() {
        let mut storage = RecordingStorage::default();
        let item = VaultItem { id: Uuid::new_v4(), name: "GitHub".into(), username: "octocat".into(), password: "s3cr3t".into(), uri: None, notes: None, passkeys: Vec::new() };
        // Seeded as if a previous boot had already persisted it -- proves
        // `run` actually REMOVES the key (via `App::clear_vault` ->
        // `vault_persistence::clear_all`), not just leaves the in-RAM
        // store out of sync with a still-present blob.
        vault_persistence::save(&mut storage, std::slice::from_ref(&item)).unwrap();

        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![
                vec![NavIntent::Next; 3],                // Home -> Settings
                vec![NavIntent::Activate],              // push Settings
                vec![NavIntent::Next],                  // Screen sleep -> Clear all items
                vec![NavIntent::Activate],              // push confirm (Cancel default-focused)
                vec![NavIntent::Next],                  // Cancel -> Clear everything
                vec![NavIntent::Activate],              // confirm -> request clear + push Cleared
            ]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, vec![item.clone()]);
        let mut sync = FixedSyncSource(vec![item]);

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            // Well past the confirm: the source must not replay the vault.
            iterations <= 20
        });

        assert_eq!(app.vault_items().len(), 0, "the in-RAM store must be emptied");
        assert!(vault_persistence::load(&storage).is_empty(), "the persisted vault blob must be gone, not just logically empty");
        assert_eq!(app.navigator_depth(), 4, "confirming should have pushed the Cleared message screen (Home -> Settings -> Confirm -> Cleared)");
    }

    #[test]
    fn run_does_not_clear_the_vault_when_the_settings_confirm_is_cancelled() {
        let mut storage = RecordingStorage::default();
        let item = VaultItem { id: Uuid::new_v4(), name: "GitHub".into(), username: "octocat".into(), password: "s3cr3t".into(), uri: None, notes: None, passkeys: Vec::new() };
        vault_persistence::save(&mut storage, std::slice::from_ref(&item)).unwrap();

        let mut platform = RecordingStoragePlatform {
            display: StubDisplay { flush_count: Rc::new(RefCell::new(0)) },
            input: QueuedInput(vec![
                vec![NavIntent::Next; 3],                // Home -> Settings
                vec![NavIntent::Activate],              // push Settings
                vec![NavIntent::Next],                  // Screen sleep -> Clear all items
                vec![NavIntent::Activate],              // push confirm (Cancel default-focused)
                vec![NavIntent::Activate],              // Cancel -> pop back to Settings
            ]),
            clock: StubClock,
            storage: storage.clone(),
            keyboard: RecordingKeyboard::new(true),
            power: RecordingPower::new(false),
        };
        let mut app = App::new(320, 170, vec![item.clone()]);
        let mut sync = FixedSyncSource(vec![item]);

        let mut iterations = 0;
        run(&mut platform, &mut app, &mut sync, Duration::from_millis(0), None, None, || {
            iterations += 1;
            iterations <= 5
        });

        assert_eq!(app.vault_items().len(), 1, "Cancel must never clear the vault");
        assert_eq!(vault_persistence::load(&storage).len(), 1, "Cancel must never touch the persisted vault blob");
        assert_eq!(app.navigator_depth(), 2, "Cancel must return to Settings");
    }
}
