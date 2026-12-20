//! The Settings "Security key" screens: set or change the PIN, the tries left,
//! the NFC switch, and the factory reset behind a 2 s hold.
//!
//! Like the other security key screens these cannot call
//! [`crate::fido::FidoLink`]: they emit [`Action::Pin`] and hear back through
//! [`Widget::on_fido_result`] and [`Widget::on_fido_status`].

// Same rationale as `crate::render`: `Point`/`Size` coordinate math.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::rc::Rc;
use std::time::{Duration, Instant};

use embedded_graphics::draw_target::DrawTargetExt;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::Drawable;
use u8g2_fonts::types::HorizontalAlignment;

use crate::fido::{FidoError, FidoStatus, PinRequest, PinRng};
use crate::fido_request_view::draw_text;
use crate::input::NavIntent;
use crate::passkeys_view::Passkeys;
use crate::pin_entry::{pin_entry_screen, PinEntryView};
use crate::render::theme::{font, palette};
use crate::render::{
    Action, ChromeContribution, FocusEvent, FrameBuffer565, MenuItem, MenuList, MessageView,
    Screen, Widget,
};

/// How long the button has to be held to reset.
pub const RESET_HOLD: Duration = Duration::from_secs(2);
/// How long after a release the click or long press it produces can still
/// arrive.
const RELEASE_SETTLE: Duration = Duration::from_millis(500);
/// Ticks further apart than this did not watch the whole hold.
const TICK_GAP: Duration = Duration::from_millis(500);

const TITLE: &str = "Security key";
const HEADER_HEIGHT: u32 = 24;
const BAR_WIDTH: u32 = 280;
const BAR_HEIGHT: u32 = 12;
const HINT_BACK: &str = "Hold: back";

/// The "Security key" screen: tries left above three rows.
struct SecurityView {
    rng: PinRng,
    button_held: Rc<Cell<Option<bool>>>,
    /// Unknown until the security key has said.
    status: Option<FidoStatus>,
    selected: usize,
    focused: bool,
    /// The NFC switch could not be saved.
    nfc_failed: bool,
}

impl SecurityView {
    fn list(&self) -> MenuList {
        let status = self.status.unwrap_or_default();
        let pin = if status.pin_set { "Change PIN" } else { "Set PIN" };
        let (nfc, color) = if status.nfc_enabled {
            ("On", palette::BRAND_BRIGHT)
        } else {
            ("Off", palette::TEXT_SECONDARY)
        };
        MenuList::new(vec![
            MenuItem::new(pin),
            MenuItem::new("NFC").with_trailing_label(nfc, color),
            MenuItem::new("Reset security key").with_label_color(palette::STATUS_ERROR),
        ])
        .with_selected(self.selected)
        .with_focused(self.focused)
    }

    fn activate(&mut self) -> Action {
        let Some(status) = self.status else {
            return Action::None;
        };
        let rng = Rc::clone(&self.rng);
        match self.selected {
            0 if status.pin_set => Action::PushView(Box::new(move || {
                pin_entry_screen(PinEntryView::change(rng, |_| {
                    Action::ReplaceView(Box::new(|| message_screen("PIN changed")))
                }))
            })),
            0 => Action::PushView(Box::new(move || {
                pin_entry_screen(PinEntryView::set_new(rng, |_| {
                    Action::ReplaceView(Box::new(|| message_screen("PIN set")))
                }))
            })),
            1 => {
                self.nfc_failed = false;
                Action::Pin(PinRequest::SetNfc(!status.nfc_enabled))
            }
            _ => {
                let held = Rc::clone(&self.button_held);
                Action::PushView(Box::new(move || reset_screen(held)))
            }
        }
    }

    fn header(&self) -> (String, embedded_graphics::pixelcolor::Rgb565) {
        match self.status {
            _ if self.nfc_failed => ("Could not save the NFC setting".into(), palette::STATUS_ERROR),
            None => (String::new(), palette::TEXT_SECONDARY),
            Some(s) if s.pin_locked => (
                "PIN tries left: 0 - locked".into(),
                palette::STATUS_ERROR,
            ),
            Some(s) => (
                format!("PIN tries left: {}", s.pin_retries_left),
                palette::TEXT_SECONDARY,
            ),
        }
    }
}

impl Widget for SecurityView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let (text, color) = self.header();
        let mut clipped = target.clipped(&area);
        draw_text(
            &font::username(),
            &text,
            area.top_left + Point::new(area.size.width as i32 / 2, HEADER_HEIGHT as i32 / 2),
            HorizontalAlignment::Center,
            color,
            &mut clipped,
        );
        let rows = Rectangle::new(
            area.top_left + Point::new(0, HEADER_HEIGHT as i32),
            Size::new(area.size.width, area.size.height.saturating_sub(HEADER_HEIGHT)),
        );
        self.list().render(rows, target)
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Gained => self.focused = true,
            FocusEvent::Lost => self.focused = false,
            FocusEvent::Activated => return self.activate(),
        }
        Action::None
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        let mut list = self.list();
        let action = list.on_intent(intent);
        self.selected = list.selected_index();
        action
    }

    fn wants_fido_status(&self) -> bool {
        true
    }

    fn on_fido_status(&mut self, status: &FidoStatus, _now: Instant) -> bool {
        // Only what is shown; the cooldown counts down every frame.
        let shown = |s: FidoStatus| (s.pin_set, s.pin_locked, s.pin_retries_left, s.nfc_enabled);
        let changed = self.status.map(shown) != Some(shown(*status));
        self.status = Some(*status);
        changed
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        self.nfc_failed = result.is_err();
        Action::None
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let verb = if self.selected == 1 { "toggle" } else { "open" };
        Some(ChromeContribution {
            hint: Some(format!("Rotate - Press to {verb} - Hold: back")),
            ..ChromeContribution::default()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reset {
    /// The button has not been seen up on this screen yet.
    Unarmed,
    Ready,
    Holding {
        since: Instant,
        last: Instant,
    },
    /// Let go too early; leaves once the release has settled.
    Cancelled {
        at: Option<Instant>,
    },
    /// The reset was asked for.
    Resetting {
        sent: bool,
    },
    Done {
        ok: bool,
        released: Option<Instant>,
        /// The hold's own release is over: a press or long press dismisses.
        settled: bool,
    },
}

/// "Reset security key?": the fill bar of a 2 s hold.
struct ResetView {
    button_held: Rc<Cell<Option<bool>>>,
    state: Reset,
    /// Pixels of the bar filled.
    fill: u32,
}

impl ResetView {
    /// A click or long press. On the device either only arrives after the
    /// release, so none that arrives while the button is down means anything.
    fn dismiss(&self) -> Action {
        match self.state {
            _ if self.button_held.get() == Some(true) => Action::None,
            Reset::Resetting { .. } | Reset::Done { settled: false, .. } => Action::None,
            _ => Action::PopView,
        }
    }

    fn advance(&self, now: Instant) -> Reset {
        let held = self.button_held.get();
        let down = held == Some(true);
        let up = held == Some(false);
        match self.state {
            Reset::Unarmed if up => Reset::Ready,
            Reset::Ready if down => Reset::Holding {
                since: now,
                last: now,
            },
            // Not watching any more: only a real release arms it again.
            Reset::Ready | Reset::Holding { .. } if held.is_none() => Reset::Unarmed,
            Reset::Holding { .. } if up => Reset::Cancelled { at: Some(now) },
            Reset::Holding { last, .. } if now.saturating_duration_since(last) > TICK_GAP => {
                Reset::Unarmed
            }
            Reset::Holding { since, .. } if now.saturating_duration_since(since) >= RESET_HOLD => {
                Reset::Resetting { sent: false }
            }
            Reset::Holding { since, .. } => Reset::Holding { since, last: now },
            Reset::Done { ok, released, .. } => {
                let released = up.then(|| released.unwrap_or(now));
                Reset::Done {
                    ok,
                    released,
                    settled: released
                        .is_some_and(|at| now.saturating_duration_since(at) >= RELEASE_SETTLE),
                }
            }
            Reset::Cancelled { at: Some(at) }
                if now.saturating_duration_since(at) >= RELEASE_SETTLE =>
            {
                Reset::Cancelled { at: None }
            }
            state => state,
        }
    }
}

impl Widget for ResetView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let at = |y: i32| Point::new(center_x, area.top_left.y + y);
        let mut clipped = target.clipped(&area);
        let mut line = |renderer: &u8g2_fonts::FontRenderer, text: &str, y, color| {
            draw_text(renderer, text, at(y), HorizontalAlignment::Center, color, &mut clipped);
        };
        let (headline, subline) = match self.state {
            Reset::Done { ok: true, .. } => ("Security key reset", "Passkeys and PIN removed"),
            Reset::Done { ok: false, .. } => ("Reset failed", "Try again"),
            Reset::Cancelled { .. } => ("Reset cancelled", "Nothing was removed"),
            _ => ("Reset security key?", "Removes device passkeys and the PIN"),
        };
        line(&font::name(), headline, 24, palette::TEXT_PRIMARY);
        line(&font::username(), subline, 50, palette::TEXT_SECONDARY);
        if matches!(self.state, Reset::Done { .. } | Reset::Cancelled { .. }) {
            return Ok(());
        }
        line(&font::username(), "Vault items are kept", 68, palette::TEXT_SECONDARY);

        let bar = Rectangle::new(
            at(92) - Point::new(BAR_WIDTH as i32 / 2, 0),
            Size::new(BAR_WIDTH, BAR_HEIGHT),
        );
        bar.into_styled(PrimitiveStyle::with_fill(palette::SURFACE_ELEVATED))
            .draw(target)?;
        Rectangle::new(bar.top_left, Size::new(self.fill, BAR_HEIGHT))
            .into_styled(PrimitiveStyle::with_fill(palette::STATUS_ERROR))
            .draw(target)
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn captures_back(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => self.dismiss(),
            _ => Action::None,
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Back => self.dismiss(),
            _ => Action::None,
        }
    }

    fn tick(&mut self, now: Instant) -> bool {
        let next = self.advance(now);
        let fill = match next {
            Reset::Holding { since, .. } => {
                let held = now.saturating_duration_since(since).as_millis();
                (held * u128::from(BAR_WIDTH) / RESET_HOLD.as_millis()) as u32
            }
            Reset::Resetting { .. } => BAR_WIDTH,
            _ => 0,
        };
        let screen = std::mem::discriminant(&self.state) != std::mem::discriminant(&next);
        self.state = next;
        std::mem::replace(&mut self.fill, fill) != fill || screen
    }

    fn poll_action(&mut self) -> Action {
        match self.state {
            Reset::Resetting { sent: false } => {
                self.state = Reset::Resetting { sent: true };
                Action::Pin(PinRequest::FactoryReset)
            }
            Reset::Cancelled { at: None } => Action::PopView,
            _ => Action::None,
        }
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        if matches!(self.state, Reset::Resetting { .. }) {
            self.state = Reset::Done {
                ok: result.is_ok(),
                released: None,
                settled: false,
            };
        }
        Action::None
    }

    /// Whoever wakes the display may not be who opened this.
    fn on_sleep(&mut self) {
        if !matches!(self.state, Reset::Done { .. } | Reset::Resetting { .. }) {
            self.state = Reset::Cancelled { at: None };
            self.fill = 0;
        }
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let hint = match self.state {
            Reset::Done { .. } => "Press to go back",
            Reset::Cancelled { .. } => "",
            _ => "Hold 2 s to reset - Tap: cancel",
        };
        Some(ChromeContribution {
            hint: Some(hint.to_owned()),
            ..ChromeContribution::default()
        })
    }
}

fn reset_screen(button_held: Rc<Cell<Option<bool>>>) -> Screen {
    let view = ResetView {
        button_held,
        state: Reset::Unarmed,
        fill: 0,
    };
    Screen::new(TITLE, vec![Box::new(view)])
}

fn message_screen(message: &str) -> Screen {
    let view = MessageView::new(message);
    Screen::new(TITLE, vec![Box::new(view)]).with_hint(HINT_BACK)
}

/// The "Security key" screen, or why there is none.
pub(crate) fn security_screen(
    passkeys: &Rc<RefCell<Passkeys>>,
    button_held: Rc<Cell<Option<bool>>>,
) -> Screen {
    let Some(rng) = passkeys.borrow().rng() else {
        return message_screen("Not available yet");
    };
    let view = SecurityView {
        rng,
        button_held,
        status: None,
        selected: 0,
        focused: false,
        nfc_failed: false,
    };
    Screen::new(TITLE, vec![Box::new(view)])
}

#[cfg(test)]
mod tests;
