//! The Passkeys screens: the list, one passkey's details, and the confirm
//! before deleting it.
//!
//! Viewing needs no PIN. Deleting is offered for device passkeys only (a vault
//! passkey would come back with the next sync) and takes the PIN, then a
//! confirm. The screens read the shared [`Passkeys`] live; `crate::run::run`
//! keeps it current through [`crate::app::App::refresh_passkeys`].

// Same rationale as `crate::render`: `Point`/`Size` coordinate math.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::rc::Rc;

use embedded_graphics::draw_target::{DrawTarget, DrawTargetExt};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Size};
use embedded_graphics::primitives::Rectangle;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::FontRenderer;

use crate::fido::{FidoError, FidoLink, FidoStatus, PasskeyInfo, PinRequest, PinRng, Source, PinCache};
use crate::fido_request_view::{
    draw_badge, draw_text, site_font, truncate_left, truncate_right, visible_name, visible_rp_id,
};
use crate::input::NavIntent;
use crate::pin_entry::{pin_entry_screen, PinEntryView};
use crate::render::list::{name_top_offset, reconcile_top_index, username_top_offset};
use crate::render::menu::{self, Trailing};
use crate::render::theme::{self, font, palette};
use crate::render::{
    Action, ChromeContribution, ConfirmView, FocusEvent, FrameBuffer565, MenuItem, MessageView,
    Screen, Widget, ROW_HEIGHT,
};

const SIDE_MARGIN: i32 = 10;
/// Room at the right of a list row for the badge.
const BADGE_SPACE: i32 = 62;
const HINT_LIST: &str = "Rotate - Press to open - Hold: back";
const HINT_DEVICE: &str = "Press to delete - Hold: back";
const HINT_BACK: &str = "Hold: back";

/// The security key's passkeys as last read, sorted by relying party.
#[derive(Default)]
pub struct Passkeys {
    list: Vec<PasskeyInfo>,
    revision: Option<u64>,
    rng: Option<PinRng>,
}

impl Passkeys {
    /// Reads the passkeys again if they may have changed. Returns whether they
    /// did.
    pub fn refresh(&mut self, fido: &mut impl FidoLink) -> bool {
        let revision = fido.credentials_revision();
        if self.revision == Some(revision) {
            return false;
        }
        self.revision = Some(revision);
        if self.rng.is_none() {
            self.rng = fido.pin_rng();
        }
        let mut list = fido.list_credentials();
        list.sort_by(|a, b| {
            (&a.rp_id, &a.user_name, a.created_seq).cmp(&(&b.rp_id, &b.user_name, b.created_seq))
        });
        let changed = list != self.list;
        self.list = list;
        changed
    }

    /// The security key's randomness; `None` until a platform with a security
    /// key has been read.
    pub(crate) fn rng(&self) -> Option<PinRng> {
        self.rng.clone()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    fn position(&self, key: &Key) -> Option<usize> {
        self.list
            .iter()
            .position(|passkey| Key::of(passkey) == *key)
    }
}

/// Which passkey a screen is about. A device passkey and its vault copy share
/// the credential ID, and nothing stops two relying parties' vault passkeys
/// from sharing one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    rp_id: String,
    credential_id: Vec<u8>,
    device: bool,
}

impl Key {
    fn of(passkey: &PasskeyInfo) -> Self {
        Self {
            rp_id: passkey.rp_id.clone(),
            credential_id: passkey.credential_id.clone(),
            device: passkey.source == Source::Device,
        }
    }
}

fn user_of(name: Option<&str>) -> String {
    name.map_or_else(|| "-".to_owned(), visible_name)
}

/// Draws one line from its left edge, `y` being its top.
fn line<D>(renderer: &FontRenderer, text: &str, at: Point, color: Rgb565, target: &mut D)
where
    D: DrawTarget<Color = Rgb565, Error = Infallible>,
{
    let _ = renderer.render_aligned(
        text,
        at,
        VerticalPosition::Top,
        HorizontalAlignment::Left,
        FontColor::Transparent(color),
        target,
    );
}

/// The list of all passkeys.
pub struct PasskeyListView {
    passkeys: Rc<RefCell<Passkeys>>,
    /// The selected passkey, so a change to the list does not move the
    /// selection to another one.
    selected: RefCell<Option<Key>>,
    /// Where the selection was, for when its passkey is gone.
    last_index: Cell<usize>,
    top: Cell<usize>,
}

impl PasskeyListView {
    #[must_use]
    pub fn new(passkeys: Rc<RefCell<Passkeys>>) -> Self {
        Self {
            passkeys,
            selected: RefCell::new(None),
            last_index: Cell::new(0),
            top: Cell::new(0),
        }
    }

    /// The selected row of a non-empty list.
    fn index(&self, passkeys: &Passkeys) -> usize {
        let index = self
            .selected
            .borrow()
            .as_ref()
            .and_then(|key| passkeys.position(key))
            .unwrap_or_else(|| self.last_index.get().min(passkeys.len().saturating_sub(1)));
        self.last_index.set(index);
        *self.selected.borrow_mut() = passkeys.list.get(index).map(Key::of);
        index
    }

    fn move_by(&mut self, delta: isize) {
        let passkeys = self.passkeys.borrow();
        if passkeys.is_empty() {
            return;
        }
        let index = self
            .index(&passkeys)
            .saturating_add_signed(delta)
            .min(passkeys.len() - 1);
        self.last_index.set(index);
        *self.selected.borrow_mut() = Some(Key::of(&passkeys.list[index]));
    }

    fn open(&self) -> Action {
        let passkeys = self.passkeys.borrow();
        if passkeys.is_empty() {
            return Action::None;
        }
        let key = Key::of(&passkeys.list[self.index(&passkeys)]);
        let shared = Rc::clone(&self.passkeys);
        Action::PushView(Box::new(move || passkey_detail_screen(shared, key)))
    }
}

impl Widget for PasskeyListView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let passkeys = self.passkeys.borrow();
        if passkeys.is_empty() {
            return MessageView::new("No passkeys").render(area, target);
        }
        let selected = self.index(&passkeys);
        let visible = (area.size.height / ROW_HEIGHT).max(1) as usize;
        let top = reconcile_top_index(self.top.get(), selected, visible, passkeys.len());
        self.top.set(top);

        let mut clipped = target.clipped(&area);
        let width = (area.size.width as i32 - SIDE_MARGIN - BADGE_SPACE).max(0) as u32;
        for (index, passkey) in passkeys.list.iter().enumerate().skip(top) {
            let y = area.top_left.y + (index - top) as i32 * ROW_HEIGHT as i32;
            if y >= area.top_left.y + area.size.height as i32 {
                break;
            }
            let row = Rectangle::new(
                Point::new(area.top_left.x, y),
                Size::new(area.size.width, ROW_HEIGHT),
            );
            if index == selected {
                theme::draw_selection(row, &mut clipped)?;
            }
            let x = row.top_left.x + SIDE_MARGIN;
            let name = font::name().with_ignore_unknown_chars(true);
            line(
                &name,
                &truncate_left(&name, &visible_rp_id(&passkey.rp_id), width),
                Point::new(x, y + name_top_offset()),
                palette::TEXT_PRIMARY,
                &mut clipped,
            );
            let user = font::username().with_ignore_unknown_chars(true);
            line(
                &user,
                &truncate_right(&user, &user_of(passkey.user_name.as_deref()), width),
                Point::new(x, y + username_top_offset()),
                palette::TEXT_SECONDARY,
                &mut clipped,
            );
            let badge = Point::new(
                row.top_left.x + row.size.width as i32 - BADGE_SPACE / 2,
                y + ROW_HEIGHT as i32 / 2,
            );
            draw_badge(&passkey.source, badge, &mut clipped)?;
        }
        Ok(())
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => self.open(),
            _ => Action::None,
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Next => self.move_by(1),
            NavIntent::Prev => self.move_by(-1),
            NavIntent::NextN(n) => self.move_by(isize::try_from(n).unwrap_or(isize::MAX)),
            NavIntent::Activate | NavIntent::Back => {}
        }
        Action::None
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let passkeys = self.passkeys.borrow();
        let readout = (!passkeys.is_empty())
            .then(|| format!("{} / {}", self.index(&passkeys) + 1, passkeys.len()));
        Some(ChromeContribution {
            readout,
            hint: passkeys.is_empty().then(|| HINT_BACK.to_owned()),
            ..ChromeContribution::default()
        })
    }
}

/// The screen holding the [`PasskeyListView`].
#[must_use]
pub fn passkey_list_screen(passkeys: Rc<RefCell<Passkeys>>) -> Screen {
    let view = PasskeyListView::new(passkeys);
    Screen::new("Passkeys", vec![Box::new(view)]).with_hint(HINT_LIST)
}

/// One passkey, and for a device passkey the way to delete it.
struct PasskeyDetailView {
    passkeys: Rc<RefCell<Passkeys>>,
    key: Key,
    /// Unknown until the security key has said.
    pin_set: Option<bool>,
}

impl PasskeyDetailView {
    fn delete(&self) -> Action {
        if !self.key.device {
            return Action::None;
        }
        match self.pin_set {
            None => Action::None,
            Some(false) => Action::PushView(Box::new(no_pin_screen)),
            Some(true) => {
                let passkeys = self.passkeys.borrow();
                let (Some(rng), Some(index)) = (passkeys.rng.clone(), passkeys.position(&self.key))
                else {
                    return Action::None;
                };
                let passkey = passkeys.list[index].clone();
                let credential_id = self.key.credential_id.clone();
                Action::PushView(Box::new(move || {
                    pin_entry_screen(PinEntryView::verify(rng, move |pin| {
                        Action::ReplaceView(Box::new(move || {
                            delete_confirm_screen(credential_id, &passkey, pin)
                        }))
                    }))
                }))
            }
        }
    }
}

impl Widget for PasskeyDetailView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let passkeys = self.passkeys.borrow();
        // Gone: `poll_action` leaves on this same frame's tick.
        let Some(passkey) = passkeys.position(&self.key).map(|at| &passkeys.list[at]) else {
            return Ok(());
        };
        let mut clipped = target.clipped(&area);
        let width = (area.size.width as i32 - 2 * SIDE_MARGIN).max(0) as u32;
        let x = area.top_left.x + SIDE_MARGIN;
        let at = |y: i32| Point::new(x, area.top_left.y + y);

        let site = site_font();
        line(
            &site,
            &truncate_left(&site, &visible_rp_id(&passkey.rp_id), width),
            at(6),
            palette::TEXT_PRIMARY,
            &mut clipped,
        );
        let value = font::value().with_ignore_unknown_chars(true);
        for (label, name, y) in [
            ("User", &passkey.user_name, 32),
            ("Name", &passkey.user_display_name, 54),
        ] {
            let text = format!("{label}: {}", user_of(name.as_deref()));
            line(
                &value,
                &truncate_right(&value, &text, width),
                at(y),
                palette::TEXT_SECONDARY,
                &mut clipped,
            );
        }

        draw_badge(&passkey.source, at(87) + Point::new(26, 0), &mut clipped)?;
        if self.key.device {
            draw_text(
                &value,
                &format!("Created #{}", passkey.created_seq),
                at(87) + Point::new(62, 0),
                HorizontalAlignment::Left,
                palette::TEXT_SECONDARY,
                &mut clipped,
            );
            let height = menu::row_height();
            let row = Rectangle::new(
                Point::new(
                    area.top_left.x,
                    area.top_left.y + area.size.height.saturating_sub(height) as i32,
                ),
                Size::new(area.size.width, height),
            );
            menu::draw_row(
                &mut clipped,
                row,
                "Delete",
                palette::STATUS_ERROR,
                &font::value(),
                true,
                Trailing::Caret,
            )?;
        } else {
            draw_text(
                &value,
                "Managed in Bitwarden",
                at(87) + Point::new(62, 0),
                HorizontalAlignment::Left,
                palette::TEXT_PRIMARY,
                &mut clipped,
            );
        }
        Ok(())
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => self.delete(),
            _ => Action::None,
        }
    }

    fn poll_action(&mut self) -> Action {
        if self.passkeys.borrow().position(&self.key).is_none() {
            Action::PopView
        } else {
            Action::None
        }
    }

    fn wants_fido_status(&self) -> bool {
        self.key.device
    }

    fn on_fido_status(&mut self, status: &FidoStatus, _now: std::time::Instant) -> bool {
        self.pin_set = Some(status.pin_set);
        false
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let hint = if self.key.device {
            HINT_DEVICE
        } else {
            HINT_BACK
        };
        Some(ChromeContribution {
            hint: Some(hint.to_owned()),
            ..ChromeContribution::default()
        })
    }
}

fn passkey_detail_screen(passkeys: Rc<RefCell<Passkeys>>, key: Key) -> Screen {
    let view = PasskeyDetailView {
        passkeys,
        key,
        pin_set: None,
    };
    Screen::new("Passkey", vec![Box::new(view)]).with_hint(HINT_BACK)
}

fn no_pin_screen() -> Screen {
    let view = MessageView::new("No PIN set").with_subline("Deleting a passkey needs a PIN");
    Screen::new("Passkey", vec![Box::new(view)]).with_hint(HINT_BACK)
}

/// How long the delete confirmation keeps the PIN with the PIN cache off.
const UNCACHED_PIN_HELD: std::time::Duration = std::time::Duration::from_secs(60);

/// "Delete passkey?", holding the PIN that was just accepted.
struct DeleteConfirmView {
    view: ConfirmView,
    /// Taken by the delete, dropped on sleep and when its time is up.
    pin: Rc<RefCell<Option<String>>>,
    waiting: bool,
    /// The delete was refused and the screen says so, which needs no PIN.
    refused: bool,
    /// When the security key was first heard from.
    opened: Option<std::time::Instant>,
}

impl Widget for DeleteConfirmView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        self.view.render(area, target)
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        let action = self.view.on_focus(event);
        if matches!(action, Action::Pin(_)) {
            self.waiting = true;
        }
        action
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        self.view.on_intent(intent)
    }

    fn on_sleep(&mut self) {
        self.pin.borrow_mut().take();
        self.refused = false;
    }

    fn wants_fido_status(&self) -> bool {
        true
    }

    /// The PIN is held no longer than the unlock window it opened, with or
    /// without screen sleep. With the PIN cache off there is no window, and
    /// [`UNCACHED_PIN_HELD`] bounds it instead.
    fn on_fido_status(&mut self, status: &FidoStatus, now: std::time::Instant) -> bool {
        let opened = *self.opened.get_or_insert(now);
        let expired = if status.pin_cache == PinCache::OFF {
            now.saturating_duration_since(opened) >= UNCACHED_PIN_HELD
        } else {
            !status.pin_unlocked
        };
        if expired {
            self.pin.borrow_mut().take();
        }
        false
    }

    /// Without the PIN there is nothing left to confirm: whoever is here now
    /// may not be who entered it.
    fn poll_action(&mut self) -> Action {
        if self.pin.borrow().is_none() && !self.waiting && !self.refused {
            Action::PopView
        } else {
            Action::None
        }
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        if !std::mem::take(&mut self.waiting) {
            return Action::None;
        }
        match result {
            Ok(()) => Action::PopView,
            Err(error) => {
                // Stays until dismissed.
                self.refused = true;
                self.view = ConfirmView::new("Not deleted", vec![MenuItem::new("Back")])
                    .with_subline(error.to_string())
                    .on_activate_index(|_| Action::PopView);
                let _ = self.view.on_focus(FocusEvent::Gained);
                Action::None
            }
        }
    }
}

fn delete_confirm_screen(credential_id: Vec<u8>, passkey: &PasskeyInfo, pin: String) -> Screen {
    let pin = Rc::new(RefCell::new(Some(pin)));
    let taken = Rc::clone(&pin);
    let small = font::username().with_ignore_unknown_chars(true);
    let site = truncate_left(&small, &visible_rp_id(&passkey.rp_id), 300);
    let user = truncate_right(&small, &user_of(passkey.user_name.as_deref()), 300);
    let view = ConfirmView::new(
        "Delete passkey?",
        vec![
            MenuItem::new("Cancel"),
            MenuItem::new("Delete passkey").with_label_color(palette::STATUS_ERROR),
        ],
    )
    .with_subline(site)
    .with_subline(user)
    .on_activate_index(move |index| match index {
        0 => Action::PopView,
        _ => taken.borrow_mut().take().map_or(Action::None, |pin| {
            Action::Pin(PinRequest::Delete {
                credential_id: credential_id.clone(),
                pin,
            })
        }),
    });
    let view = DeleteConfirmView {
        view,
        pin,
        waiting: false,
        refused: false,
        opened: None,
    };
    Screen::new("Passkey", vec![Box::new(view)]).with_hint("Press to select - Hold: cancel")
}

#[cfg(test)]
mod tests;
