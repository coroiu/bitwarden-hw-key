//! `App`: the platform-free application state the unified main loop
//! ([`crate::run::run`]) drives every frame.
//!
//! M1 replaces the M0 "empty-but-real" shortcut (rebuild the whole
//! [`Navigator`] on every sync) with a shared, App-owned [`VaultStore`]:
//! the [`Navigator`] is built exactly once, in [`App::new`], over a
//! store-backed root screen that reads the store *live* at render time.
//! [`App::step`] only ever writes into the store — it never touches the
//! `Navigator` — so a landing sync can never destroy a pushed screen (once
//! one exists; see the ADR referenced below) or pop the user out mid-read.
//!
//! See:
//! `.planning/decisions/2026-08-12-m1-vault-store-data-ownership.md`.
//!
//! As of bead `ai-bitwarden-hw-key-mwg`, that root screen is [`home_screen`]
//! (a [`HomeMenu`]), not the vault list directly — see
//! `.planning/decisions/2026-08-18-home-menu-information-architecture.md`.
//! The vault list ([`credential_list_screen`]) now nests one level under
//! Home (stack depth 1 -> 2 -> 3 for Home -> Vault -> credential detail),
//! with Pair device as a sibling stub row still pushing a
//! [`placeholder_screen`]. Long-press Back on the Home root is a
//! documented no-op (`Navigator::pop` already refuses to pop the root
//! screen — no new behavior was needed here, just a new root).
//!
//! Settings (bead `ai-bitwarden-hw-key-gty.15`) is no longer a stub: its
//! row pushes the real [`settings_screen`] — a "Screen sleep" toggle
//! (`IdlePowerSetting`, live via [`App::idle_power`]/
//! [`App::set_idle_power`]/[`App::take_settings_dirty`]) and a "Clear all
//! items" destructive action, pushing [`confirm_clear_screen`] ->
//! [`cleared_message_screen`] (routed through [`App::
//! take_vault_clear_requested`]/[`App::clear_vault`] — see those
//! functions' doc comments for the full seam `crate::run::run` completes).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use embedded_graphics::geometry::OriginDimensions;
use embedded_graphics::primitives::Rectangle;

use crate::credential_detail_view::CredentialDetailView;
use crate::credential_list_view::CredentialListView;
use crate::fido::{FidoError, FidoLink, FidoStatus, PendingPrompt, PinRequest, PromptAnswer};
use crate::home_menu::HomeMenu;
use crate::input::NavIntent;
use crate::passkeys_view::{passkey_list_screen, Passkeys};
use crate::platform::{HidLinkState, KeyboardIndicator, OutputRequest, Storage};
use crate::power::IdlePowerSetting;
use crate::render::theme::palette;
use crate::render::screen::union;
use crate::render::{Action, ConfirmView, FrameBuffer565, MenuItem, MessageView, Navigator, Redraw, Screen};
use crate::security_view::security_screen;
use crate::bluetooth::BluetoothSetting;
use crate::settings_view::{BluetoothState, SettingsView};
use crate::battery::{BatteryMonitor, BatteryReading};
use crate::battery_view::BatteryView;
use crate::sync_source::SyncSource;
use crate::vault_item::VaultItem;
use crate::vault_store::{SyncStatus, VaultStore};

/// The state [`App`] shares with the Settings screen and what hangs off it.
#[derive(Clone)]
struct SettingsHandles {
    store: Rc<RefCell<VaultStore>>,
    idle_power: Rc<Cell<IdlePowerSetting>>,
    settings_dirty: Rc<Cell<bool>>,
    vault_clear_requested: Rc<Cell<bool>>,
    passkeys: Rc<RefCell<Passkeys>>,
    button_held: Rc<Cell<Option<bool>>>,
    battery: Rc<Cell<BatteryMonitor>>,
    bluetooth: Rc<Cell<BluetoothState>>,
    bluetooth_dirty: Rc<Cell<bool>>,
}

/// Builds the app root screen: a [`HomeMenu`] with four fixed rows — Vault
/// (item 0, default focus), Passkeys (1), Pair device (2), Settings (3) —
/// wired via [`HomeMenu::on_activate_index`] (bead `ai-bitwarden-hw-key-mwg`,
/// the Home/main-menu IA). Pair device is a real stub *screen*
/// ([`placeholder_screen`]), not a disabled row.
///
/// Vault being item 0 with `HomeMenu`'s default `selected = 0` is what
/// gives "Vault is one press away" (per the ADR's rationale) without
/// auto-entering it on boot.
fn home_screen(link_state: Rc<Cell<KeyboardIndicator>>, handles: SettingsHandles) -> Screen {
    let store = Rc::clone(&handles.store);
    let passkeys = Rc::clone(&handles.passkeys);
    let store_for_activate = Rc::clone(&store);
    let passkeys_for_activate = Rc::clone(&passkeys);
    let menu = HomeMenu::new(store, passkeys, move |index| match index {
        0 => {
            let store = Rc::clone(&store_for_activate);
            let link_state = Rc::clone(&link_state);
            Action::PushView(Box::new(move || credential_list_screen(store, link_state)))
        }
        1 => {
            let passkeys = Rc::clone(&passkeys_for_activate);
            Action::PushView(Box::new(move || passkey_list_screen(passkeys)))
        }
        2 => Action::PushView(Box::new(|| placeholder_screen("Pair device", "BLE pairing is coming soon"))),
        3 => {
            let handles = handles.clone();
            Action::PushView(Box::new(move || settings_screen(handles)))
        }
        // Unreachable in practice: `HomeMenu` always clamps `selected`
        // to its fixed 4-row range (see its `on_intent`/`move_selection`
        // clamp), so this callback is never invoked with an out-of-range
        // index. `Action::None` (rather than a `panic!`/`unreachable!`) is
        // the same defensive choice `Navigator`/`Screen` make elsewhere
        // for "this shouldn't happen, but if it somehow does, do nothing"
        // rather than crash the render loop over a menu-row mismatch.
        _ => Action::None,
    });
    Screen::new("Home", vec![Box::new(menu)]).with_hint("Press: select - Extra button: NFC mode")
}

/// Builds the Settings screen (bead `ai-bitwarden-hw-key-gty.15`, Uma's
/// design): a [`SettingsView`] with six fixed rows — "Screen sleep" (index
/// 0, a live toggle), "Clear all items" (index 1, a destructive action
/// pushing [`confirm_clear_screen`]) and "Security key" (index 2, see
/// `crate::security_view`), "PIN cache" (index 3, handled by the view itself)
/// "Bluetooth" (index 4, a toggle) and "Battery" (index 5, see
/// [`BatteryView`]).
/// Reached from [`home_screen`]'s
/// Settings row, replacing the old stub [`placeholder_screen`].
fn settings_screen(handles: SettingsHandles) -> Screen {
    let SettingsHandles { store, idle_power, settings_dirty, vault_clear_requested, passkeys, button_held, battery, bluetooth, bluetooth_dirty } = handles;
    let bluetooth_for_view = Rc::clone(&bluetooth);
    let battery_for_view = Rc::clone(&battery);
    let idle_power_for_view = Rc::clone(&idle_power);
    let settings = SettingsView::new(idle_power_for_view, move |index| match index {
        0 => {
            // "Screen sleep": flip the shared `idle_power` cell in place
            // and flag the change for `crate::run::run` to persist (via
            // `App::take_settings_dirty`) and re-derive its live
            // idle/deep-sleep gating from (via `App::idle_power`) — see
            // that module's doc comment for the full seam. Reversible and
            // non-destructive, so this returns `Action::None`: no confirm
            // step, no navigation, per Uma's design.
            let mut setting = idle_power.get();
            setting.enabled = !setting.enabled;
            idle_power.set(setting);
            settings_dirty.set(true);
            Action::None
        }
        1 => {
            let store = Rc::clone(&store);
            let vault_clear_requested = Rc::clone(&vault_clear_requested);
            Action::PushView(Box::new(move || confirm_clear_screen(store, vault_clear_requested)))
        }
        2 => {
            let passkeys = Rc::clone(&passkeys);
            let button_held = Rc::clone(&button_held);
            Action::PushView(Box::new(move || security_screen(&passkeys, button_held)))
        }
        // Row 3, "PIN cache", is the widget's own: it needs the security key.
        // "Bluetooth": `crate::run::run` persists it and switches the radio.
        4 => {
            let mut state = bluetooth.get();
            state.setting.enabled = !state.setting.enabled;
            state.needs_restart = false;
            bluetooth.set(state);
            bluetooth_dirty.set(true);
            Action::None
        }
        5 => {
            let battery = Rc::clone(&battery);
            Action::PushView(Box::new(move || {
                Screen::new("Battery", vec![Box::new(BatteryView::new(battery))]).with_hint("Hold: back")
            }))
        }
        // Unreachable in practice: `SettingsView` always has exactly six
        // fixed rows -- see `home_screen`'s identical `_ => Action::None`
        // choice above.
        _ => Action::None,
    })
    .with_battery(battery_for_view)
    .with_bluetooth(bluetooth_for_view);
    Screen::new("Settings", vec![Box::new(settings)]).with_hint("Rotate to move - Press to select - Hold: back")
}

/// Builds the "Clear all items" confirmation screen (Uma's design, bead
/// `ai-bitwarden-hw-key-gty.15`). Reads `store.items().len()` once, at
/// push time (never re-read afterward -- a [`ConfirmView`] is a static,
/// one-shot pushed screen, unlike [`SettingsView`]/[`HomeMenu`]'s
/// live-rebuilding adapters), to choose between:
/// - `count == 0`: a non-destructive "Vault is already empty" message with
///   a single "Back" row (no destructive option to offer).
/// - `count > 0`: the real destructive confirm — "Cancel" (index 0,
///   default-focused, the safe row) and "Clear everything" (index 1, in
///   [`palette::STATUS_ERROR`]).
///
/// Confirming (index 1) does **not** touch `Storage` or the in-RAM store
/// directly — core widgets are platform-free and can't reach `Storage`,
/// and mutating the store here would race `crate::run::run`'s own
/// `App::step`/persistence sequencing. Instead it flips
/// `vault_clear_requested` (mirroring the vault-persist-on-dirty seam
/// already in `run`); `run` observes it via `App::take_vault_clear_
/// requested` and performs the actual `crate::vault_persistence::
/// clear_all` against `Platform::vault_storage()`.
///
/// The clear also empties the sync source's buffer (`SyncSource::clear`), so
/// the items stay gone across frames and restarts. "Clear all items" is a
/// local wipe, not a request for the companion to forget anything: a later
/// push from it brings the items back.
fn confirm_clear_screen(store: Rc<RefCell<VaultStore>>, vault_clear_requested: Rc<Cell<bool>>) -> Screen {
    let count = store.borrow().items().len();

    if count == 0 {
        let confirm = ConfirmView::new("Vault is already empty", vec![MenuItem::new("Back")]).on_activate_index(|_| Action::PopView);
        return Screen::new("Clear all items", vec![Box::new(confirm)]).with_hint("Press to select - Hold: back");
    }

    let headline = format!("Clear all {count} item{}?", if count == 1 { "" } else { "s" });
    let confirm = ConfirmView::new(
        headline,
        vec![MenuItem::new("Cancel"), MenuItem::new("Clear everything").with_label_color(palette::STATUS_ERROR)],
    )
    .with_subline("This can't be undone.")
    .on_activate_index(move |index| match index {
        0 => Action::PopView,
        1 => {
            vault_clear_requested.set(true);
            Action::PushView(Box::new(cleared_message_screen))
        }
        // Unreachable: this `ConfirmView` always has exactly the two rows
        // constructed above.
        _ => Action::None,
    });

    Screen::new("Clear all items", vec![Box::new(confirm)]).with_hint("Press to select - Hold: cancel")
}

/// Pushed once "Clear everything" is confirmed: a plain non-focusable
/// [`MessageView`] — manual dismiss only, via long-press Back (per Uma's
/// design), same "Hold to go back" convention every other `MessageView`-
/// based screen in this module already uses ([`placeholder_screen`],
/// `credential_detail_view`'s `not_connected_screen`). No timer/
/// auto-dismiss seam.
fn cleared_message_screen() -> Screen {
    let view = MessageView::new("Cleared").with_subline("Vault is now empty");
    Screen::new("Clear all items", vec![Box::new(view)]).with_hint("Hold: back")
}

/// Builds a stubbed screen for a not-yet-implemented feature (Pair device,
/// Settings) — a real, pushable [`Screen`] via [`Action::PushView`], per
/// the ADR's "stubbed items are real placeholder screens, not disabled
/// rows" decision. Non-focusable (`MessageView` doesn't implement
/// `is_focusable`), so `Screen::initialize_focus` leaves `focused_index`
/// at `None` — that's fine: long-press Back pops the stack regardless of
/// which (if any) widget has focus (see `Navigator::dispatch`'s `Back`
/// arm), so there's nothing to focus on a screen whose only job is "read
/// this message, then go back."
///
/// Swapping in the real screen later is a one-line change at each of this
/// function's two call sites in [`home_screen`] — nothing about `Screen`/
/// `Navigator`/`HomeMenu` needs to change.
fn placeholder_screen(title: &str, message: &str) -> Screen {
    let view = MessageView::new(message);
    Screen::new(title, vec![Box::new(view)]).with_hint("Hold: back")
}

/// Builds the vault list screen: a titled, focusable [`CredentialListView`]
/// backed live by `store`, with `.on_activate(...)` wired (bead
/// `ai-bitwarden-hw-key-0v8.6`) to push a [`CredentialDetailView`] for
/// whichever credential id the list reports. Pushed by [`home_screen`]'s
/// Vault row as of bead `ai-bitwarden-hw-key-mwg` — no longer the app root
/// itself.
///
/// The closure captures a fresh `Rc::clone(&store)` per call — cheap (a
/// refcount bump), and it's the whole point of `Action::PushView` being a
/// boxed `FnOnce() -> Screen` rather than a screen value itself: the
/// detail screen isn't built until the moment the user actually activates
/// a row, using whatever `id` `CredentialListView` resolved as selected at
/// that moment.
///
/// The `.with_hint(...)` here is only a fallback: `CredentialListView` is
/// always the screen's sole (and thus always-focused) widget, so its own
/// [`crate::render::ChromeContribution::hint`] always overrides this in
/// practice (see `Screen::render`) — kept non-empty anyway so a screen
/// somehow rendered before its widget is focused still shows sane control
/// legend text instead of a blank hint bar.
fn credential_list_screen(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<KeyboardIndicator>>) -> Screen {
    let store_for_activate = Rc::clone(&store);
    let link_state_for_activate = Rc::clone(&link_state);
    let list = CredentialListView::new(store, link_state).on_activate(move |id| {
        let store = Rc::clone(&store_for_activate);
        let link_state = Rc::clone(&link_state_for_activate);
        Action::PushView(Box::new(move || credential_detail_screen(store, link_state, id)))
    });
    // The fallback hint here is effectively dead in practice (see the doc
    // comment above) — kept in sync with `CredentialListView::chrome_
    // contribution`'s real hint text anyway (bead `ai-bitwarden-hw-key-mwg`:
    // Vault now nests under Home, so its hint must teach the long-press-
    // Back gesture) so the two never visibly disagree if this fallback
    // *is* ever hit.
    Screen::new("Vault", vec![Box::new(list)]).with_hint("Rotate - Press to open - Hold: back")
}

/// Builds a credential detail screen for `id`, backed live by `store` — see
/// [`CredentialDetailView`]'s module doc for the live-by-id read and
/// gone-state design. The `.with_hint(...)` fallback follows the same
/// rationale as `credential_list_screen`'s: `CredentialDetailView`'s own
/// `ChromeContribution::hint` overrides this in practice.
fn credential_detail_screen(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<KeyboardIndicator>>, id: uuid::Uuid) -> Screen {
    let detail = CredentialDetailView::new(store, link_state, id);
    Screen::new("Credential", vec![Box::new(detail)]).with_hint("Hold to go back")
}

/// The application core: a [`VaultStore`] holding the authoritative
/// credential state, a [`Navigator`] built once over a store-backed root
/// screen, and the single [`FrameBuffer565`] it renders into.
pub struct App {
    store: Rc<RefCell<VaultStore>>,
    /// The keyboard-output link's connection state, shared with whichever
    /// content widgets were built from it (`HomeMenu`'s Vault row ->
    /// `CredentialListView` -> `CredentialDetailView`, see `home_screen`/
    /// `credential_list_screen`/`credential_detail_screen`) — the same
    /// "own it in `App`, hand out `Rc` clones to live-reading widgets"
    /// shape `store` already uses. [`App::set_link_state`] is the only
    /// writer (called from `crate::run::run` every frame); widgets only
    /// ever read it (via their own `Rc` clone, e.g. for
    /// `ChromeContribution::ble`, or to gate a "Type X" row on
    /// `HidLinkState::Connected` — bead `ai-bitwarden-hw-key-gty.7`).
    link_state: Rc<Cell<KeyboardIndicator>>,
    /// The live idle-power setting (bead `ai-bitwarden-hw-key-gty.15`,
    /// Settings screen's "Screen sleep" toggle), shared with
    /// [`SettingsView`] the same "own it in `App`, hand out `Rc` clones"
    /// shape `store`/`link_state` already use — except the *write*
    /// direction is reversed from `link_state`'s: `SettingsView`'s
    /// activation callback (built in `settings_screen`) writes into this
    /// cell directly (and flags [`Self::settings_dirty`]); `App` only
    /// ever *reads* it, via [`Self::idle_power`], for `crate::run::run` to
    /// re-derive its live idle/deep-sleep gating and persist on change.
    /// [`Self::set_idle_power`] is the one exception: called once at boot
    /// by `main.rs` to seed this cell from whatever was loaded from
    /// `Storage`, before the run loop starts.
    idle_power: Rc<Cell<IdlePowerSetting>>,
    /// Set by `SettingsView`'s toggle-row callback whenever it writes a
    /// new value into [`Self::idle_power`]; drained by
    /// [`Self::take_settings_dirty`] — `crate::run::run`'s signal to
    /// persist the setting via `Storage`, mirroring the vault's own
    /// persist-on-change hook.
    settings_dirty: Rc<Cell<bool>>,
    /// Set by the "Clear all items" confirm screen's destructive row
    /// (`confirm_clear_screen`) when activated; drained by
    /// [`Self::take_vault_clear_requested`] — `crate::run::run`'s signal
    /// to actually wipe the vault via `crate::vault_persistence::
    /// clear_all` against `Platform::vault_storage()`. A flag rather than
    /// a direct call for the same reason `settings_dirty` is: core
    /// widgets are platform-free and can't reach `Storage` themselves.
    vault_clear_requested: Rc<Cell<bool>>,
    /// The "Bluetooth" setting, shared with the Settings screen.
    bluetooth: Rc<Cell<BluetoothState>>,
    /// The setting changed and is not yet saved or applied.
    bluetooth_dirty: Rc<Cell<bool>>,
    /// The security key's passkeys, shared with the screens that show them.
    passkeys: Rc<RefCell<Passkeys>>,
    /// Whether the select button is down, for hold-to-confirm screens.
    button_held: Rc<Cell<Option<bool>>>,
    /// The latest battery reading, shared with the screens that show it.
    battery: Rc<Cell<BatteryMonitor>>,
    navigator: Navigator,
    framebuffer: FrameBuffer565,
    /// Whether the current screen state has changed since the last
    /// [`App::render`] call. The run loop uses this to skip
    /// `DisplaySurface::flush` on frames where nothing changed.
    dirty: bool,
    /// `OutputRequest`s emitted by widgets (via `Action::Emit`) that
    /// haven't yet been drained by [`App::take_output`]. Accumulated in
    /// [`App::handle_input`] from `Navigator::take_output`, the same
    /// "accessor style like `dirty()`/`sync_status()`" pattern this
    /// struct already uses elsewhere. See
    /// `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`.
    pending_output: Vec<OutputRequest>,
    /// Security key answers not yet drained by [`App::take_answers`].
    pending_answers: Vec<(u32, PromptAnswer)>,
    /// What ticking widgets changed since the last render; irrelevant while
    /// `dirty` asks for the whole screen anyway.
    dirty_region: Option<Rectangle>,
}

impl App {
    /// Builds the app with an initial vault snapshot, rendering into a
    /// `width`x`height` framebuffer. `width`/`height` should match
    /// whatever the platform's `DisplaySurface` actually presents — the
    /// core has no way to discover this itself (see
    /// `.planning/decisions/2026-08-11-presentation-surface-run-mode-seam.md`:
    /// `DisplaySurface` only exposes `flush`, not a size), so callers
    /// (the three `main.rs`/binaries) pass in whatever their concrete
    /// surface is sized for.
    ///
    /// The [`Navigator`] built here is the only one this `App` will ever
    /// have — per the M1 ADR, [`App::step`] never rebuilds it. Rooted at
    /// [`home_screen`] (bead `ai-bitwarden-hw-key-mwg`), not the vault list
    /// directly — see this module's doc comment.
    #[must_use]
    pub fn new(width: u32, height: u32, items: Vec<VaultItem>) -> Self {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        store.borrow_mut().apply_sync_ok(items);

        // `Unavailable` until the first `crate::run::run` iteration calls
        // `set_link_state` with whatever `Platform::keyboard().link_state()`
        // actually reports — a conservative "no signal yet" default rather
        // than assuming any particular capability exists.
        let link_state = Rc::new(Cell::new(KeyboardIndicator::ble(HidLinkState::Unavailable)));

        // Defaults to `IdlePowerSetting::default()` (`enabled: true`) --
        // matching every build before this setting existed, and matching
        // what a `Storage` that has never had this key written loads as
        // (see `IdlePowerSetting::load`'s doc comment). `main.rs` calls
        // [`Self::set_idle_power`] once at boot with whatever was actually
        // loaded, before `crate::run::run` starts -- this constructor has
        // no `Storage` access of its own (the core stays platform-free),
        // so it can't load it here directly.
        let idle_power = Rc::new(Cell::new(IdlePowerSetting::default()));
        let settings_dirty = Rc::new(Cell::new(false));
        let vault_clear_requested = Rc::new(Cell::new(false));

        let bluetooth = Rc::new(Cell::new(BluetoothState::default()));
        let bluetooth_dirty = Rc::new(Cell::new(false));
        let passkeys = Rc::new(RefCell::new(Passkeys::default()));
        let button_held = Rc::new(Cell::new(None));
        let battery = Rc::new(Cell::new(BatteryMonitor::default()));

        let handles = SettingsHandles {
            store: Rc::clone(&store),
            idle_power: Rc::clone(&idle_power),
            settings_dirty: Rc::clone(&settings_dirty),
            vault_clear_requested: Rc::clone(&vault_clear_requested),
            passkeys: Rc::clone(&passkeys),
            button_held: Rc::clone(&button_held),
            battery: Rc::clone(&battery),
            bluetooth: Rc::clone(&bluetooth),
            bluetooth_dirty: Rc::clone(&bluetooth_dirty),
        };
        let navigator = Navigator::new(home_screen(Rc::clone(&link_state), handles));
        Self {
            store,
            link_state,
            idle_power,
            settings_dirty,
            vault_clear_requested,
            bluetooth,
            bluetooth_dirty,
            passkeys,
            button_held,
            battery,
            navigator,
            framebuffer: FrameBuffer565::new(width, height),
            dirty: true,
            pending_output: Vec::new(),
            pending_answers: Vec::new(),
            dirty_region: None,
        }
    }

    /// The current derived sync status, or `None` if [`App::step`] has
    /// never been called and construction supplied no items either way to
    /// report on. Exposed for chrome/status-indicator consumers (e.g. bead
    /// `ai-bitwarden-hw-key-0v8.5`'s status dot).
    #[must_use]
    pub fn sync_status(&self) -> Option<SyncStatus> {
        self.store.borrow().status().cloned()
    }

    /// A snapshot of the current vault items. Added for bead
    /// `ai-bitwarden-hw-key-dh9`: `crate::run::run` calls this (only when
    /// [`App::step`] reports the item set changed) to get the `Vec` it
    /// hands to `crate::vault_persistence::save`. Cloned rather than
    /// borrowed: that call only happens on an actual change (rare
    /// relative to the per-frame poll rate `step` runs at), so the clone
    /// cost is immaterial, and it avoids threading a `Ref` guard's
    /// lifetime out through `run`'s call site.
    #[must_use]
    pub fn vault_items(&self) -> Vec<VaultItem> {
        self.store.borrow().items().to_vec()
    }

    /// The current keyboard-output link state, as last published by
    /// [`App::set_link_state`] — `HidLinkState::Unavailable` if `run` has
    /// never called it yet. Exposed for tests/diagnostics (mirrors
    /// `sync_status`); widgets don't call this accessor themselves — they
    /// read the same value live from their own `Rc<Cell<KeyboardIndicator>>`
    /// clone (see the `link_state` field's doc comment).
    #[must_use]
    pub fn link_state(&self) -> HidLinkState {
        self.link_state.get().state
    }

    /// The full typing-target indicator (state plus chosen transport) as
    /// last published by [`App::set_keyboard_indicator`].
    #[must_use]
    pub fn keyboard_indicator(&self) -> KeyboardIndicator {
        self.link_state.get()
    }

    /// Publishes a freshly polled keyboard-output link state into the
    /// shared cell every link-state-aware widget was constructed with,
    /// marking the app dirty only when the state actually changed — the
    /// same "no redundant redraw" discipline [`App::step`]'s `SyncStatus`
    /// handling already follows. Called from `crate::run::run` every
    /// iteration, asleep or not (mirrors `step`'s own "always runs"
    /// contract) — see that module's doc comment.
    pub fn set_link_state(&mut self, state: HidLinkState) {
        self.set_keyboard_indicator(KeyboardIndicator::ble(state));
    }

    /// Like [`App::set_link_state`] but also carries which transport the
    /// state belongs to (USB vs BLE), for the title-bar glyph and the
    /// "Typed via ..." latch.
    pub fn set_keyboard_indicator(&mut self, indicator: KeyboardIndicator) {
        if self.link_state.get() != indicator {
            self.link_state.set(indicator);
            self.dirty = true;
        }
    }

    /// Publishes the platform's newest battery sample. `display_off` feeds
    /// the display-off current average. Marks the app dirty when the title
    /// bar indicator changes, and on any change while the Battery screen is
    /// on top.
    pub fn set_battery(&mut self, reading: Option<BatteryReading>, display_off: bool) {
        let mut monitor = self.battery.get();
        let before = monitor.latest();
        monitor.record(reading, display_off);
        self.battery.set(monitor);
        let shown = |r: Option<BatteryReading>| r.map(|r| BatteryReading { sample: 0, ..r });
        let indicator = |r: Option<BatteryReading>| r.map(|r| r.indicator());
        if indicator(before) != indicator(reading) {
            self.navigator.set_battery(indicator(reading));
            self.dirty = true;
        } else if shown(before) != shown(reading) && self.navigator.shows_battery_detail() {
            self.dirty = true;
        }
    }

    /// The current live idle-power setting — read fresh from the shared
    /// cell every call, never cached. `crate::run::run` calls this every
    /// iteration to re-derive its idle/deep-sleep gating (see that
    /// module's doc comment); it's also what [`Self::take_settings_dirty`]'s
    /// caller persists via `IdlePowerSetting::save`.
    #[must_use]
    pub fn idle_power(&self) -> IdlePowerSetting {
        self.idle_power.get()
    }

    /// Seeds the live idle-power cell from `setting` — called once by
    /// `main.rs` at boot, right after `App::new`, with whatever
    /// `IdlePowerSetting::load` read from `Storage` (this constructor has
    /// no `Storage` access of its own; see `App::new`'s doc comment).
    /// Does **not** mark [`Self::settings_dirty`] — applying an
    /// already-persisted value isn't itself a change to persist, unlike a
    /// later `SettingsView` toggle.
    pub fn set_idle_power(&mut self, setting: IdlePowerSetting) {
        self.idle_power.set(setting);
    }

    /// Drains and returns whether the idle-power setting has changed
    /// since the last call — `crate::run::run`'s signal to persist
    /// [`Self::idle_power`] via `Storage`. Uses the same one-shot-drain
    /// (`Cell::take`) shape as [`Self::take_output`]/`Navigator::
    /// take_output`: a call with nothing newly changed returns `false`
    /// rather than replaying an old change.
    pub fn take_settings_dirty(&mut self) -> bool {
        self.settings_dirty.take()
    }

    #[must_use]
    pub fn bluetooth(&self) -> BluetoothSetting {
        self.bluetooth.get().setting
    }

    /// Seeds the setting with what was loaded at boot; nothing to save.
    pub fn set_bluetooth(&mut self, setting: BluetoothSetting) {
        self.bluetooth.set(BluetoothState { setting, needs_restart: false });
        self.dirty = true;
    }

    /// Back to the default, for a factory reset.
    pub(crate) fn reset_bluetooth(&mut self) {
        self.set_bluetooth(BluetoothSetting::default());
        self.bluetooth_dirty.set(true);
    }

    /// Whether the setting changed since the last call.
    pub fn take_bluetooth_dirty(&mut self) -> bool {
        self.bluetooth_dirty.take()
    }

    /// Records whether the radio followed the setting.
    pub(crate) fn set_bluetooth_applied(&mut self, applied: bool) {
        let mut state = self.bluetooth.get();
        if state.needs_restart == applied {
            state.needs_restart = !applied;
            self.bluetooth.set(state);
            self.dirty = true;
        }
    }

    /// Drains and returns whether the Settings screen's "Clear all items"
    /// confirm has been activated since the last call — `crate::run::
    /// run`'s signal to call [`Self::clear_vault`]. Same one-shot-drain
    /// shape as [`Self::take_settings_dirty`].
    pub fn take_vault_clear_requested(&mut self) -> bool {
        self.vault_clear_requested.take()
    }

    /// Wipes the synced vault: empties the sync source's buffer, clears the
    /// in-RAM [`VaultStore`] and removes the persisted blob from `storage` — see
    /// `crate::vault_persistence::clear_all`, which this delegates to
    /// directly. Called by `crate::run::run` once it observes
    /// [`Self::take_vault_clear_requested`] report `true`; never called by
    /// a core widget itself (core is platform-free and has no `Storage`
    /// access — see `confirm_clear_screen`'s doc comment for the full
    /// seam).
    ///
    /// # Errors
    ///
    /// Returns `S::Error` if the underlying `Storage::remove` fails. The
    /// in-RAM store is cleared regardless — see `vault_persistence::
    /// clear_all`'s own doc comment for why a flash-write failure doesn't
    /// leave the UI-visible state out of sync with "the user asked to
    /// clear everything."
    pub fn clear_vault<S: SyncSource, T: Storage>(&mut self, sync: &mut S, storage: &mut T) -> Result<(), T::Error> {
        sync.clear();
        crate::vault_persistence::clear_all(&self.store, storage)
    }

    /// How many screens are on the navigator's stack (>= 1). Exposed for
    /// tests/diagnostics proving the list-activate -> detail-push -> back
    /// -> pop seam (bead `ai-bitwarden-hw-key-0v8.6`) actually moves the
    /// stack, without exposing the `Navigator` itself.
    #[must_use]
    pub fn navigator_depth(&self) -> usize {
        self.navigator.depth()
    }

    /// Dispatches every polled `NavIntent` to the navigator, in order.
    /// A no-op (including leaving `dirty` untouched) if `intents` is empty.
    pub fn handle_input(&mut self, intents: Vec<NavIntent>) {
        if intents.is_empty() {
            return;
        }
        for intent in intents {
            self.navigator.dispatch(intent);
        }
        self.collect_actions();
        self.dirty = true;
    }

    fn collect_actions(&mut self) {
        self.pending_output.extend(self.navigator.take_output());
        self.pending_answers.extend(self.navigator.take_answers());
    }

    /// Drains the PIN operations widgets asked for since the last call.
    pub fn take_pin_requests(&mut self) -> Vec<PinRequest> {
        self.navigator.take_pin_requests()
    }

    /// Whether the user left NFC mode since the last call.
    pub fn take_end_nfc_mode(&mut self) -> bool {
        self.navigator.take_end_nfc_mode()
    }

    /// Whether the Home menu is what the user sees: nothing above it, no
    /// interrupt.
    #[must_use]
    pub fn at_home(&self) -> bool {
        self.navigator.at_root()
    }

    /// The display is going to sleep: nothing secret may still be showing, or
    /// half entered, when it wakes.
    pub fn sleep(&mut self) {
        self.navigator.sleep();
        self.dirty = true;
    }

    /// Hands the widget on top the outcome of what it asked the security key
    /// for.
    pub fn deliver_fido_result(&mut self, result: Result<(), &FidoError>) {
        self.navigator.fido_result(result);
        self.collect_actions();
        self.dirty = true;
    }

    /// Whether the screen on top wants [`App::deliver_fido_status`].
    #[must_use]
    pub fn wants_fido_status(&self) -> bool {
        self.navigator.wants_fido_status()
    }

    pub fn deliver_fido_status(&mut self, status: &FidoStatus, now: Instant) {
        if self.navigator.fido_status(status, now) {
            self.dirty = true;
        }
    }

    /// Reads the security key's passkeys again if they may have changed.
    pub fn refresh_passkeys(&mut self, fido: &mut impl FidoLink) {
        if self.passkeys.borrow_mut().refresh(fido) {
            self.dirty = true;
        }
    }

    /// Publishes the select button's level, `None` while it cannot be trusted
    /// (input is being ignored). Set it before this frame's input.
    pub fn set_button_held(&mut self, held: Option<bool>) {
        self.button_held.set(held);
    }

    /// Lets the interrupt screen follow its request.
    pub fn update_prompt(&mut self, pending: &PendingPrompt) {
        if self.navigator.prompt(pending) {
            self.dirty = true;
        }
    }

    /// Drains and returns any `OutputRequest`s accumulated since the last
    /// call, in emission order — the run loop's seam for forwarding typed
    /// output to `Platform::keyboard()` (see `crate::run::run`). Uses
    /// `mem::take` so a call with nothing pending returns an empty `Vec`
    /// rather than replaying old requests, mirroring
    /// `Navigator::take_output` (which this method drains from, inside
    /// [`App::handle_input`]).
    pub fn take_output(&mut self) -> Vec<OutputRequest> {
        std::mem::take(&mut self.pending_output)
    }

    /// Drains the security key answers the user gave since the last call.
    pub fn take_answers(&mut self) -> Vec<(u32, PromptAnswer)> {
        std::mem::take(&mut self.pending_answers)
    }

    /// Shows `screen` above whatever is on screen, until
    /// [`App::dismiss_interrupt`]. A second interrupt replaces the first.
    pub fn present_interrupt(&mut self, screen: Screen) {
        self.navigator.push_interrupt(screen);
        self.dirty = true;
    }

    /// Returns to exactly the screen the interrupt covered. A no-op without
    /// one.
    pub fn dismiss_interrupt(&mut self) {
        if self.navigator.dismiss_interrupt() {
            self.dirty = true;
        }
    }

    /// Lets the widgets on the current screen react to time passing.
    pub fn tick(&mut self, now: Instant) {
        let depth = self.navigator.depth();
        match self.navigator.tick(now, self.framebuffer.size()) {
            Redraw::Nothing => {}
            Redraw::Region(region) => {
                self.dirty_region = Some(self.dirty_region.map_or(region, |old| union(old, region)));
            }
            Redraw::Full => self.dirty = true,
        }
        // A widget may have left its own screen.
        if self.navigator.depth() != depth {
            self.dirty = true;
        }
        self.collect_actions();
    }

    /// The only part of the next [`App::render`] that differs from the last
    /// one, or `None` if the whole frame has to be flushed. Read it before
    /// rendering.
    #[must_use]
    pub fn flush_region(&self) -> Option<Rectangle> {
        self.dirty_region.filter(|_| !self.dirty)
    }

    /// Marks every screen of this build as one the host can approve on.
    #[cfg(any(test, feature = "test-banner"))]
    pub fn set_test_build(&mut self, test_build: bool) {
        self.navigator.set_test_build(test_build);
        self.dirty = true;
    }

    /// Marks every screen with "SAFE USB": composite USB is off this boot.
    pub fn set_safe_usb(&mut self, safe_usb: bool) {
        self.navigator.set_safe_usb(safe_usb);
        self.dirty = true;
    }

    /// Test-only seam: pushes an arbitrary `Screen` directly onto the
    /// navigator, bypassing `App`'s fixed Home/Vault/Detail screen
    /// hierarchy. Exists so `crate::run`'s tests (a different module, with
    /// no access to this struct's private `navigator` field) can exercise
    /// a widget that returns `Action::Emit` without needing bead
    /// `ai-bitwarden-hw-key-gty.4`'s still-unbuilt field-action-menu to be
    /// the only production trigger. `#[cfg(test)]`-gated: never compiled
    /// into a real binary.
    #[cfg(test)]
    pub(crate) fn push_screen_for_test(&mut self, screen: Screen) {
        self.navigator.push(screen);
    }

    /// Pulls the latest vault snapshot from `sync` and writes it into the
    /// [`VaultStore`] in place — the [`Navigator`] is never rebuilt (see
    /// the module doc and the M1 ADR). `dirty` is set only when the store
    /// actually changed (new/changed items, or a status transition), so an
    /// unchanged sync doesn't force a redundant render.
    ///
    /// A sync error does not clear previously known items (the
    /// last-known-good list keeps rendering); it only updates the derived
    /// `SyncStatus` to `Error`.
    ///
    /// Returns whether the vault's *item set* specifically changed (as
    /// opposed to only the derived `SyncStatus`) — added for bead
    /// `ai-bitwarden-hw-key-dh9`: `crate::run::run` uses this as the
    /// trigger to persist the vault via `crate::vault_persistence::save`,
    /// so a sync error (which never changes items) or a no-op poll (the
    /// common case — `sync()` runs every frame) never causes a spurious
    /// flash write.
    pub fn step<S: SyncSource>(&mut self, sync: &mut S) -> bool
    where
        S::Error: std::fmt::Display,
    {
        let (items_changed, any_changed) = match sync.sync() {
            Ok(items) => {
                let (items_changed, status_changed) = self.store.borrow_mut().apply_sync_ok(items);
                (items_changed, items_changed || status_changed)
            }
            Err(error) => {
                let status_changed = self.store.borrow_mut().apply_sync_err(error.to_string());
                (false, status_changed)
            }
        };
        if any_changed {
            self.dirty = true;
        }
        items_changed
    }

    /// Whether [`App::render`] would draw something different from the
    /// last time it was called.
    #[must_use]
    pub fn dirty(&self) -> bool {
        self.dirty || self.dirty_region.is_some()
    }

    /// Forces the next [`App::render`] to redraw, without any actual
    /// screen-state change. Platform-free: this is plumbing for the
    /// idle-screensaver run loop (`ai-bitwarden-hw-key-dje.2`) to force a
    /// repaint on wake (the framebuffer's *content* never changed while
    /// the display was off, but the display itself needs a fresh flush
    /// once it's powered back on).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Renders the current screen into the app's framebuffer and clears
    /// the dirty flag, returning the freshly rendered framebuffer for the
    /// caller to hand to a `DisplaySurface::flush`.
    ///
    /// # Panics
    ///
    /// Never, in practice: `Navigator::render`'s `Result` is over
    /// `Infallible`'s uninhabited error type (the core `DrawTarget` can
    /// never fail to draw). The `expect` exists only because
    /// `Result::expect` is how that's asserted at the call site.
    pub fn render(&mut self) -> &FrameBuffer565 {
        self.navigator
            .render(&mut self.framebuffer)
            .expect("core DrawTarget is Infallible");
        self.dirty = false;
        self.dirty_region = None;
        &self.framebuffer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    use crate::platform::{OutputRequest, OutputRequestBody};
    use crate::render::chrome::TITLE_BAR_HEIGHT;
    use crate::render::list::{ListItem, VerticalList};
    use crate::render::theme::palette;
    use crate::render::ROW_HEIGHT;
    use embedded_graphics::pixelcolor::Rgb565;
    use embedded_graphics::prelude::{Point, RgbColor};
    use uuid::Uuid;

    fn item(name: &str) -> VaultItem {
        VaultItem {
            id: Uuid::new_v4(),
            name: name.to_string(),
            username: format!("{name}-user"),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }
    }

    struct StubSyncSource(Vec<VaultItem>);
    impl SyncSource for StubSyncSource {
        fn clear(&mut self) {
            self.0.clear();
        }

        type Error = Infallible;
        fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
            Ok(self.0.clone())
        }
    }

    fn battery_reading(sample: u32, percent: u8, voltage_mv: u16) -> Option<BatteryReading> {
        Some(BatteryReading {
            sample,
            percent,
            estimated: true,
            voltage_mv,
            current_ma: -100,
            external_power: false,
            charge: crate::battery::ChargeState::NotCharging,
            design_mah: 3000,
            full_mah: 3000,
        })
    }

    #[test]
    fn voltage_alone_does_not_redraw_a_screen_that_only_has_the_indicator() {
        let mut app = App::new(320, 170, Vec::new());
        app.set_battery(battery_reading(1, 50, 3840), false);
        assert!(app.dirty());
        app.render();
        app.set_battery(battery_reading(2, 50, 3841), false);
        assert!(!app.dirty(), "only the voltage changed");
        app.set_battery(battery_reading(3, 49, 3836), false);
        assert!(app.dirty(), "the indicator changed");
        app.render();
        app.set_battery(None, false);
        assert!(app.dirty(), "the indicator went away");
    }

    #[test]
    fn voltage_alone_redraws_the_battery_screen() {
        let mut app = App::new(320, 170, Vec::new());
        app.set_battery(battery_reading(1, 50, 3840), false);
        // Home -> Settings (row 3) -> Battery (row 5).
        app.handle_input(vec![NavIntent::Next, NavIntent::Next, NavIntent::Next, NavIntent::Activate]);
        app.handle_input(vec![NavIntent::NextN(5), NavIntent::Activate]);
        app.render();
        app.set_battery(battery_reading(2, 50, 3840), false);
        assert!(!app.dirty(), "a new sample with the same figures");
        app.set_battery(battery_reading(3, 50, 3841), false);
        assert!(app.dirty());
    }

    #[test]
    fn a_fresh_app_is_dirty_and_renders_the_initial_list() {
        let app = App::new(320, 170, vec![item("GitHub"), item("AWS")]);
        assert!(app.dirty());
    }

    #[test]
    fn render_clears_the_dirty_flag() {
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        assert!(app.dirty());
        app.render();
        assert!(!app.dirty());
    }

    #[test]
    fn mark_dirty_sets_the_flag_even_with_no_screen_state_change() {
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        app.render();
        assert!(!app.dirty());

        app.mark_dirty();
        assert!(app.dirty(), "mark_dirty should force the flag on");
    }

    #[test]
    fn handle_input_with_no_intents_does_not_mark_dirty() {
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        app.render();
        assert!(!app.dirty());
        app.handle_input(vec![]);
        assert!(!app.dirty());
    }

    #[test]
    fn handle_input_marks_dirty_and_moving_selection_changes_the_rendered_framebuffer() {
        // The programmatic "drive the navigator via NavIntents and prove
        // the framebuffer changes" proof this bead's verification calls
        // for, exercised through the full `App` wrapper (input -> dispatch
        // -> render), not directly against `Navigator`.
        let mut app = App::new(320, 170, vec![item("GitHub"), item("AWS"), item("Postgres")]);

        // x=250: past the 4px selection accent bar *and* past any of
        // these short labels' text, so it samples the row's plain
        // elevated fill rather than the accent stripe or a glyph pixel.
        let frame_0 = app.render().pixel(Point::new(250, 18));
        assert_eq!(frame_0, palette::SURFACE_ELEVATED, "row 0 should start selected");

        app.handle_input(vec![NavIntent::Next]);
        assert!(app.dirty(), "moving selection should mark the app dirty");

        let frame_1_row_0 = app.render().pixel(Point::new(250, 18));
        assert_ne!(frame_1_row_0, palette::SURFACE_ELEVATED, "row 0 should no longer be selected");
    }

    #[test]
    fn step_writes_new_items_into_the_store_and_marks_dirty() {
        let mut app = App::new(320, 170, vec![]);
        app.render();
        assert!(!app.dirty());

        let mut sync = StubSyncSource(vec![item("GitHub")]);
        app.step(&mut sync);

        assert!(app.dirty(), "a changed vault snapshot should mark the app dirty");
        assert_eq!(app.sync_status(), Some(SyncStatus::Synced));
    }

    #[test]
    fn step_is_a_noop_when_the_sync_source_reports_the_same_items() {
        let initial = vec![item("GitHub")];
        let mut app = App::new(320, 170, initial.clone());
        app.render();
        assert!(!app.dirty());

        let mut sync = StubSyncSource(initial);
        app.step(&mut sync);

        assert!(!app.dirty(), "an unchanged vault snapshot should not mark the app dirty");
    }

    #[test]
    fn step_updates_the_rendered_list_live_without_rebuilding_the_navigator() {
        // This is the crux of the M1 ADR: unlike M0 (which discarded and
        // rebuilt the whole `Navigator` on every changed sync), `App::step`
        // now only ever writes into the shared `VaultStore` — the
        // `Navigator` built in `App::new` is the only one that ever
        // exists. The proof that this still works end-to-end is
        // behavioral: a sync landing after construction must still show up
        // in the very next rendered framebuffer.
        let mut app = App::new(320, 170, vec![]);
        let before: Vec<Rgb565> = app.render().pixels().map(|pixel| pixel.1).collect();

        let mut sync = StubSyncSource(vec![item("GitHub")]);
        app.step(&mut sync);
        assert!(app.dirty());

        let after: Vec<Rgb565> = app.render().pixels().map(|pixel| pixel.1).collect();
        assert_ne!(before, after, "the newly synced item must be visible on the very next render");
    }

    #[test]
    fn step_with_a_deleted_or_emptied_vault_yields_sync_status_empty() {
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        assert_eq!(app.sync_status(), Some(SyncStatus::Synced));

        let mut sync = StubSyncSource(vec![]);
        app.step(&mut sync);

        assert!(app.dirty(), "the vault becoming empty is a visible change");
        assert_eq!(app.sync_status(), Some(SyncStatus::Empty));
    }

    #[test]
    fn step_with_a_sync_error_reports_error_status_and_keeps_previous_items_dirty_flow() {
        use std::fmt;

        struct FailingSyncSource;
        #[derive(Debug)]
        struct BoomError;
        impl fmt::Display for BoomError {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "boom")
            }
        }
        impl SyncSource for FailingSyncSource {
            fn clear(&mut self) {}

            type Error = BoomError;
            fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
                Err(BoomError)
            }
        }

        let mut app = App::new(320, 170, vec![item("GitHub")]);
        app.render();
        assert!(!app.dirty());

        let mut sync = FailingSyncSource;
        app.step(&mut sync);

        assert!(app.dirty(), "a new sync error is a status change");
        assert_eq!(app.sync_status(), Some(SyncStatus::Error("boom".to_string())));
    }

    #[test]
    fn navigating_home_to_vault_to_detail_and_back_out_tracks_stack_depth_and_root_back_is_a_noop() {
        // Bead `ai-bitwarden-hw-key-mwg`'s Home/main-menu IA proof, wired
        // through the full `App` (input -> Navigator dispatch -> Action ->
        // push/pop): Home(1) -> Vault(2) -> Detail(3) -> Back -> Back ->
        // Home(1), plus "Back on the root is a no-op." Supersedes the old
        // (pre-mwg) `0v8.6` version of this test, which asserted the vault
        // list itself was the depth-1 root -- Home is now that root, and
        // the vault list has moved to depth 2 (see `home_screen`'s doc
        // comment). The original test's "selection survives the push/pop
        // round trip" proof is folded in below rather than dropped.
        let mut app = App::new(320, 170, vec![item("GitHub"), item("AWS"), item("Postgres")]);
        assert_eq!(app.navigator_depth(), 1, "starts on the Home menu, not the vault list");

        // Home's default focus is item 0 (Vault) -- one press, zero
        // rotation, per the ADR's "Vault stays one press away" rationale.
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "activating Home's default Vault row should push the vault list screen");

        // Select the second credential (AWS) before activating, so
        // "selection preserved across the round trip" is provable below.
        app.handle_input(vec![NavIntent::Next]);

        // Row 1's (AWS's) selection-highlight pixel, per the same
        // coordinates `handle_input_marks_dirty_and_moving_selection_changes_the_rendered_framebuffer`
        // above uses for row 0.
        // `TITLE_BAR_HEIGHT`/`ROW_HEIGHT` are tiny, fixed chrome/layout
        // constants for a display this project targets (at most a few
        // hundred pixels per side) — this can never realistically wrap.
        #[allow(clippy::cast_possible_wrap)]
        let row1_y = (TITLE_BAR_HEIGHT + ROW_HEIGHT + 2) as i32;
        let sample_x = 250;
        let row1_selected_before_activate = app.render().pixel(Point::new(sample_x, row1_y));
        assert_eq!(row1_selected_before_activate, palette::SURFACE_ELEVATED, "AWS (row 1) is selected before activating");

        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 3, "activating a credential should push a detail screen");

        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 2, "Back should pop the detail screen, returning to the vault list");

        let row1_selected_after_back = app.render().pixel(Point::new(sample_x, row1_y));
        assert_eq!(
            row1_selected_after_back, palette::SURFACE_ELEVATED,
            "the list's selection (AWS, row 1) must survive the push/pop round trip"
        );

        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(
            app.navigator_depth(),
            1,
            "Back from the vault list should return to Home -- Vault is no longer the app root (this is the intended IA, not a regression; see the ADR's 'Negative/Implementation Notes')"
        );

        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 1, "Back on the root Home screen must be a documented no-op, not a crash or an underflow");
    }

    #[test]
    fn home_item_2_pushes_a_placeholder_screen_for_the_not_yet_implemented_pair_device_feature() {
        // Pair device (item 2) is still a real, pushable stub screen per
        // the ADR ("stubbed items are real placeholder screens, not
        // disabled rows") -- proven here the same way the Vault row is
        // proven above: drive real input through the real `App`, assert
        // the stack actually grew. Settings (item 2) is no longer a stub
        // as of bead `ai-bitwarden-hw-key-gty.15` -- see the `settings_*`
        // tests below.
        let mut app = App::new(320, 170, vec![]);
        assert_eq!(app.navigator_depth(), 1);

        app.handle_input(vec![NavIntent::Next, NavIntent::Next]); // Vault -> Passkeys -> Pair device
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "activating the Pair device row should push a placeholder screen");
        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 1);
    }

    /// Navigates from a fresh `App`'s Home root to the Settings screen:
    /// Vault -> Passkeys -> Pair device -> Settings, then `Activate`.
    fn enter_settings(app: &mut App) {
        app.handle_input(vec![NavIntent::Next; 3]);
        app.handle_input(vec![NavIntent::Activate]);
    }

    #[test]
    fn home_item_3_pushes_the_real_settings_screen() {
        let mut app = App::new(320, 170, vec![]);
        enter_settings(&mut app);
        assert_eq!(app.navigator_depth(), 2, "activating the Settings row should push the real Settings screen");
    }

    #[test]
    fn settings_screen_sleep_toggle_flips_idle_power_marks_dirty_and_does_not_navigate() {
        let mut app = App::new(320, 170, vec![]);
        assert!(app.idle_power().enabled, "fresh app defaults to the screensaver enabled");
        assert!(!app.take_settings_dirty(), "nothing changed yet");

        enter_settings(&mut app);
        assert_eq!(app.navigator_depth(), 2);

        // "Screen sleep" is row 0, default-focused: press without any
        // rotation.
        app.handle_input(vec![NavIntent::Activate]);

        assert_eq!(app.navigator_depth(), 2, "toggling Screen sleep must not navigate anywhere");
        assert!(!app.idle_power().enabled, "the toggle must flip the live idle-power cell");
        assert!(app.take_settings_dirty(), "toggling must flag the change for run() to persist");
        assert!(!app.take_settings_dirty(), "a second drain with nothing newly changed must report false");

        // Toggle back on, proving it's a real flip, not a one-way latch.
        app.handle_input(vec![NavIntent::Activate]);
        assert!(app.idle_power().enabled);
        assert!(app.take_settings_dirty());
    }

    #[test]
    fn settings_clear_all_items_pushes_the_destructive_confirm_screen_with_cancel_default_focused() {
        let mut app = App::new(320, 170, vec![item("GitHub"), item("AWS")]);
        enter_settings(&mut app);

        app.handle_input(vec![NavIntent::Next]); // Screen sleep -> Clear all items
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 3, "activating Clear all items should push the confirm screen");
        assert!(!app.take_vault_clear_requested(), "opening the confirm screen must not itself request a clear");

        // Cancel (row 0, default-focused per Uma's design) is a plain pop
        // -- no navigation to `NavIntent::Next` was issued above.
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "Cancel must return to Settings without clearing anything");
        assert!(!app.take_vault_clear_requested());
        assert_eq!(app.vault_items().len(), 2, "Cancel must not touch the vault");
    }

    #[test]
    fn settings_clear_all_items_long_press_cancel_returns_without_clearing() {
        // Long-press Back on the confirm screen is a plain `Navigator`
        // pop (see `Navigator::dispatch`'s `Back` arm) -- "Cancel" for
        // free, per Uma's design, with no special-cased widget handling.
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        enter_settings(&mut app);
        app.handle_input(vec![NavIntent::Next]);
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 3);

        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 2, "long-press Back must cancel (pop), same as pressing Cancel");
        assert!(!app.take_vault_clear_requested());
        assert_eq!(app.vault_items().len(), 1);
    }

    #[test]
    fn settings_clear_all_items_confirm_requests_the_clear_and_shows_the_cleared_message() {
        let mut app = App::new(320, 170, vec![item("GitHub"), item("AWS")]);
        enter_settings(&mut app);
        app.handle_input(vec![NavIntent::Next]);
        app.handle_input(vec![NavIntent::Activate]); // -> confirm screen, Cancel default-focused

        app.handle_input(vec![NavIntent::Next]); // Cancel -> Clear everything
        app.handle_input(vec![NavIntent::Activate]);

        assert_eq!(app.navigator_depth(), 4, "confirming should push the Cleared message screen");
        assert!(app.take_vault_clear_requested(), "confirming must flag the clear for run() to actually perform");
        assert!(!app.take_vault_clear_requested(), "a second drain with nothing newly requested must report false");

        // Manual dismiss (long-press Back) returns toward Settings.
        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 3);
    }

    #[test]
    fn settings_clear_all_items_with_an_already_empty_vault_offers_only_a_back_row() {
        let mut app = App::new(320, 170, vec![]);
        enter_settings(&mut app);
        app.handle_input(vec![NavIntent::Next]); // Screen sleep -> Clear all items
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 3);

        // The single "Back" row (index 0, the only row) is non-destructive
        // -- activating it must never request a clear.
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "the N=0 variant's Back row must pop, same as Cancel");
        assert!(!app.take_vault_clear_requested(), "the empty-vault variant must never offer a destructive option");
    }

    /// Builds a single-widget `Screen` whose only row emits `body` via
    /// `Action::Emit` when activated — the M2 output-seam proof's stand-in
    /// for bead `ai-bitwarden-hw-key-gty.4`'s not-yet-built field-action
    /// menu (the eventual real production trigger for `Action::Emit`).
    fn emit_screen(body: OutputRequestBody) -> Screen {
        let list = VerticalList::new(vec![ListItem::new("type")]).on_activate(move |_item| Action::Emit(OutputRequest { body: body.clone() }));
        Screen::new("emit", vec![Box::new(list)])
    }

    #[test]
    fn handle_input_accumulates_emitted_output_requests_into_take_output() {
        // Proves the forward-up path end to end: a widget's Action::Emit
        // -> Navigator::apply_action (not a stack op, see its match arm)
        // -> Navigator::take_output -> App::handle_input folds it into its
        // own pending buffer -> App::take_output hands it to the (future)
        // run-loop caller. `push_screen_for_test` is the test-only seam
        // that stands in for the real production trigger (bead gty.4,
        // not yet built).
        let mut app = App::new(320, 170, vec![]);
        app.push_screen_for_test(emit_screen(OutputRequestBody::TypeText("hunter2".to_string())));

        app.handle_input(vec![NavIntent::Activate]);

        let output = app.take_output();
        assert_eq!(output, vec![OutputRequest { body: OutputRequestBody::TypeText("hunter2".to_string()) }]);
    }

    #[test]
    fn take_output_drains_so_a_second_call_returns_nothing_new() {
        let mut app = App::new(320, 170, vec![]);
        app.push_screen_for_test(emit_screen(OutputRequestBody::TypeText("hunter2".to_string())));

        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.take_output().len(), 1);
        assert!(app.take_output().is_empty(), "a second take_output with nothing newly emitted must be empty");
    }

    #[test]
    fn handle_input_with_no_emit_leaves_take_output_empty() {
        // Ordinary navigation (no Action::Emit anywhere in the real
        // Home/Vault/Detail tree yet) must not spuriously produce output.
        let mut app = App::new(320, 170, vec![item("GitHub")]);
        app.handle_input(vec![NavIntent::Next, NavIntent::Activate, NavIntent::Back]);
        assert!(app.take_output().is_empty());
    }

    // --- Visual dump (bead ai-bitwarden-hw-key-gty.15): Settings screen +
    // confirm-clear screen at zoom, for eyeballing -- same `dump_png`
    // technique bead `ai-bitwarden-hw-key-gty.13`'s own visual-dump tests
    // use (`credential_detail_view.rs`'s private `dump_png`), duplicated
    // here rather than shared: it's a few lines, private to each module's
    // own test cfg, and there's no existing shared test-support module to
    // put it in.

    fn dump_png(fb: &FrameBuffer565, suffix: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("bhk-core-gty15-settings-{suffix}.png"));
        let zoom = 3_u32;
        let mut image = image::RgbImage::new(fb.width() * zoom, fb.height() * zoom);
        for pixel in fb.pixels() {
            let color = pixel.1;
            let rgb = image::Rgb([color.r() << 3, color.g() << 2, color.b() << 3]);
            #[allow(clippy::cast_sign_loss)]
            let (x0, y0) = (pixel.0.x as u32 * zoom, pixel.0.y as u32 * zoom);
            for dy in 0..zoom {
                for dx in 0..zoom {
                    image.put_pixel(x0 + dx, y0 + dy, rgb);
                }
            }
        }
        image.save(&path).expect("failed to encode/write PNG");
        path
    }

    #[test]
    fn visual_dump_settings_screen_toggle_states_and_the_confirm_screen() {
        let mut app = App::new(320, 170, vec![item("GitHub"), item("AWS"), item("Postgres")]);

        // 1. Settings list, "Screen sleep" default-focused, toggle On
        // (the fresh-app default).
        enter_settings(&mut app);
        assert!(app.idle_power().enabled);
        let path_on = dump_png(app.render(), "1-toggle-on");

        // 2. Toggle it off (press, still on row 0), then move focus down
        // to "Clear all items" -- toggle Off label + Clear-all-items
        // focused (its caret visible) in the same frame.
        app.handle_input(vec![NavIntent::Activate, NavIntent::Next]);
        assert!(!app.idle_power().enabled);
        let path_off = dump_png(app.render(), "2-toggle-off-clear-focused");

        // 3. Activate "Clear all items" -> the destructive confirm screen
        // (Cancel default-focused, "Clear everything" in STATUS_ERROR).
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 3);
        let path_confirm = dump_png(app.render(), "3-confirm-clear");

        eprintln!("wrote {}, {}, and {}", path_on.display(), path_off.display(), path_confirm.display());
    }
}
