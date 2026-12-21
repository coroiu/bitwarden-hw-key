//! The screens shown while the security key waits for the user: register, sign
//! in, account picker, and the NFC ones (NFC mode on, and what a tap did).
//!
//! - press approves (opening PIN entry first for a `needs_pin` prompt),
//!   long-press denies, rotating picks an account;
//! - all input is ignored for [`INPUT_DELAY`] after the screen first reaches
//!   the display, and again after the interrupt is gone, so a press aimed at
//!   the other screen does nothing ([`InputGuard`]);
//! - a bar along the bottom drains; at zero the request times out.
//!
//! The relying party is named by its ID only. A [`Prompt`] does not even carry
//! the name the host claims for it.

// Same rationale as `crate::render`: `Point`/`Size` coordinate math.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::convert::Infallible;
use std::time::{Duration, Instant};

use embedded_graphics::draw_target::{DrawTarget, DrawTargetExt};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, RoundedRectangle,
};
use embedded_graphics::Drawable;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use crate::fido::{
    Account, FidoError, NfcNotice, NfcOperation, NfcOutcome, PendingPrompt, PinRng, Prompt,
    PromptAnswer, PromptKind, Source, NFC_MODE_TIMEOUT_MS,
};
use crate::input::NavIntent;
use crate::pin_entry::{pin_entry_screen, PinEntryView};
use crate::render::theme::{self, font, palette};
use crate::render::{Action, ChromeContribution, FocusEvent, FrameBuffer565, Screen, Widget};

/// How long input is ignored after the screen changes under the user: 600 ms to
/// see it, plus the 150 ms release window after which `button-driver` reports a
/// click, so no click begun before the change gets through.
pub const INPUT_DELAY: Duration = Duration::from_millis(750);

/// The full length of a prompt's countdown bar.
const COUNTDOWN: Duration = Duration::from_secs(30);
const BAR_HEIGHT: u32 = 4;
/// Resolution of the bar: one step per pixel of the 320 px panel.
const BAR_STEPS: u32 = 320;

const SIDE_MARGIN: u32 = 10;
const PICKER_ROW: i32 = 34;
const PICKER_TOP: i32 = 28;
const PICKER_ROWS: usize = 3;
const ELLIPSIS: &str = "...";

/// Ignores input from the moment an interrupt screen appears, changes or goes
/// away until [`INPUT_DELAY`] after the new screen was flushed to the display.
#[derive(Debug, Default)]
pub(crate) enum InputGuard {
    #[default]
    Open,
    AwaitingFlush,
    Until(Instant),
}

impl InputGuard {
    pub(crate) fn arm(&mut self) {
        *self = Self::AwaitingFlush;
    }

    pub(crate) fn awaits_flush(&self) -> bool {
        matches!(self, Self::AwaitingFlush)
    }

    /// A frame reached the display.
    pub(crate) fn flushed(&mut self, now: Instant) {
        if self.awaits_flush() {
            *self = Self::Until(now + INPUT_DELAY);
        }
    }

    pub(crate) fn blocks(&self, now: Instant) -> bool {
        match self {
            Self::Open => false,
            Self::AwaitingFlush => true,
            Self::Until(until) => now < *until,
        }
    }
}

/// The relying party ID as it may be shown: anything but printable ASCII
/// becomes `?`, so no character can be dropped or pass for another (an
/// internationalized domain arrives in its ASCII form).
pub(crate) fn visible_rp_id(rp_id: &str) -> String {
    rp_id
        .chars()
        .map(|c| if c.is_ascii_graphic() { c } else { '?' })
        .collect()
}

/// A host-chosen account name, with what the fonts cannot draw made visible.
pub(crate) fn visible_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            c if c.is_control() => ' ',
            c if u32::from(c) > 0xFF => '?',
            c => c,
        })
        .collect()
}

fn account_name(user_name: Option<&str>, display_name: Option<&str>) -> String {
    visible_name(user_name.or(display_name).unwrap_or("Unknown account"))
}

fn width_of(renderer: &FontRenderer, text: &str) -> u32 {
    renderer
        .get_rendered_dimensions_aligned(
            text,
            Point::zero(),
            VerticalPosition::Top,
            HorizontalAlignment::Left,
        )
        .ok()
        .flatten()
        .map_or(0, |bbox| bbox.size.width)
}

/// `text` shortened from the left until it fits, so its end (the registrable
/// domain) stays visible.
pub(crate) fn truncate_left(renderer: &FontRenderer, text: &str, max_width: u32) -> String {
    if width_of(renderer, text) <= max_width {
        return text.to_owned();
    }
    text.char_indices()
        .map(|(at, c)| format!("{ELLIPSIS}{}", &text[at + c.len_utf8()..]))
        .find(|short| width_of(renderer, short) <= max_width)
        .unwrap_or_else(|| ELLIPSIS.to_owned())
}

/// `text` shortened from the right until it fits.
pub(crate) fn truncate_right(renderer: &FontRenderer, text: &str, max_width: u32) -> String {
    if width_of(renderer, text) <= max_width {
        return text.to_owned();
    }
    text.char_indices()
        .rev()
        .map(|(at, _)| format!("{}{ELLIPSIS}", &text[..at]))
        .find(|short| width_of(renderer, short) <= max_width)
        .unwrap_or_else(|| ELLIPSIS.to_owned())
}

pub(crate) fn draw_text<D>(
    renderer: &FontRenderer,
    text: &str,
    at: Point,
    align: HorizontalAlignment,
    color: Rgb565,
    target: &mut D,
) where
    D: DrawTarget<Color = Rgb565, Error = Infallible>,
{
    let _ = renderer.render_aligned(
        text,
        at,
        VerticalPosition::Center,
        align,
        FontColor::Transparent(color),
        target,
    );
}

pub(crate) fn site_font() -> FontRenderer {
    FontRenderer::new::<fonts::u8g2_font_helvB14_tf>().with_ignore_unknown_chars(true)
}

/// The "Device" / "Vault" badge, centered on `center`.
pub(crate) fn draw_badge<D>(source: &Source, center: Point, target: &mut D) -> Result<(), Infallible>
where
    D: DrawTarget<Color = Rgb565, Error = Infallible>,
{
    let (label, fill) = match source {
        Source::Device => ("Device", palette::BRAND),
        Source::Vault { .. } => ("Vault", palette::SURFACE),
    };
    let area = Rectangle::with_center(center, Size::new(52, 16));
    let style = PrimitiveStyleBuilder::new()
        .fill_color(fill)
        .stroke_color(palette::BRAND_BRIGHT)
        .stroke_width(1)
        .build();
    RoundedRectangle::with_equal_corners(area, Size::new(4, 4))
        .into_styled(style)
        .draw(target)?;
    draw_text(
        &font::label(),
        label,
        center + Point::new(0, 1),
        HorizontalAlignment::Center,
        palette::TEXT_PRIMARY,
        target,
    );
    Ok(())
}

/// The bar along the bottom. Follows the link's time left where there is one,
/// and counts on its own between and without those updates.
struct CountdownBar {
    /// What a full bar stands for.
    total: Duration,
    remaining: Duration,
    last_tick: Option<Instant>,
    steps: u32,
    /// The request to time out at zero.
    prompt_id: Option<u32>,
}

impl CountdownBar {
    fn new(remaining: Duration, prompt_id: Option<u32>) -> Self {
        Self::with_total(COUNTDOWN, remaining, prompt_id)
    }

    fn with_total(total: Duration, remaining: Duration, prompt_id: Option<u32>) -> Self {
        Self {
            total,
            remaining,
            last_tick: None,
            steps: Self::steps_for(total, remaining),
            prompt_id,
        }
    }

    fn steps_for(total: Duration, remaining: Duration) -> u32 {
        let left = remaining.min(total).as_millis();
        (left * u128::from(BAR_STEPS)).div_ceil(total.as_millis().max(1)) as u32
    }
}

impl Widget for CountdownBar {
    fn measure(&self, constraints: Size) -> Size {
        Size::new(constraints.width, BAR_HEIGHT)
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let width = area.size.width * self.steps / BAR_STEPS;
        let color = if self.steps > BAR_STEPS / 4 {
            palette::BRAND_BRIGHT
        } else {
            palette::STATUS_WARNING
        };
        Rectangle::new(area.top_left, Size::new(width, area.size.height))
            .into_styled(PrimitiveStyle::with_fill(color))
            .draw(target)
    }

    fn tick(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last_tick.replace(now) {
            self.remaining = self
                .remaining
                .saturating_sub(now.saturating_duration_since(last));
        }
        let steps = Self::steps_for(self.total, self.remaining);
        std::mem::replace(&mut self.steps, steps) != steps
    }

    fn on_prompt(&mut self, pending: &PendingPrompt) -> bool {
        // The redraw, if any, is the next tick's: it covers only this strip.
        self.remaining = self.remaining.min(pending.remaining);
        false
    }

    fn poll_action(&mut self) -> Action {
        match self.prompt_id {
            Some(prompt_id) if self.remaining.is_zero() => {
                self.prompt_id = None;
                Action::Answer {
                    prompt_id,
                    answer: PromptAnswer::Timeout,
                }
            }
            _ => Action::None,
        }
    }
}

/// One request: what is asked, and the answer to it.
struct RequestView {
    prompt: Prompt,
    rng: Option<PinRng>,
    selected: usize,
    /// First account row shown.
    top: usize,
    /// An approval is on its way.
    waiting: bool,
}

impl RequestView {
    fn new(prompt: Prompt, rng: Option<PinRng>) -> Self {
        Self {
            prompt,
            rng,
            selected: 0,
            top: 0,
            waiting: false,
        }
    }

    fn is_picker(&self) -> bool {
        self.prompt.kind == PromptKind::SignInPick
    }

    fn account(&self) -> Option<usize> {
        self.is_picker().then_some(self.selected)
    }

    fn open_pin_entry(&self) -> Action {
        let Some(rng) = self.rng.clone() else {
            return Action::None;
        };
        let (prompt_id, account) = (self.prompt.id, self.account());
        Action::PushView(Box::new(move || {
            pin_entry_screen(PinEntryView::approve(prompt_id, account, rng))
        }))
    }

    fn press(&mut self) -> Action {
        if self.waiting {
            return Action::None;
        }
        if self.prompt.needs_pin {
            return self.open_pin_entry();
        }
        self.waiting = true;
        Action::Answer {
            prompt_id: self.prompt.id,
            answer: PromptAnswer::Approve {
                account: self.account(),
                pin: None,
            },
        }
    }

    fn move_selection(&mut self, forward: bool, detents: u16) {
        let last = self.prompt.accounts.len().saturating_sub(1);
        let detents = usize::from(detents);
        self.selected = if forward {
            self.selected.saturating_add(detents).min(last)
        } else {
            self.selected.saturating_sub(detents)
        };
        self.top = self.top.min(self.selected);
        self.top = self
            .top
            .max((self.selected + 1).saturating_sub(PICKER_ROWS));
    }

    fn site(&self, renderer: &FontRenderer, width: u32) -> String {
        truncate_left(renderer, &visible_rp_id(&self.prompt.rp_id), width)
    }

    /// Everything but the picker: a few centered lines.
    fn render_lines<D>(&self, area: Rectangle, target: &mut D) -> Result<(), Infallible>
    where
        D: DrawTarget<Color = Rgb565, Error = Infallible>,
    {
        let width = area.size.width - 2 * SIDE_MARGIN;
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let at = |y: i32| Point::new(center_x, area.top_left.y + y);
        let mut line = |renderer: &FontRenderer, text: &str, y: i32, color: Rgb565| {
            let text = truncate_right(renderer, text, width);
            draw_text(
                renderer,
                &text,
                at(y),
                HorizontalAlignment::Center,
                color,
                target,
            );
        };

        let site = site_font();
        let rp_id = self.site(&site, width);
        let account = account_name(
            self.prompt.user_name.as_deref(),
            self.prompt.user_display_name.as_deref(),
        );
        match self.prompt.kind {
            PromptKind::Register | PromptKind::RegisterReplacesExisting => {
                line(&site, &rp_id, 34, palette::TEXT_PRIMARY);
                line(&font::value(), &account, 66, palette::TEXT_SECONDARY);
                if self.prompt.kind == PromptKind::RegisterReplacesExisting {
                    line(
                        &font::username(),
                        "Replaces existing passkey for this account",
                        100,
                        palette::STATUS_WARNING,
                    );
                }
            }
            PromptKind::ExcludedMatch => {
                line(&site, &rp_id, 40, palette::TEXT_PRIMARY);
                line(
                    &font::name(),
                    "Already registered on this device",
                    80,
                    palette::STATUS_WARNING,
                );
            }
            PromptKind::StorageFull => {
                line(&site, &rp_id, 30, palette::TEXT_PRIMARY);
                let full = format!("Passkey storage full ({})", fido_core::store::CAPACITY);
                line(&font::name(), &full, 68, palette::STATUS_WARNING);
                line(
                    &font::value(),
                    "Delete one in Passkeys",
                    98,
                    palette::TEXT_SECONDARY,
                );
            }
            PromptKind::SignIn | PromptKind::SignInPick => {
                line(&site, &rp_id, 34, palette::TEXT_PRIMARY);
                line(&font::value(), &account, 66, palette::TEXT_SECONDARY);
                if let Some(account) = self.prompt.accounts.first() {
                    draw_badge(&account.source, at(100), target)?;
                }
            }
            PromptKind::Selection => {
                line(
                    &font::name(),
                    "Use this security key?",
                    62,
                    palette::TEXT_PRIMARY,
                );
            }
        }
        Ok(())
    }

    fn render_picker<D>(&self, area: Rectangle, target: &mut D) -> Result<(), Infallible>
    where
        D: DrawTarget<Color = Rgb565, Error = Infallible>,
    {
        let width = area.size.width - 2 * SIDE_MARGIN;
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let site = site_font();
        draw_text(
            &site,
            &self.site(&site, width),
            Point::new(center_x, area.top_left.y + 14),
            HorizontalAlignment::Center,
            palette::TEXT_PRIMARY,
            target,
        );
        let rows = self.prompt.accounts.iter().enumerate().skip(self.top);
        for (slot, (index, account)) in rows.take(PICKER_ROWS).enumerate() {
            let top = area.top_left.y + PICKER_TOP + PICKER_ROW * slot as i32;
            let row = Rectangle::new(
                Point::new(area.top_left.x, top),
                Size::new(area.size.width, PICKER_ROW as u32),
            );
            Self::render_account(account, row, index == self.selected, target)?;
        }
        Ok(())
    }

    fn render_account<D>(
        account: &Account,
        row: Rectangle,
        selected: bool,
        target: &mut D,
    ) -> Result<(), Infallible>
    where
        D: DrawTarget<Color = Rgb565, Error = Infallible>,
    {
        if selected {
            theme::draw_selection(row, target)?;
        }
        let x = row.top_left.x + SIDE_MARGIN as i32;
        let badge_x = row.top_left.x + row.size.width as i32 - 36;
        let width = (badge_x - 34 - x) as u32;
        let name = account_name(
            account.user_name.as_deref(),
            account.user_display_name.as_deref(),
        );
        // The display name is a second line only if the first is not it.
        let display = account
            .user_name
            .as_ref()
            .and(account.user_display_name.as_deref())
            .map(visible_name);
        let middle = row.top_left.y + PICKER_ROW / 2;
        let name_y = if display.is_some() {
            middle - 7
        } else {
            middle
        };
        let lines = [
            (font::name(), Some(name), name_y, palette::TEXT_PRIMARY),
            (
                font::username(),
                display,
                middle + 9,
                palette::TEXT_SECONDARY,
            ),
        ];
        for (renderer, text, y, color) in lines {
            if let Some(text) = text {
                draw_text(
                    &renderer,
                    &truncate_right(&renderer, &text, width),
                    Point::new(x, y),
                    HorizontalAlignment::Left,
                    color,
                    target,
                );
            }
        }
        draw_badge(&account.source, Point::new(badge_x, middle), target)
    }

    fn title(&self) -> &'static str {
        match self.prompt.kind {
            PromptKind::Register
            | PromptKind::RegisterReplacesExisting
            | PromptKind::ExcludedMatch
            | PromptKind::StorageFull => "Create passkey?",
            PromptKind::SignIn => "Sign in?",
            PromptKind::SignInPick => "Choose account",
            PromptKind::Selection => "Security key",
        }
    }

    fn hint(&self) -> &'static str {
        match self.prompt.kind {
            PromptKind::Register | PromptKind::RegisterReplacesExisting => {
                "Press: create - Hold: cancel"
            }
            PromptKind::ExcludedMatch | PromptKind::StorageFull => "Press: OK - Hold: cancel",
            PromptKind::SignIn => "Press: sign in - Hold: cancel",
            PromptKind::SignInPick => "Turn: choose - Press: sign in - Hold: cancel",
            PromptKind::Selection => "Press: confirm - Hold: cancel",
        }
    }
}

impl Widget for RequestView {
    fn measure(&self, constraints: Size) -> Size {
        Size::new(
            constraints.width,
            constraints.height.saturating_sub(BAR_HEIGHT),
        )
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let mut clipped = target.clipped(&area);
        if self.is_picker() {
            self.render_picker(area, &mut clipped)
        } else {
            self.render_lines(area, &mut clipped)
        }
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
        match intent {
            NavIntent::Next => self.move_selection(true, 1),
            NavIntent::Prev => self.move_selection(false, 1),
            NavIntent::NextN(n) => self.move_selection(true, n),
            NavIntent::Back => {
                return Action::Answer {
                    prompt_id: self.prompt.id,
                    answer: PromptAnswer::Deny,
                };
            }
            NavIntent::Activate => {}
        }
        Action::None
    }

    fn on_fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        self.waiting = false;
        // The unlock window closed between the request and the press.
        match result {
            Err(FidoError::PinRequired) => self.open_pin_entry(),
            _ => Action::None,
        }
    }

    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        Some(ChromeContribution {
            readout: self
                .is_picker()
                .then(|| format!("{}/{}", self.selected + 1, self.prompt.accounts.len())),
            ..ChromeContribution::default()
        })
    }
}

/// NFC mode is on: waiting for the one tap.
struct NfcModeView;

impl Widget for NfcModeView {
    fn measure(&self, constraints: Size) -> Size {
        Size::new(
            constraints.width,
            constraints.height.saturating_sub(BAR_HEIGHT),
        )
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let lines = [
            (site_font(), "NFC mode on", 38, palette::TEXT_PRIMARY),
            (font::value(), "Hold the phone to the", 72, palette::TEXT_SECONDARY),
            (font::value(), "side of the device", 94, palette::TEXT_SECONDARY),
        ];
        for (renderer, text, y, color) in lines {
            draw_text(
                &renderer,
                text,
                Point::new(center_x, area.top_left.y + y),
                HorizontalAlignment::Center,
                color,
                target,
            );
        }
        Ok(())
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn captures_back(&self) -> bool {
        true
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Back => Action::EndNfcMode,
            _ => Action::None,
        }
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => Action::EndNfcMode,
            _ => Action::None,
        }
    }
}

/// What the NFC screen has to say once the mode is over, or could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NfcMessage {
    /// A tap was carried out, or refused for lack of NFC mode.
    Tap(NfcNotice),
    /// NFC mode needs a PIN and none is set.
    NoPin,
    /// NFC is switched off in Settings.
    NfcOff,
}

/// The words of a message: a headline with its color, then up to two lines.
fn message_lines(message: &NfcMessage) -> (&'static str, Rgb565, Vec<String>) {
    match message {
        NfcMessage::NoPin => (
            "NFC mode needs a PIN",
            palette::STATUS_WARNING,
            vec!["Set one in Settings".to_owned()],
        ),
        NfcMessage::NfcOff => (
            "NFC is off",
            palette::STATUS_WARNING,
            vec!["Turn it on in Settings".to_owned()],
        ),
        NfcMessage::Tap(NfcNotice::NeedsNfcMode { rp_id }) => (
            "Not in NFC mode",
            palette::STATUS_WARNING,
            vec![
                visible_rp_id(rp_id),
                "Press the extra button on".to_owned(),
                "the home menu, then tap again".to_owned(),
            ],
        ),
        NfcMessage::Tap(NfcNotice::Done {
            operation,
            outcome,
            rp_id,
            account,
            client_chooses,
        }) => {
            let (headline, color) = match (outcome, operation) {
                (NfcOutcome::Succeeded, NfcOperation::Register) => {
                    ("Passkey created", palette::STATUS_SUCCESS)
                }
                (NfcOutcome::Succeeded, NfcOperation::ReplacePasskey) => {
                    ("Passkey replaced", palette::STATUS_SUCCESS)
                }
                (NfcOutcome::Succeeded, NfcOperation::SignIn) => {
                    ("Signed in", palette::STATUS_SUCCESS)
                }
                (NfcOutcome::AlreadyRegistered, _) => {
                    ("Already registered", palette::STATUS_WARNING)
                }
                (NfcOutcome::StorageFull, _) => ("Passkey storage full", palette::STATUS_WARNING),
                (NfcOutcome::Failed, _) => ("Failed", palette::STATUS_ERROR),
            };
            let mut lines = vec![visible_rp_id(rp_id)];
            lines.extend(account.as_deref().map(visible_name));
            if *client_chooses {
                lines.push("Choose the account".to_owned());
                lines.push("on your phone".to_owned());
            }
            (headline, color, lines)
        }
    }
}

/// The result of NFC mode, shown until the user closes it or it times out.
struct NfcMessageView {
    message: NfcMessage,
}

impl Widget for NfcMessageView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let width = area.size.width - 2 * SIDE_MARGIN;
        let center_x = area.top_left.x + area.size.width as i32 / 2;
        let (headline, color, lines) = message_lines(&self.message);
        let mut draw = |renderer: &FontRenderer, text: &str, y: i32, color: Rgb565, left: bool| {
            let text = if left {
                truncate_left(renderer, text, width)
            } else {
                truncate_right(renderer, text, width)
            };
            draw_text(
                renderer,
                &text,
                Point::new(center_x, area.top_left.y + y),
                HorizontalAlignment::Center,
                color,
                target,
            );
        };
        draw(&font::name(), headline, 30, color, false);
        let is_tap = matches!(self.message, NfcMessage::Tap(NfcNotice::Done { .. }));
        for (index, line) in lines.iter().enumerate() {
            let y = 64 + 28 * index as i32;
            if is_tap && index == 0 {
                draw(&site_font(), line, y, palette::TEXT_PRIMARY, true);
            } else {
                draw(&font::value(), line, y, palette::TEXT_SECONDARY, false);
            }
        }
        Ok(())
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn captures_back(&self) -> bool {
        true
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Back => Action::EndNfcMode,
            _ => Action::None,
        }
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Activated => Action::EndNfcMode,
            _ => Action::None,
        }
    }
}

/// The interrupt screen for `pending`. `rng` is for the PIN entry a
/// `needs_pin` prompt opens.
#[must_use]
pub fn fido_request_screen(pending: &PendingPrompt, rng: Option<PinRng>) -> Screen {
    let view = RequestView::new(pending.prompt.clone(), rng);
    let (title, hint) = (view.title(), view.hint());
    let bar = CountdownBar::new(pending.remaining, Some(pending.prompt.id));
    Screen::new(title, vec![Box::new(view), Box::new(bar)]).with_hint(hint)
}

/// The interrupt screen while NFC mode is on, with `remaining` of it left.
#[must_use]
pub fn nfc_mode_screen(remaining: Duration) -> Screen {
    let total = Duration::from_millis(NFC_MODE_TIMEOUT_MS);
    let bar = CountdownBar::with_total(total, remaining, None);
    Screen::new("NFC mode", vec![Box::new(NfcModeView), Box::new(bar)])
        .with_hint("Press or hold: stop")
}

/// The interrupt screen for what NFC did (or could not do).
#[must_use]
pub fn nfc_message_screen(message: NfcMessage) -> Screen {
    Screen::new("NFC", vec![Box::new(NfcMessageView { message })]).with_hint("Press: close")
}

#[cfg(test)]
mod tests;
