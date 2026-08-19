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
//! with Pair device/Settings as sibling stub rows pushing
//! [`placeholder_screen`]s. Long-press Back on the Home root is a
//! documented no-op (`Navigator::pop` already refuses to pop the root
//! screen — no new behavior was needed here, just a new root).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::credential_detail_view::CredentialDetailView;
use crate::credential_list_view::CredentialListView;
use crate::home_menu::HomeMenu;
use crate::input::NavIntent;
use crate::platform::{HidLinkState, OutputRequest};
use crate::render::{Action, FrameBuffer565, MessageView, Navigator, Screen};
use crate::sync_source::SyncSource;
use crate::vault_item::VaultItem;
use crate::vault_store::{SyncStatus, VaultStore};

/// Builds the app root screen: a [`HomeMenu`] with three fixed rows —
/// Vault (item 0, default focus), Pair device (item 1), Settings (item
/// 2) — wired via [`HomeMenu::on_activate_index`] (bead
/// `ai-bitwarden-hw-key-mwg`, the Home/main-menu IA):
///
/// - Item 0 pushes the real [`credential_list_screen`].
/// - Items 1/2 push [`placeholder_screen`]s — real stub *screens*, not
///   disabled/greyed rows (per the ADR: swapping in the real Pair-device/
///   Settings screens later is a one-line builder change here, not a
///   reshape of the menu).
///
/// Vault being item 0 with `HomeMenu`'s default `selected = 0` is what
/// gives "Vault is one press away" (per the ADR's rationale) without
/// auto-entering it on boot — Home is still what's on screen first, so
/// Pair device/Settings stay discoverable.
fn home_screen(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<HidLinkState>>) -> Screen {
    let store_for_activate = Rc::clone(&store);
    let menu = HomeMenu::new(store, move |index| match index {
        0 => {
            let store = Rc::clone(&store_for_activate);
            let link_state = Rc::clone(&link_state);
            Action::PushView(Box::new(move || credential_list_screen(store, link_state)))
        }
        1 => Action::PushView(Box::new(|| placeholder_screen("Pair device", "BLE pairing is coming soon"))),
        2 => Action::PushView(Box::new(|| placeholder_screen("Settings", "Settings are coming soon"))),
        // Unreachable in practice: `HomeMenu` always clamps `selected`
        // to its fixed 3-row range (see its `on_intent`/`move_selection`
        // clamp), so this callback is never invoked with an out-of-range
        // index. `Action::None` (rather than a `panic!`/`unreachable!`) is
        // the same defensive choice `Navigator`/`Screen` make elsewhere
        // for "this shouldn't happen, but if it somehow does, do nothing"
        // rather than crash the render loop over a menu-row mismatch.
        _ => Action::None,
    });
    Screen::new("Home", vec![Box::new(menu)]).with_hint("Rotate to move - Press to select")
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
fn credential_list_screen(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<HidLinkState>>) -> Screen {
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
fn credential_detail_screen(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<HidLinkState>>, id: uuid::Uuid) -> Screen {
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
    link_state: Rc<Cell<HidLinkState>>,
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
        let link_state = Rc::new(Cell::new(HidLinkState::Unavailable));

        let navigator = Navigator::new(home_screen(Rc::clone(&store), Rc::clone(&link_state)));
        Self {
            store,
            link_state,
            navigator,
            framebuffer: FrameBuffer565::new(width, height),
            dirty: true,
            pending_output: Vec::new(),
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
    /// read the same value live from their own `Rc<Cell<HidLinkState>>`
    /// clone (see the `link_state` field's doc comment).
    #[must_use]
    pub fn link_state(&self) -> HidLinkState {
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
        if self.link_state.get() != state {
            self.link_state.set(state);
            self.dirty = true;
        }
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
        self.pending_output.extend(self.navigator.take_output());
        self.dirty = true;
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
        self.dirty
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
    use embedded_graphics::prelude::Point;
    use uuid::Uuid;

    fn item(name: &str) -> VaultItem {
        VaultItem {
            id: Uuid::new_v4(),
            name: name.to_string(),
            username: format!("{name}-user"),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
        }
    }

    struct StubSyncSource(Vec<VaultItem>);
    impl SyncSource for StubSyncSource {
        type Error = Infallible;
        fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
            Ok(self.0.clone())
        }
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
    fn home_items_1_and_2_push_placeholder_screens_for_the_not_yet_implemented_features() {
        // Pair device (item 1) and Settings (item 2) are real, pushable
        // stub screens per the ADR ("stubbed items are real placeholder
        // screens, not disabled rows") -- proven here the same way the
        // Vault row is proven above: drive real input through the real
        // `App`, assert the stack actually grew.
        let mut app = App::new(320, 170, vec![]);
        assert_eq!(app.navigator_depth(), 1);

        app.handle_input(vec![NavIntent::Next]); // Vault -> Pair device
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "activating the Pair device row should push a placeholder screen");
        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 1);

        app.handle_input(vec![NavIntent::Next]); // Vault -> Pair device -> Settings
        app.handle_input(vec![NavIntent::Activate]);
        assert_eq!(app.navigator_depth(), 2, "activating the Settings row should push a placeholder screen");
        app.handle_input(vec![NavIntent::Back]);
        assert_eq!(app.navigator_depth(), 1);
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
}
