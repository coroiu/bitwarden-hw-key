//! PIN entry with the rotary encoder: a digit wheel and the flows built on it
//! (approve a request, verify, set a new PIN, change it).
//!
//! The view never checks a PIN itself and cannot call [`crate::fido::FidoLink`]:
//! it emits [`Action::Pin`] (or, for a request, [`Action::Answer`]), and the
//! run loop hands the outcome back through [`Widget::on_fido_result`] and the
//! PIN state through [`Widget::on_fido_status`]. While an outcome is
//! outstanding input is ignored, so one press can never cost two retries.
//!
//! - rotate: `0`-`9`, then Delete, then Confirm (only the last two once
//!   [`MAX_PIN_LEN`] digits are in);
//! - press: take the selection; Confirm works from [`MIN_PIN_LEN`] digits;
//! - long-press: cancel, also while input is otherwise ignored.
//!
//! After a press the wheel stays where it is: on the digit just taken, or on
//! Delete while there is something left to delete. Two exceptions: the eighth
//! digit moves it to Confirm, and deleting the only digit starts over at a
//! random one.
//!
//! The first position of every entry (a new step, or a restart after a
//! mismatch, a wrong PIN, a cooldown or sleep) is a random digit, but that
//! does not protect the PIN from someone who counts every detent and its
//! direction without seeing the screen. Confirm has a fixed place on the
//! wheel, so the turn to it gives the last digit of a PIN of 4 to 7 digits,
//! and the turns between digits then give all the others. (An 8-digit PIN
//! moves to Confirm by itself, which leaves ten candidates.) Hardening
//! against this is deferred.

// Same rationale as `crate::render`: `Point`/`Size` coordinate math.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::convert::Infallible;
use std::time::{Duration, Instant};

use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    Circle, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, RoundedRectangle,
};
use embedded_graphics::{pixelcolor::Rgb565, Drawable};
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use crate::fido::{
    FidoError, FidoStatus, PinError, PinRequest, PinRng, PromptAnswer, MAX_PIN_LEN, MIN_PIN_LEN,
};
use crate::input::NavIntent;
use crate::render::theme::{font, icon, palette};
use crate::render::{
    Action, ChromeContribution, FocusEvent, FrameBuffer565, MessageView, Screen, Widget,
};

const DELETE: u8 = 10;
const CONFIRM: u8 = 11;
/// Positions on the wheel: ten digits, Delete, Confirm.
const WHEEL: u8 = 12;

const HINT_ENTRY: &str = "Turn: choose - Press: select - Hold: cancel";
const HINT_COOLDOWN: &str = "Hold: cancel";
const HINT_LOCKED: &str = "Hold: back";
const MISMATCH: &str = "PINs do not match - try again";

/// Called once the PIN the flow ends with has been accepted, with that PIN.
type OnDone = Box<dyn FnOnce(String) -> Action>;

enum Purpose {
    /// The PIN travels with the approval; the link verifies it.
    Approve {
        prompt_id: u32,
        account: Option<usize>,
    },
    Verify,
    /// Starts NFC mode with the PIN; leaving it ends NFC mode's screens.
    NfcMode,
    Set,
    Change,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The only entry of an approval or a verification.
    Enter,
    Current,
    New,
    Repeat,
}

impl Step {
    fn title(self) -> &'static str {
        match self {
            Self::Enter => "Enter PIN",
            Self::Current => "Current PIN",
            Self::New => "New PIN",
            Self::Repeat => "Repeat new PIN",
        }
    }
}

/// The digit wheel and the flow around it.
pub struct PinEntryView {
    purpose: Purpose,
    first_step: Step,
    step: Step,
    rng: PinRng,
    /// Digits taken so far in this step.
    digits: String,
    /// The verified PIN of a change.
    current: String,
    /// The first entry of a new PIN.
    first: String,
    /// What the pending request would make the valid PIN.
    submitted: String,
    selected: u8,
    /// An outcome is outstanding.
    waiting: bool,
    message: Option<String>,
    locked: bool,
    cooldown_until: Option<Instant>,
    cooldown_secs: u64,
    on_done: Option<OnDone>,
}

impl PinEntryView {
    fn new(purpose: Purpose, step: Step, rng: PinRng, on_done: Option<OnDone>) -> Self {
        let selected = random_digit(&rng);
        Self {
            purpose,
            first_step: step,
            step,
            rng,
            digits: String::new(),
            current: String::new(),
            first: String::new(),
            submitted: String::new(),
            selected,
            waiting: false,
            message: None,
            locked: false,
            cooldown_until: None,
            cooldown_secs: 0,
            on_done,
        }
    }

    /// Approves the request `prompt_id` with the entered PIN.
    #[must_use]
    pub fn approve(prompt_id: u32, account: Option<usize>, rng: PinRng) -> Self {
        Self::new(
            Purpose::Approve { prompt_id, account },
            Step::Enter,
            rng,
            None,
        )
    }

    /// Verifies the PIN (which opens the unlock window), then runs `on_done`
    /// with it.
    #[must_use]
    pub fn verify(rng: PinRng, on_done: impl FnOnce(String) -> Action + 'static) -> Self {
        Self::new(Purpose::Verify, Step::Enter, rng, Some(Box::new(on_done)))
    }

    /// Verifies the PIN and turns NFC mode on with it.
    #[must_use]
    pub fn nfc_mode(rng: PinRng) -> Self {
        Self::new(Purpose::NfcMode, Step::Enter, rng, None)
    }

    /// Sets the first PIN, entered twice.
    #[must_use]
    pub fn set_new(rng: PinRng, on_done: impl FnOnce(String) -> Action + 'static) -> Self {
        Self::new(Purpose::Set, Step::New, rng, Some(Box::new(on_done)))
    }

    /// Changes the PIN: the current one, then the new one twice.
    #[must_use]
    pub fn change(rng: PinRng, on_done: impl FnOnce(String) -> Action + 'static) -> Self {
        Self::new(Purpose::Change, Step::Current, rng, Some(Box::new(on_done)))
    }

    fn is_full(&self) -> bool {
        self.digits.len() >= MAX_PIN_LEN
    }

    fn is_enabled(&self, position: u8) -> bool {
        match position {
            DELETE => !self.digits.is_empty(),
            CONFIRM => self.digits.len() >= MIN_PIN_LEN,
            _ => !self.is_full(),
        }
    }

    /// The wheel position one detent away.
    fn neighbor(&self, position: u8, forward: bool) -> u8 {
        let (low, count) = if self.is_full() {
            (DELETE, WHEEL - DELETE)
        } else {
            (0, WHEEL)
        };
        let step = if forward { 1 } else { count - 1 };
        low + (position - low + step) % count
    }

    /// Puts the wheel at the start of an entry: a random digit, or Confirm if
    /// the PIN is full.
    fn reset_wheel(&mut self) {
        self.selected = if self.is_full() {
            CONFIRM
        } else {
            random_digit(&self.rng)
        };
    }

    fn restart(&mut self, step: Step) {
        self.step = step;
        self.digits.clear();
        self.reset_wheel();
    }

    fn ignores_input(&self) -> bool {
        self.waiting || self.locked || self.cooldown_until.is_some()
    }

    fn press(&mut self) -> Action {
        if self.ignores_input() || !self.is_enabled(self.selected) {
            return Action::None;
        }
        self.message = None;
        match self.selected {
            DELETE => {
                self.digits.pop();
                if self.digits.is_empty() {
                    self.reset_wheel();
                }
                Action::None
            }
            CONFIRM => self.confirm(),
            digit => {
                self.digits.push(char::from(b'0' + digit));
                if self.is_full() {
                    self.selected = CONFIRM;
                }
                Action::None
            }
        }
    }

    fn confirm(&mut self) -> Action {
        let pin = std::mem::take(&mut self.digits);
        self.reset_wheel();
        match (&self.purpose, self.step) {
            (&Purpose::Approve { prompt_id, account }, _) => {
                self.waiting = true;
                Action::Answer {
                    prompt_id,
                    answer: PromptAnswer::Approve {
                        account,
                        pin: Some(pin),
                    },
                }
            }
            (Purpose::NfcMode, _) => self.submit(PinRequest::StartNfcMode(pin)),
            (_, Step::Enter | Step::Current) => {
                self.submitted.clone_from(&pin);
                self.submit(PinRequest::Verify(pin))
            }
            (_, Step::New) => {
                self.first = pin;
                self.step = Step::Repeat;
                Action::None
            }
            (purpose, Step::Repeat) => {
                if pin != std::mem::take(&mut self.first) {
                    self.message = Some(MISMATCH.to_owned());
                    self.restart(Step::New);
                    return Action::None;
                }
                self.submitted.clone_from(&pin);
                let request = match purpose {
                    Purpose::Change => PinRequest::Change {
                        current: self.current.clone(),
                        new: pin,
                    },
                    _ => PinRequest::Set(pin),
                };
                self.submit(request)
            }
        }
    }

    fn submit(&mut self, request: PinRequest) -> Action {
        self.waiting = true;
        Action::Pin(request)
    }

    fn accepted(&mut self) -> Action {
        let pin = std::mem::take(&mut self.submitted);
        if matches!(self.purpose, Purpose::Change) && self.step == Step::Current {
            self.current = pin;
            self.restart(Step::New);
            return Action::None;
        }
        // Stays `waiting`: the flow is over.
        self.waiting = true;
        self.on_done
            .take()
            .map_or(Action::None, |on_done| on_done(pin))
    }

    fn refused(&mut self, error: &FidoError) {
        match error {
            FidoError::Pin(PinError::Wrong { retries_left }) => {
                let tries = if *retries_left == 1 { "try" } else { "tries" };
                self.message = Some(format!("Wrong PIN - {retries_left} {tries} left"));
            }
            // Both show from the status that comes with them.
            FidoError::Pin(PinError::Cooldown { .. }) => {}
            FidoError::Pin(PinError::Locked) => self.locked = true,
            other => self.message = Some(other.to_string()),
        }
        let step = match self.purpose {
            Purpose::Approve { .. } | Purpose::Verify | Purpose::NfcMode => Step::Enter,
            Purpose::Set => Step::New,
            // Whatever refused it, the current PIN has to be entered again.
            Purpose::Change => Step::Current,
        };
        self.restart(step);
    }

    /// Shows `left` of a cooldown; returns whether that changed the screen.
    fn show_cooldown(&mut self, left: Duration) -> bool {
        let secs = u64::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u64::MAX);
        if secs == self.cooldown_secs {
            return false;
        }
        self.cooldown_secs = secs;
        if secs == 0 {
            self.cooldown_until = None;
            self.message = None;
            self.reset_wheel();
        }
        true
    }

    fn render_wheel(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let top = area.top_left.y;
        text(
            &font::name(),
            self.step.title(),
            Point::new(center_x, top + 12),
            palette::TEXT_PRIMARY,
            target,
        );
        if let Some(message) = &self.message {
            text(
                &font::username(),
                message,
                Point::new(center_x, top + 31),
                palette::STATUS_ERROR,
                target,
            );
        }
        self.render_slots(center_x, top + 50, target)?;

        let slot = Rectangle::new(Point::new(center_x - 60, top + 68), Size::new(120, 56));
        let outline = PrimitiveStyleBuilder::new()
            .fill_color(palette::SURFACE_ELEVATED)
            .stroke_color(palette::BRAND_BRIGHT)
            .stroke_width(2)
            .build();
        RoundedRectangle::with_equal_corners(slot, Size::new(8, 8))
            .into_styled(outline)
            .draw(target)?;

        let mid = slot.center().y;
        let color = if self.is_enabled(self.selected) {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_SECONDARY
        };
        let mut digit = [0_u8; 1];
        let (label, renderer) = match self.selected {
            DELETE => ("Delete", FontRenderer::new::<fonts::u8g2_font_helvB18_tf>()),
            CONFIRM => (
                "Confirm",
                FontRenderer::new::<fonts::u8g2_font_helvB18_tf>(),
            ),
            value => {
                digit[0] = b'0' + value;
                let digit = std::str::from_utf8(&digit).unwrap_or_default();
                (digit, FontRenderer::new::<fonts::u8g2_font_logisoso38_tn>())
            }
        };
        text(&renderer, label, Point::new(center_x, mid), color, target);

        // What one detent either way would select.
        for (forward, x) in [(false, center_x - 105), (true, center_x + 105)] {
            let position = self.neighbor(self.selected, forward);
            let label = match position {
                DELETE => "Delete".to_owned(),
                CONFIRM => "Confirm".to_owned(),
                value => value.to_string(),
            };
            text(
                &font::value(),
                &label,
                Point::new(x, mid),
                palette::TEXT_SECONDARY,
                target,
            );
        }
        Ok(())
    }

    /// One mark per possible digit: a dot once entered, a bright underline for
    /// the slot being chosen, a faint one for the rest.
    fn render_slots(
        &self,
        center_x: i32,
        mid_y: i32,
        target: &mut FrameBuffer565,
    ) -> Result<(), Infallible> {
        const PITCH: i32 = 22;
        let left = center_x - PITCH * MAX_PIN_LEN as i32 / 2;
        for index in 0..MAX_PIN_LEN {
            let x = left + PITCH * index as i32 + PITCH / 2;
            if index < self.digits.len() {
                Circle::with_center(Point::new(x, mid_y), 12)
                    .into_styled(PrimitiveStyle::with_fill(palette::TEXT_PRIMARY))
                    .draw(target)?;
            } else {
                let color = if index == self.digits.len() {
                    palette::BRAND_BRIGHT
                } else {
                    palette::DIVIDER
                };
                Rectangle::new(Point::new(x - 7, mid_y + 5), Size::new(14, 3))
                    .into_styled(PrimitiveStyle::with_fill(color))
                    .draw(target)?;
            }
        }
        Ok(())
    }
}

/// Draws `label` centered on `at`.
fn text(
    renderer: &FontRenderer,
    label: &str,
    at: Point,
    color: Rgb565,
    target: &mut FrameBuffer565,
) {
    let _ = renderer.render_aligned(
        label,
        at,
        VerticalPosition::Center,
        HorizontalAlignment::Center,
        FontColor::Transparent(color),
        target,
    );
}

/// A uniformly distributed digit.
fn random_digit(rng: &PinRng) -> u8 {
    let limit = u32::MAX - u32::MAX % 10;
    loop {
        let value = rng.borrow_mut().next_u32();
        if value < limit {
            return (value % 10) as u8;
        }
    }
}

impl Widget for PinEntryView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        if self.locked {
            return MessageView::new("Security key locked")
                .with_icon(icon::LOCK_LOCKED)
                .with_icon_color(palette::STATUS_ERROR)
                .with_subline("Reset in Settings")
                .render(area, target);
        }
        if self.cooldown_until.is_some() {
            let secs = self.cooldown_secs;
            let view = MessageView::new(format!("Try again in {}:{:02}", secs / 60, secs % 60))
                .with_icon(icon::LOCK_LOCKED)
                .with_icon_color(palette::STATUS_WARNING);
            return match &self.message {
                Some(message) => view.with_subline(message.clone()).render(area, target),
                None => view.render(area, target),
            };
        }
        self.render_wheel(area, target)
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn captures_back(&self) -> bool {
        true
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => self.press(),
            _ => Action::None,
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        let (forward, detents) = match intent {
            NavIntent::Next => (true, 1),
            NavIntent::Prev => (false, 1),
            NavIntent::NextN(n) => (true, n),
            NavIntent::Back if matches!(self.purpose, Purpose::NfcMode) => {
                return Action::EndNfcMode;
            }
            NavIntent::Back => return Action::PopView,
            NavIntent::Activate => return Action::None,
        };
        if !self.ignores_input() {
            for _ in 0..detents % u16::from(WHEEL) {
                self.selected = self.neighbor(self.selected, forward);
            }
        }
        Action::None
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let hint = if self.locked {
            HINT_LOCKED
        } else if self.cooldown_until.is_some() {
            HINT_COOLDOWN
        } else {
            HINT_ENTRY
        };
        Some(ChromeContribution {
            hint: Some(hint.to_owned()),
            ..ChromeContribution::default()
        })
    }

    /// Whoever wakes the display may not be who started typing.
    fn on_sleep(&mut self) {
        self.current.clear();
        self.first.clear();
        self.submitted.clear();
        self.message = None;
        self.restart(self.first_step);
    }

    fn tick(&mut self, now: Instant) -> bool {
        match self.cooldown_until {
            Some(until) => self.show_cooldown(until.saturating_duration_since(now)),
            None => false,
        }
    }

    fn wants_fido_status(&self) -> bool {
        true
    }

    fn on_fido_status(&mut self, status: &FidoStatus, now: Instant) -> bool {
        if status.pin_locked {
            return !std::mem::replace(&mut self.locked, true);
        }
        if status.pin_cooldown.is_zero() {
            return self.cooldown_until.is_some() && self.show_cooldown(Duration::ZERO);
        }
        self.cooldown_until = Some(now + status.pin_cooldown);
        self.show_cooldown(status.pin_cooldown)
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        if !std::mem::take(&mut self.waiting) {
            return Action::None;
        }
        match result {
            Ok(()) => self.accepted(),
            Err(error) => {
                self.refused(error);
                Action::None
            }
        }
    }
}

/// The interrupt screen that asks for the PIN to start NFC mode.
#[must_use]
pub fn nfc_pin_screen(view: PinEntryView) -> Screen {
    Screen::new("NFC mode", vec![Box::new(view)]).with_hint(HINT_ENTRY)
}

/// The screen holding a [`PinEntryView`].
#[must_use]
pub fn pin_entry_screen(view: PinEntryView) -> Screen {
    Screen::new("Security key", vec![Box::new(view)]).with_hint(HINT_ENTRY)
}

#[cfg(test)]
pub(crate) mod tests;
