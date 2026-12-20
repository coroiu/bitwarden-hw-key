//! `HomeMenu`: the app-root menu widget (bead `ai-bitwarden-hw-key-mwg`,
//! the Home/main-menu information architecture) — four fixed rows (Vault,
//! Passkeys, Pair device, Settings), with a live "N credentials" (or
//! sync-state) sublabel on the Vault row and "N passkeys" on Passkeys.
//!
//! Per Fern's design (`.planning/decisions/2026-08-18-home-menu-information-architecture.md`):
//! "Home content = reuse the salvaged `VerticalList` menu; unchanged
//! chrome/row vocabulary." This widget is a thin, store-aware adapter over
//! [`VerticalList`], not a parallel reimplementation of its row-drawing or
//! selection/scroll logic — every [`Widget`] method here rebuilds a fresh
//! `VerticalList` from live data (via [`Self::build_list`]) and delegates
//! to it, then writes back whatever `VerticalList` mutated (`selected`)
//! into this widget's own persisted `Cell` state. This is the same
//! "rebuild fresh from a live store on every call, carry state forward via
//! `Cell`s" pattern [`CredentialListView`](crate::credential_list_view::CredentialListView)
//! uses (and the one `VerticalList::with_selected`/`with_focused`'s own doc
//! comments anticipate: "store-backed widgets ... that rebuild a fresh
//! `VerticalList` from live data on every render call") — necessary here
//! because `App::new` builds the `Navigator` (and this widget) exactly
//! once and never rebuilds it (per the M1 vault-store-ownership ADR), so a
//! later background sync landing in the shared `VaultStore` would
//! otherwise never reach a `VerticalList` built once, up front, from
//! whatever the store looked like at construction time.
//!
//! Activation routes through [`VerticalList::on_activate_index`] (the
//! index-keyed seam this same bead adds), not `on_activate`'s
//! label-matching — the caller-supplied `on_activate_index` callback this
//! widget is constructed with decides what each row (0 = Vault, 1 =
//! Passkeys, 2 = Pair device, 3 = Settings) does; see `crate::app::home_screen`.

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::rc::Rc;

use embedded_graphics::prelude::Size;
use embedded_graphics::primitives::Rectangle;

use crate::input::NavIntent;
use crate::passkeys_view::Passkeys;
use crate::render::theme::icon;
use crate::render::{Action, FocusEvent, FrameBuffer565, ListItem, VerticalList, Widget};
use crate::vault_store::{SyncStatus, VaultStore};

/// The Home menu widget: fixed Vault/Passkeys/Pair device/Settings rows, a live
/// Vault-count sublabel, and index-keyed activation. See the module doc
/// for the "rebuild a fresh `VerticalList` every call" design.
pub struct HomeMenu {
    store: Rc<RefCell<VaultStore>>,
    passkeys: Rc<RefCell<Passkeys>>,
    selected: Cell<usize>,
    /// Four rows do not all fit, so the scroll position persists too.
    top: Cell<usize>,
    focused: Cell<bool>,
    /// Shared (not owned outright) so [`Self::build_list`] can hand a
    /// fresh closure that clones this `Rc` to a freshly-built
    /// `VerticalList` on every call, without `HomeMenu` ever giving up its
    /// own copy — `VerticalList::on_activate_index` takes an owned
    /// `impl Fn + 'static`, consumed into a `Box<dyn Fn>`, so a plain
    /// `Box<dyn Fn>` field here couldn't be reused across the many
    /// `VerticalList`s this widget constructs over its lifetime.
    on_activate_index: Rc<dyn Fn(usize) -> Action>,
}

impl HomeMenu {
    #[must_use]
    pub fn new(
        store: Rc<RefCell<VaultStore>>,
        passkeys: Rc<RefCell<Passkeys>>,
        on_activate_index: impl Fn(usize) -> Action + 'static,
    ) -> Self {
        Self {
            store,
            passkeys,
            selected: Cell::new(0),
            top: Cell::new(0),
            focused: Cell::new(false),
            on_activate_index: Rc::new(on_activate_index),
        }
    }

    /// The Vault row's live sublabel, read fresh from the store every
    /// call — never cached, for the same "must reflect the current
    /// frame's true state" reason `CredentialListView`'s content states
    /// are derived live rather than cached (see that module's doc
    /// comment).
    fn vault_sublabel(&self) -> String {
        let store = self.store.borrow();
        match store.status() {
            None => "Waiting for sync...".to_string(),
            Some(SyncStatus::Error(_)) => "Sync error".to_string(),
            Some(SyncStatus::Empty) => "0 credentials".to_string(),
            Some(SyncStatus::Synced) => {
                let count = store.items().len();
                format!("{count} credential{}", if count == 1 { "" } else { "s" })
            }
        }
    }

    fn passkeys_sublabel(&self) -> String {
        let count = self.passkeys.borrow().len();
        format!("{count} passkey{}", if count == 1 { "" } else { "s" })
    }

    /// The four fixed rows, with the Vault row's sublabel resolved live.
    ///
    /// Icon chips (shield/Bluetooth/cog, `ListItem::with_icon`), not the
    /// letter chips (V/P/S) `CredentialListView` uses: bead
    /// `ai-bitwarden-hw-key-mwg` originally shipped letter chips as a v1
    /// fallback (icon chips were Uma's actual UX spec — see the codepoints
    /// probed and logged in that bead's LEARNED comment). Andreas's
    /// follow-up feedback (bead `ai-bitwarden-hw-key-ti1`) first asked to
    /// drop the chip entirely, then revised to this: keep the chip slot,
    /// but swap the letter-on-blue-background chip for a background-less
    /// icon glyph — "icon, no blue background" is what differentiates Home
    /// from the Vault list, not "no chip at all".
    fn items(&self) -> Vec<ListItem> {
        vec![
            ListItem::new("Vault").with_sublabel(self.vault_sublabel()).with_icon(icon::SHIELD),
            ListItem::new("Passkeys").with_sublabel(self.passkeys_sublabel()).with_icon(icon::LOCK_LOCKED),
            ListItem::new("Pair device").with_sublabel("coming soon").with_icon(icon::BLUETOOTH),
            ListItem::new("Settings").with_icon(icon::COG),
        ]
    }

    /// Builds a fresh `VerticalList` from live data, carrying forward this
    /// widget's persisted `selected`/`focused` state and wiring activation
    /// through to `self.on_activate_index` — see the module doc for why
    /// this is rebuilt on every call rather than cached. Each item's
    /// `with_icon` (set in [`Self::items`]) is what makes `draw_row` use
    /// `RowChip::Icon` instead of `CredentialListView`'s `RowChip::Letter`.
    fn build_list(&self) -> VerticalList {
        let callback = Rc::clone(&self.on_activate_index);
        VerticalList::new(self.items())
            .with_selected(self.selected.get())
            .with_focused(self.focused.get())
            .with_top_index(self.top.get())
            .on_activate_index(move |index| callback(index))
    }
}

impl Widget for HomeMenu {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    /// Always `true`: the Home menu's four rows are fixed and never
    /// empty, unlike `CredentialListView`'s store-dependent content.
    fn is_focusable(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Gained => {
                self.focused.set(true);
                Action::None
            }
            FocusEvent::Lost => {
                self.focused.set(false);
                Action::None
            }
            FocusEvent::Activated => self.build_list().on_focus(FocusEvent::Activated),
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        let mut list = self.build_list();
        let action = list.on_intent(intent);
        self.selected.set(list.selected_index());
        action
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let list = self.build_list();
        list.render(area, target)?;
        self.top.set(list.top_index());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_passkeys() -> Rc<RefCell<Passkeys>> {
        Rc::default()
    }

    fn store_with_status(apply: impl FnOnce(&mut VaultStore)) -> Rc<RefCell<VaultStore>> {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        apply(&mut store.borrow_mut());
        store
    }

    #[test]
    fn is_always_focusable() {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        let menu = HomeMenu::new(store, no_passkeys(), |_| Action::None);
        assert!(menu.is_focusable());
    }

    #[test]
    fn next_and_prev_move_selection_and_clamp_across_the_four_fixed_rows() {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        let mut menu = HomeMenu::new(store, no_passkeys(), |_| Action::None);

        menu.on_intent(NavIntent::Prev); // clamp below zero
        assert_eq!(menu.selected.get(), 0);

        menu.on_intent(NavIntent::Next);
        assert_eq!(menu.selected.get(), 1);
        menu.on_intent(NavIntent::Next);
        assert_eq!(menu.selected.get(), 2);
        menu.on_intent(NavIntent::Next);
        assert_eq!(menu.selected.get(), 3);
        menu.on_intent(NavIntent::Next); // clamp at the end
        assert_eq!(menu.selected.get(), 3);
    }

    #[test]
    fn activating_the_selected_row_invokes_the_callback_with_its_index_not_its_label() {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        let mut menu = HomeMenu::new(store, no_passkeys(), |index| {
            assert_eq!(index, 1, "activation must route on index, not row label text");
            Action::PopView
        });
        menu.on_intent(NavIntent::Next); // select "Passkeys" (index 1)
        let action = menu.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::PopView));
    }

    #[test]
    fn vault_sublabel_reflects_live_store_state_without_rebuilding_the_widget() {
        use crate::vault_item::VaultItem;
        use uuid::Uuid;

        let store = store_with_status(|_| {}); // no sync yet
        let menu = HomeMenu::new(Rc::clone(&store), no_passkeys(), |_| Action::None);
        assert_eq!(menu.vault_sublabel(), "Waiting for sync...");

        store.borrow_mut().apply_sync_ok(vec![]);
        assert_eq!(menu.vault_sublabel(), "0 credentials");

        store.borrow_mut().apply_sync_ok(vec![VaultItem {
            id: Uuid::new_v4(),
            name: "GitHub".to_string(),
            username: "octocat".to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }]);
        assert_eq!(menu.vault_sublabel(), "1 credential");

        store.borrow_mut().apply_sync_err("boom".to_string());
        assert_eq!(menu.vault_sublabel(), "Sync error");
    }

    #[test]
    fn passkeys_sublabel_counts_the_passkeys_live() {
        use crate::fido::test_support::FakeFido;
        use crate::fido::{PasskeyInfo, Source};

        let passkeys = no_passkeys();
        let menu = HomeMenu::new(Rc::new(RefCell::new(VaultStore::new())), Rc::clone(&passkeys), |_| Action::None);
        assert_eq!(menu.passkeys_sublabel(), "0 passkeys");

        let mut fido = FakeFido::default();
        for (count, label) in [(1, "1 passkey"), (2, "2 passkeys")] {
            fido.0.borrow_mut().device.push(PasskeyInfo {
                credential_id: vec![count],
                rp_id: "example.com".to_string(),
                user_name: None,
                user_display_name: None,
                source: Source::Device,
                created_seq: u64::from(count),
            });
            fido.0.borrow_mut().revision += 1;
            passkeys.borrow_mut().refresh(&mut fido);
            assert_eq!(menu.passkeys_sublabel(), label);
        }
    }
}
