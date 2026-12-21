//! `SettingsView`: the Settings screen's content widget (bead
//! `ai-bitwarden-hw-key-gty.15`, Uma's design) — a "Screen sleep" toggle
//! row, a "Clear all items" destructive-action row, a "Security key" row
//! (see `crate::security_view`), a "PIN cache" row (press for the next choice),
//! a "Bluetooth" toggle and a "Battery" row, rendered via the
//! chip-less [`MenuList`] vocabulary (bead `ai-bitwarden-hw-key-gty.13`),
//! not `VerticalList`'s two-line credential-row style.
//!
//! Mirrors [`crate::home_menu::HomeMenu`]'s "thin, live-state-aware
//! adapter over a reused list widget" shape exactly: every [`Widget`]
//! method here rebuilds a fresh [`MenuList`] from live data (via
//! [`Self::build_list`]) and delegates to it, then writes back whatever
//! `MenuList` mutated (`selected`) into this widget's own persisted
//! `Cell` state. Necessary for the same reason `HomeMenu` needs it:
//! `App::new` builds the `Navigator` (and this widget, once the Settings
//! row is first activated and this screen is pushed) and never rebuilds
//! it, so the toggle row's "On"/"Off" trailing label must be read fresh
//! from the live [`IdlePowerSetting`] cell on every render — a cached
//! snapshot would go stale the moment the toggle is pressed.
//!
//! This widget only ever *reads* the live `idle_power` cell (for the
//! toggle row's trailing label) — the actual mutation happens in the
//! `on_activate_index` callback `crate::app`'s `settings_screen` builds
//! this widget with (it captures its own `Rc<Cell<IdlePowerSetting>>`
//! clone and writes to it directly, plus flags the settings-dirty cell
//! `crate::run::run` persists from) — see that module's doc comment for
//! the full seam.

use std::cell::Cell;
use std::rc::Rc;

use embedded_graphics::prelude::Size;
use embedded_graphics::primitives::Rectangle;

use crate::battery::BatteryMonitor;
use crate::bluetooth::BluetoothSetting;
use crate::fido::{FidoError, FidoStatus, PinCache, PinRequest};
use crate::input::NavIntent;
use crate::power::IdlePowerSetting;
use crate::render::theme::palette;
use crate::render::{Action, ChromeContribution, FocusEvent, FrameBuffer565, MenuItem, MenuList, Widget};

const PIN_CACHE_ROW: usize = 3;
const BLUETOOTH_ROW: usize = 4;

/// What the "Bluetooth" row shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BluetoothState {
    pub setting: BluetoothSetting,
    /// The radio could not follow the setting; it will after a restart.
    pub needs_restart: bool,
}

/// The Settings screen's content widget. See the module doc for the full
/// design.
pub struct SettingsView {
    idle_power: Rc<Cell<IdlePowerSetting>>,
    battery: Rc<Cell<BatteryMonitor>>,
    bluetooth: Rc<Cell<BluetoothState>>,
    selected: Cell<usize>,
    /// The "PIN cache" setting, unknown until the security key has said.
    pin_cache: Option<PinCache>,
    /// The last change of it could not be saved.
    pin_cache_failed: bool,
    focused: Cell<bool>,
    on_activate_index: Rc<dyn Fn(usize) -> Action>,
}

impl SettingsView {
    #[must_use]
    pub fn new(idle_power: Rc<Cell<IdlePowerSetting>>, on_activate_index: impl Fn(usize) -> Action + 'static) -> Self {
        Self { idle_power, battery: Rc::default(), bluetooth: Rc::default(), selected: Cell::new(0), pin_cache: None, pin_cache_failed: false, focused: Cell::new(false), on_activate_index: Rc::new(on_activate_index) }
    }

    /// Where the "Battery" row reads its level from.
    #[must_use]
    pub fn with_battery(mut self, battery: Rc<Cell<BatteryMonitor>>) -> Self {
        self.battery = battery;
        self
    }

    /// Where the "Bluetooth" row reads its state from.
    #[must_use]
    pub fn with_bluetooth(mut self, bluetooth: Rc<Cell<BluetoothState>>) -> Self {
        self.bluetooth = bluetooth;
        self
    }

    fn bluetooth_item(&self) -> MenuItem {
        let state = self.bluetooth.get();
        let item = MenuItem::new("Bluetooth");
        match (state.needs_restart, state.setting.enabled) {
            (true, _) => item.with_trailing_label("After restart", palette::STATUS_WARNING),
            (false, true) => item.with_trailing_label("On", palette::BRAND_BRIGHT),
            (false, false) => item.with_trailing_label("Off", palette::TEXT_SECONDARY),
        }
    }

    /// The six fixed rows, with the toggle row's trailing "On"/"Off"
    /// label resolved live from `self.idle_power` on every call — never
    /// cached, for the same reason `HomeMenu::vault_sublabel` reads its
    /// store live (see the module doc).
    fn items(&self) -> Vec<MenuItem> {
        let (state_label, state_color) = if self.idle_power.get().enabled {
            ("On", palette::BRAND_BRIGHT)
        } else {
            ("Off", palette::TEXT_SECONDARY)
        };
        vec![
            MenuItem::new("Screen sleep").with_trailing_label(state_label, state_color),
            // Default `Trailing::Caret` (unchanged from `MenuItem::new`):
            // this is a "press to drill in" row, not a toggle.
            MenuItem::new("Clear all items"),
            MenuItem::new("Security key"),
            self.pin_cache_item(),
            self.bluetooth_item(),
            match self.battery.get().latest() {
                Some(r) => MenuItem::new("Battery").with_trailing_label(format!("{}%", r.percent), palette::TEXT_SECONDARY),
                None => MenuItem::new("Battery"),
            },
        ]
    }

    fn pin_cache_item(&self) -> MenuItem {
        let item = MenuItem::new("PIN cache");
        match self.pin_cache {
            _ if self.pin_cache_failed => item.with_trailing_label("Not saved", palette::STATUS_ERROR),
            None => item.with_no_trailing(),
            Some(PinCache::OFF) => item.with_trailing_label("Off", palette::TEXT_SECONDARY),
            Some(cache) => item.with_trailing_label(format!("{} min", cache.minutes()), palette::BRAND_BRIGHT),
        }
    }

    /// Builds a fresh `MenuList` from live data, carrying forward this
    /// widget's persisted `selected`/`focused` state and wiring activation
    /// through to `self.on_activate_index` — see the module doc for why
    /// this is rebuilt on every call rather than cached.
    fn build_list(&self) -> MenuList {
        let callback = Rc::clone(&self.on_activate_index);
        MenuList::new(self.items())
            .compact()
            .with_selected(self.selected.get())
            .with_focused(self.focused.get())
            .on_activate_index(move |index| callback(index))
    }
}

impl Widget for SettingsView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    /// Always `true`: the Settings rows are fixed and never empty,
    /// mirroring `HomeMenu::is_focusable`.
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
            FocusEvent::Activated if self.selected.get() == PIN_CACHE_ROW => {
                self.pin_cache_failed = false;
                self.pin_cache.map_or(Action::None, |cache| Action::Pin(PinRequest::SetPinCache(cache.next())))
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

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), std::convert::Infallible> {
        self.build_list().render(area, target)
    }

    fn wants_fido_status(&self) -> bool {
        true
    }

    fn on_fido_status(&mut self, status: &FidoStatus, _now: std::time::Instant) -> bool {
        self.pin_cache.replace(status.pin_cache) != Some(status.pin_cache)
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        self.pin_cache_failed = result.is_err();
        Action::None
    }

    /// Per-focus hint text (Uma's design, bead `ai-bitwarden-hw-key-gty.15`):
    /// "Screen sleep" (a toggle) reads "...Press to toggle...", "Clear all
    /// items" (a destructive action) reads "...Press to open..." -- the
    /// same row-position-dependent legend `credential_detail_view`'s
    /// Autofill/field rows already vary by focus, applied here to the two
    /// fixed Settings rows.
    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let hint = match self.selected.get() {
            0 | PIN_CACHE_ROW | BLUETOOTH_ROW => "Rotate to move - Press to toggle - Hold: back",
            _ => "Rotate to move - Press to open - Hold: back",
        };
        Some(ChromeContribution { hint: Some(hint.to_string()), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(enabled: bool, on_activate_index: impl Fn(usize) -> Action + 'static) -> SettingsView {
        SettingsView::new(Rc::new(Cell::new(IdlePowerSetting { enabled })), on_activate_index)
    }

    #[test]
    fn is_always_focusable() {
        let settings = view(true, |_| Action::None);
        assert!(settings.is_focusable());
    }

    #[test]
    fn next_and_prev_move_selection_and_clamp_across_the_six_fixed_rows() {
        let mut settings = view(true, |_| Action::None);
        settings.on_intent(NavIntent::Prev); // clamp below zero
        assert_eq!(settings.selected.get(), 0);

        settings.on_intent(NavIntent::Next);
        assert_eq!(settings.selected.get(), 1);
        settings.on_intent(NavIntent::Next);
        settings.on_intent(NavIntent::Next);
        settings.on_intent(NavIntent::Next);
        settings.on_intent(NavIntent::Next);
        settings.on_intent(NavIntent::Next); // clamp at the end
        assert_eq!(settings.selected.get(), 5);
    }

    #[test]
    fn activating_the_selected_row_invokes_the_callback_with_its_index_not_its_label() {
        let mut settings = view(true, |index| {
            assert_eq!(index, 1, "activation must route on index, not row label text");
            Action::PopView
        });
        settings.on_intent(NavIntent::Next); // select "Clear all items" (index 1)
        let action = settings.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::PopView));
    }

    #[test]
    fn toggle_row_trailing_label_reflects_the_live_idle_power_cell_without_rebuilding_the_widget() {
        let idle_power = Rc::new(Cell::new(IdlePowerSetting { enabled: true }));
        let settings = SettingsView::new(Rc::clone(&idle_power), |_| Action::None);

        let mut fb_on = FrameBuffer565::new(320, 100);
        let area = Rectangle::new(embedded_graphics::prelude::Point::new(0, 0), Size::new(320, 100));
        settings.render(area, &mut fb_on).unwrap();
        let on_has_brand_bright = fb_on.pixels().any(|p| p.1 == palette::BRAND_BRIGHT);
        assert!(on_has_brand_bright, "enabled=true must render the toggle's trailing label in BRAND_BRIGHT");

        // Flip the cell directly (simulating the toggle callback's write,
        // which lives in `crate::app::settings_screen`, not here) --
        // `settings` itself is never rebuilt, only re-rendered, proving the
        // live read.
        idle_power.set(IdlePowerSetting { enabled: false });
        let mut fb_off = FrameBuffer565::new(320, 100);
        settings.render(area, &mut fb_off).unwrap();
        let off_has_brand_bright = fb_off.pixels().any(|p| p.1 == palette::BRAND_BRIGHT);
        assert!(!off_has_brand_bright, "enabled=false must no longer render the trailing label in BRAND_BRIGHT");
    }

    #[test]
    fn chrome_hint_mentions_toggle_when_screen_sleep_is_focused_and_open_when_clear_all_items_is() {
        let mut settings = view(true, |_| Action::None);

        let hint_row0 = settings.chrome_contribution().and_then(|c| c.hint).expect("row 0 must contribute a hint");
        assert!(hint_row0.contains("toggle"), "Screen sleep's hint must mention toggling, got: {hint_row0:?}");

        settings.on_intent(NavIntent::Next); // Screen sleep -> Clear all items
        let hint_row1 = settings.chrome_contribution().and_then(|c| c.hint).expect("row 1 must contribute a hint");
        assert!(hint_row1.contains("open"), "Clear all items' hint must mention opening, got: {hint_row1:?}");
        assert!(!hint_row1.contains("toggle"), "the destructive row's hint must not carry over the toggle row's wording");
    }
}
