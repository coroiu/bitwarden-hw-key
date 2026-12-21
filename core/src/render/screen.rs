//! `Screen`: one entry in the `Navigator`'s stack — a title, a set of
//! content widgets stacked vertically in the chrome's content region, and
//! this screen's own focus memory. Salvaged from
//! `simple_gui::document::Document`'s `ViewStackEntry` (title + components
//! + `focused_index`), reimplemented on `embedded-graphics`.

use std::convert::Infallible;
use std::time::Instant;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::{
    draw_target::DrawTargetExt,
    prelude::{Point, Primitive, Size},
    primitives::{Circle, PrimitiveStyle, Rectangle},
    Drawable,
};
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::FontRenderer;

use crate::battery::BatteryIndicator;
use crate::fido::{FidoError, FidoStatus, PendingPrompt};
use crate::input::NavIntent;
use crate::platform::{HidLinkState, KeyboardIndicator, OutputTransport};

use super::chrome::ChromeLayout;
use super::framebuffer::FrameBuffer565;
use super::theme::{font, icon, palette, USB_GLYPH_HEIGHT, USB_GLYPH_ROWS, USB_GLYPH_WIDTH};
use super::widget::{Action, ChromeContribution, ChromeStatus, FocusEvent, Widget};

/// Margin (px) from the title bar's left/right edges to its shield mark /
/// status dot — the "more air" half of Andreas's title-bar tweak (the
/// other half, using `font::icon_1x` instead of `icon_2x` for the mark
/// itself, lives in `theme.rs`).
const TITLE_SIDE_MARGIN: i32 = 6;
/// Gap (px) between adjacent title-bar elements (shield -> title text,
/// readout -> status dot).
const TITLE_ELEMENT_GAP: i32 = 6;
/// Diameter (px) of the title bar's sync-status dot.
const STATUS_DOT_DIAMETER: u32 = 6;
/// Left margin (px) for hint-bar text — bumped from the original `4` per
/// Andreas's "more padding" tweak; the hint font is already the smallest
/// on screen (bead `ai-bitwarden-hw-key-0v8.8`), so it can afford a wider
/// margin than body text without feeling squeezed against the edge.
const HINT_SIDE_MARGIN: i32 = 8;

/// The horizontal pixel footprint `u8g2-fonts`' `render_aligned` would give
/// `text` in `font` — used to right-align/clip chrome elements without
/// hardcoding a per-character pixel width (the thing this bead's title-bar
/// rework is specifically meant to survive the later `u8g2-fonts` font
/// swap without, per the bead description).
fn text_width(font: &FontRenderer, text: &str) -> u32 {
    font.get_rendered_dimensions_aligned(text, Point::zero(), VerticalPosition::Top, HorizontalAlignment::Left)
        .unwrap_or(None)
        .map_or(0, |bbox| bbox.size.width)
}

/// Draws the title bar's shield mark, left-anchored at `title_left_x +
/// `[`TITLE_SIDE_MARGIN`], and returns the x position at which the title
/// text itself should start (the shield's right edge plus
/// [`TITLE_ELEMENT_GAP`]).
///
/// `icon_1x`, not `icon_2x` — see that accessor's doc comment for why
/// (Andreas's "smaller, more air" tweak). Centered on its own *ink*
/// bounding box, not `VerticalPosition::Center` (which centers on the
/// font's line metrics/ascent-descent budget, not this specific glyph's
/// ink) — the same mismatch `theme::draw_chip`'s doc comment describes for
/// the chip-letter fix, and the reason the shield reads visibly
/// off-center at `icon_1x`'s small size even though it looked fine at
/// `icon_2x`.
///
/// Split out of `render` (alongside [`draw_ble_glyph`]) purely to keep
/// that function's line count in check.
fn draw_shield_mark(title_left_x: i32, title_mid_y: i32, target: &mut FrameBuffer565) -> i32 {
    let shield_font = font::icon_1x();
    let mut shield_buf = [0_u8; 4];
    let shield_str: &str = icon::SHIELD.encode_utf8(&mut shield_buf);
    let shield_x = title_left_x + TITLE_SIDE_MARGIN;
    let shield_ink = shield_font
        .get_rendered_dimensions_aligned(shield_str, Point::zero(), VerticalPosition::Top, HorizontalAlignment::Left)
        .unwrap_or(None);
    let shield_y = shield_ink.map_or(title_mid_y, |ink| title_mid_y - (ink.top_left.y + ink.size.height as i32 / 2));
    let _ = shield_font.render_aligned(
        shield_str,
        Point::new(shield_x, shield_y),
        VerticalPosition::Top,
        HorizontalAlignment::Left,
        FontColor::Transparent(palette::BRAND_BRIGHT),
        target,
    );
    shield_x + text_width(&shield_font, shield_str) as i32 + TITLE_ELEMENT_GAP
}

/// Draws the keyboard-output-link Bluetooth glyph (bead
/// `ai-bitwarden-hw-key-gty.7`) immediately left of `right_cursor`, in a
/// color derived from `link_state`, and returns the updated `right_cursor`
/// after reserving this glyph's width plus [`TITLE_ELEMENT_GAP`] -- the
/// same "each title-bar element returns the next available cursor" shape
/// `Screen::render`'s status-dot/readout blocks use inline. Split out of
/// `render` itself (rather than inlined alongside those) purely to keep
/// that function's line count in check; there is nothing else this helper
/// needs to be independently reusable for.
///
/// # Panics
///
/// Never in practice: callers (`Screen::render`) always filter
/// `HidLinkState::Unavailable` out before calling this — see that call
/// site's `ble.filter(...)`. The `unreachable!` exists only because
/// `HidLinkState` doesn't have a non-`Unavailable` subset type to express
/// that at the type level.
fn draw_ble_glyph(link_state: HidLinkState, right_cursor: i32, title_mid_y: i32, target: &mut FrameBuffer565) -> i32 {
    let ble_color = match link_state {
        HidLinkState::Connected => palette::BRAND_BRIGHT,
        HidLinkState::Pairing => palette::STATUS_WARNING,
        HidLinkState::Disconnected => palette::TEXT_SECONDARY,
        HidLinkState::Unavailable => unreachable!("callers filter Unavailable out before calling draw_ble_glyph"),
    };

    // Same `icon_1x` + ink-bounding-box-centered-on-the-title-bar technique
    // the shield mark uses in `render` (see its own doc comment for why
    // `icon_1x`, not `icon_2x`, fits the fixed `TITLE_BAR_HEIGHT`-px bar
    // with room to spare).
    let ble_font = font::icon_1x();
    let mut ble_buf = [0_u8; 4];
    let ble_str: &str = icon::BLUETOOTH.encode_utf8(&mut ble_buf);
    let ble_width = text_width(&ble_font, ble_str) as i32;
    let ble_x = right_cursor - ble_width;
    let ble_ink = ble_font
        .get_rendered_dimensions_aligned(ble_str, Point::zero(), VerticalPosition::Top, HorizontalAlignment::Left)
        .unwrap_or(None);
    let ble_y = ble_ink.map_or(title_mid_y, |ink| title_mid_y - (ink.top_left.y + ink.size.height as i32 / 2));
    let _ = ble_font.render_aligned(
        ble_str,
        Point::new(ble_x, ble_y),
        VerticalPosition::Top,
        HorizontalAlignment::Left,
        FontColor::Transparent(ble_color),
        target,
    );

    right_cursor - ble_width - TITLE_ELEMENT_GAP
}

/// Draws the 7x8 USB glyph (always `BRAND_BRIGHT`: there is no VBUS
/// sensing, so a "dimmed USB" would claim something we cannot know) in the
/// same slot as [`draw_ble_glyph`] and returns the next cursor.
fn draw_usb_glyph(right_cursor: i32, title_mid_y: i32, target: &mut FrameBuffer565) -> i32 {
    let left = right_cursor - USB_GLYPH_WIDTH;
    let top = title_mid_y - USB_GLYPH_HEIGHT / 2;
    for (dy, row) in USB_GLYPH_ROWS.iter().enumerate() {
        for (dx, ch) in row.bytes().enumerate() {
            if ch == b'#' {
                let _ = Rectangle::new(Point::new(left + dx as i32, top + dy as i32), Size::new(1, 1))
                    .into_styled(PrimitiveStyle::with_fill(palette::BRAND_BRIGHT))
                    .draw(target);
            }
        }
    }
    left - TITLE_ELEMENT_GAP
}

/// At or below this level, on battery, the indicator turns red.
const BATTERY_LOW_PERCENT: u8 = 15;
/// Battery body, without the terminal nub.
const BATTERY_WIDTH: i32 = 18;
const BATTERY_HEIGHT: i32 = 10;
/// The bolt beside the battery while on external power.
const BOLT_ROWS: [&str; 9] = ["...##", "..##.", ".##..", "#####", "#####", "..##.", ".##..", "##...", "#...."];

/// Draws the battery indicator ending at `right_cursor` (percentage, a bolt
/// on external power, then the cell) and returns the next cursor. The bolt is
/// green while charging and grey when powered but not charging.
fn draw_battery(
    battery: BatteryIndicator,
    right_cursor: i32,
    title_mid_y: i32,
    target: &mut FrameBuffer565,
) -> Result<i32, Infallible> {
    let low = !battery.external_power && battery.percent <= BATTERY_LOW_PERCENT;
    let level_color = if battery.charging {
        palette::STATUS_SUCCESS
    } else if low {
        palette::STATUS_ERROR
    } else {
        palette::TEXT_PRIMARY
    };
    let outline_color = if low { palette::STATUS_ERROR } else { palette::TEXT_SECONDARY };

    let left = right_cursor - BATTERY_WIDTH - 2;
    let top = title_mid_y - BATTERY_HEIGHT / 2;
    Rectangle::new(Point::new(left, top), Size::new(BATTERY_WIDTH as u32, BATTERY_HEIGHT as u32))
        .into_styled(PrimitiveStyle::with_stroke(outline_color, 1))
        .draw(target)?;
    Rectangle::new(Point::new(left + BATTERY_WIDTH, top + 3), Size::new(2, BATTERY_HEIGHT as u32 - 6))
        .into_styled(PrimitiveStyle::with_fill(outline_color))
        .draw(target)?;
    let inner = BATTERY_WIDTH - 4;
    // Any charge at all shows as at least a sliver.
    let filled = (i32::from(battery.percent.min(100)) * inner + 99) / 100;
    if filled > 0 {
        Rectangle::new(Point::new(left + 2, top + 2), Size::new(filled as u32, BATTERY_HEIGHT as u32 - 4))
            .into_styled(PrimitiveStyle::with_fill(level_color))
            .draw(target)?;
    }

    let mut cursor = left - 3;
    if battery.external_power {
        let color = if battery.charging { palette::STATUS_SUCCESS } else { palette::TEXT_SECONDARY };
        cursor -= 5;
        for (dy, row) in BOLT_ROWS.iter().enumerate() {
            for (dx, ch) in row.bytes().enumerate() {
                if ch == b'#' {
                    Rectangle::new(Point::new(cursor + dx as i32, title_mid_y - 4 + dy as i32), Size::new(1, 1))
                        .into_styled(PrimitiveStyle::with_fill(color))
                        .draw(target)?;
                }
            }
        }
        cursor -= 3;
    }

    let text = format!("{}%", battery.percent);
    let font = font::hint();
    let _ = font.render_aligned(
        text.as_str(),
        Point::new(cursor, title_mid_y),
        VerticalPosition::Center,
        HorizontalAlignment::Right,
        FontColor::Transparent(if low { palette::STATUS_ERROR } else { palette::TEXT_SECONDARY }),
        target,
    );
    Ok(cursor - text_width(&font, &text) as i32 - TITLE_ELEMENT_GAP)
}

/// Drawn in the title bar of every screen of a build that lets the host
/// approve security key requests.
#[cfg(any(test, feature = "test-banner"))]
const TEST_BANNER: &str = "TEST BUILD: remote approve";
const TEST_BANNER_PADDING: u32 = 4;

/// Drawn in the title bar while USB is in safe mode (see the firmware's
/// `usb_composite`).
const SAFE_USB_LABEL: &str = "SAFE USB";

/// What a tick changed on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redraw {
    Nothing,
    Region(Rectangle),
    Full,
}

/// The smallest rectangle covering both.
#[must_use]
pub(crate) fn union(a: Rectangle, b: Rectangle) -> Rectangle {
    match (a.bottom_right(), b.bottom_right()) {
        (Some(end_a), Some(end_b)) => Rectangle::with_corners(
            Point::new(a.top_left.x.min(b.top_left.x), a.top_left.y.min(b.top_left.y)),
            Point::new(end_a.x.max(end_b.x), end_a.y.max(end_b.y)),
        ),
        (Some(_), None) => a,
        (None, _) => b,
    }
}

/// Draws a filled title-bar label ending at `right`; returns the new right
/// edge.
fn draw_title_label(
    text: &str,
    colors: (Rgb565, Rgb565),
    right: i32,
    title: Rectangle,
    target: &mut FrameBuffer565,
) -> Result<i32, Infallible> {
    let (fill, ink) = colors;
    let font = font::hint();
    let width = text_width(&font, text) + 2 * TEST_BANNER_PADDING;
    let left = right - width as i32;
    Rectangle::new(Point::new(left, title.top_left.y + 1), Size::new(width, title.size.height.saturating_sub(2)))
        .into_styled(PrimitiveStyle::with_fill(fill))
        .draw(target)?;
    let _ = font.render_aligned(
        text,
        Point::new(left + TEST_BANNER_PADDING as i32, title.top_left.y + title.size.height as i32 / 2),
        VerticalPosition::Center,
        HorizontalAlignment::Left,
        FontColor::Transparent(ink),
        target,
    );
    Ok(left - TITLE_ELEMENT_GAP)
}

pub struct Screen {
    pub title: String,
    /// Static hint text drawn in the hint bar, e.g. control legends. Not a
    /// `Widget` — chrome furniture is intentionally simpler than the
    /// content widget model.
    pub hint: String,
    widgets: Vec<Box<dyn Widget>>,
    focused_index: Option<usize>,
}

impl Screen {
    #[must_use]
    pub fn new(title: impl Into<String>, widgets: Vec<Box<dyn Widget>>) -> Self {
        Self {
            title: title.into(),
            hint: String::new(),
            widgets,
            focused_index: None,
        }
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }

    #[must_use]
    pub fn focused_index(&self) -> Option<usize> {
        self.focused_index
    }

    #[must_use]
    pub fn widgets(&self) -> &[Box<dyn Widget>] {
        &self.widgets
    }

    /// The currently focused widget's [`ChromeContribution`], if any.
    /// Consulting *only* the focused widget (not e.g. merging every
    /// widget's contribution) is deliberate: on every screen this bead
    /// builds there's exactly one widget anyway, and for a future
    /// multi-widget screen "whichever thing has the user's attention
    /// decides what the chrome says" is the same rule per-screen focus
    /// memory already uses for input.
    pub(super) fn chrome_contribution(&self) -> Option<ChromeContribution> {
        self.focused_index.and_then(|index| self.widgets[index].chrome_contribution())
    }

    /// Focuses the first focusable widget, if none is focused yet. Called
    /// when a screen is first pushed onto the stack. A no-op if focus was
    /// already established (which is how per-screen focus memory works:
    /// a screen re-visited via `pop` still has its old `focused_index`,
    /// so this does nothing and the old focus is preserved).
    pub(super) fn initialize_focus(&mut self) {
        if self.focused_index.is_some() {
            return;
        }
        for index in 0..self.widgets.len() {
            if self.widgets[index].is_focusable() {
                self.set_focus(Some(index));
                return;
            }
        }
    }

    fn set_focus(&mut self, new_index: Option<usize>) {
        if self.focused_index == new_index {
            return;
        }
        if let Some(old) = self.focused_index {
            self.widgets[old].on_focus(FocusEvent::Lost);
        }
        if let Some(new) = new_index {
            self.widgets[new].on_focus(FocusEvent::Gained);
        }
        self.focused_index = new_index;
    }

    /// Moves top-level focus to the next focusable widget, wrapping
    /// around. Salvaged from `Document::focus_next`.
    pub(super) fn focus_next(&mut self) {
        if self.widgets.is_empty() {
            return;
        }
        let len = self.widgets.len();
        let start = self.focused_index.map_or(0, |i| (i + 1) % len);
        for step in 0..len {
            let index = (start + step) % len;
            if self.widgets[index].is_focusable() {
                self.set_focus(Some(index));
                return;
            }
        }
    }

    /// Moves top-level focus to the previous focusable widget, wrapping
    /// around. Salvaged from `Document::focus_previous`.
    pub(super) fn focus_previous(&mut self) {
        if self.widgets.is_empty() {
            return;
        }
        let len = self.widgets.len();
        let start = self.focused_index.unwrap_or(0);
        for step in 0..len {
            let index = (start + len - 1 - step) % len;
            if self.widgets[index].is_focusable() {
                self.set_focus(Some(index));
                return;
            }
        }
    }

    /// Forwards a navigation intent to the currently focused widget (if
    /// any), for `Next`/`Prev`/`NextN` — see `Navigator::dispatch` for how
    /// this interacts with `focus_next`/`focus_previous`.
    pub(super) fn forward_to_focused(&mut self, intent: NavIntent) -> Action {
        match self.focused_index {
            Some(index) => self.widgets[index].on_intent(intent),
            None => Action::None,
        }
    }

    /// Activates the currently focused widget (`NavIntent::Activate`).
    pub(super) fn activate_focused(&mut self) -> Action {
        match self.focused_index {
            Some(index) => self.widgets[index].on_focus(FocusEvent::Activated),
            None => Action::None,
        }
    }

    /// Where each visible widget draws within `content`, stacked top-down.
    fn widget_areas(&self, content: Rectangle) -> Vec<Rectangle> {
        let mut areas = Vec::with_capacity(self.widgets.len());
        let mut y = content.top_left.y;
        let bottom = content.top_left.y + content.size.height as i32;
        for widget in &self.widgets {
            if y >= bottom {
                break;
            }
            let available = Size::new(content.size.width, (bottom - y) as u32);
            let height = widget.measure(available).height.min(available.height);
            areas.push(Rectangle::new(Point::new(content.top_left.x, y), Size::new(content.size.width, height)));
            y += height as i32;
        }
        areas
    }

    pub(super) fn focused_captures_back(&self) -> bool {
        self.focused_index.is_some_and(|index| self.widgets[index].captures_back())
    }

    fn focused_widget(&mut self) -> Option<&mut Box<dyn Widget>> {
        self.focused_index.map(|index| &mut self.widgets[index])
    }

    pub(super) fn shows_battery_detail(&self) -> bool {
        self.widgets.iter().any(|widget| widget.shows_battery_detail())
    }

    pub(super) fn wants_fido_status(&self) -> bool {
        self.focused_index.is_some_and(|index| self.widgets[index].wants_fido_status())
    }

    pub(super) fn fido_status(&mut self, status: &FidoStatus, now: Instant) -> bool {
        self.focused_widget().is_some_and(|widget| widget.on_fido_status(status, now))
    }

    pub(super) fn fido_result(&mut self, result: Result<(), &FidoError>) -> Action {
        self.focused_widget().map_or(Action::None, |widget| widget.on_fido_result(result))
    }

    pub(super) fn prompt(&mut self, pending: &PendingPrompt) -> bool {
        let mut changed = false;
        // Not `any`: every widget has to see the prompt.
        for widget in &mut self.widgets {
            changed |= widget.on_prompt(pending);
        }
        changed
    }

    pub(super) fn poll_actions(&mut self) -> Vec<Action> {
        self.widgets
            .iter_mut()
            .map(|widget| widget.poll_action())
            .collect()
    }

    pub(super) fn sleep(&mut self) {
        for widget in &mut self.widgets {
            widget.on_sleep();
        }
    }

    /// Ticks every widget and reports how much has to be redrawn.
    pub(super) fn tick(&mut self, now: Instant, chrome: &ChromeLayout) -> Redraw {
        let areas_before = self.widget_areas(chrome.content);
        let contribution_before = self.chrome_contribution();
        let mut changed = Vec::new();
        for (index, widget) in self.widgets.iter_mut().enumerate() {
            if widget.tick(now) {
                changed.push(index);
            }
        }
        if changed.is_empty() {
            return Redraw::Nothing;
        }
        let areas = self.widget_areas(chrome.content);
        if areas != areas_before || self.chrome_contribution() != contribution_before {
            return Redraw::Full;
        }
        changed
            .into_iter()
            .filter_map(|index| areas.get(index).copied())
            .reduce(union)
            .map_or(Redraw::Nothing, Redraw::Region)
    }

    /// Draws the title bar (shield mark, title, position readout, the
    /// keyboard-output-link Bluetooth glyph, sync status dot), the content
    /// widgets (stacked vertically, sized via
    /// `Widget::measure`), and the hint bar — pulling live overrides from
    /// the focused widget's [`ChromeContribution`] (see
    /// [`Self::chrome_contribution`]) over this screen's static
    /// `title`/`hint` wherever the widget supplies one.
    pub(super) fn render(
        &self,
        chrome: &ChromeLayout,
        target: &mut FrameBuffer565,
        test_build: bool,
        safe_usb: bool,
        battery: Option<BatteryIndicator>,
    ) -> Result<(), Infallible> {
        chrome.title.into_styled(PrimitiveStyle::with_fill(palette::SURFACE)).draw(target)?;

        // Hairline dividers along the title bar's bottom edge and the hint
        // bar's top edge — the same `palette::DIVIDER` hairline the list
        // rows use between unfocused rows, so chrome and content read as
        // one consistent visual language rather than content borrowing a
        // rule chrome doesn't also follow.
        if chrome.title.size.height > 0 {
            let divider = Rectangle::new(
                Point::new(chrome.title.top_left.x, chrome.title.top_left.y + chrome.title.size.height as i32 - 1),
                Size::new(chrome.title.size.width, 1),
            );
            divider.into_styled(PrimitiveStyle::with_fill(palette::DIVIDER)).draw(target)?;
        }
        if chrome.hint.size.height > 0 {
            let divider = Rectangle::new(chrome.hint.top_left, Size::new(chrome.hint.size.width, 1));
            divider.into_styled(PrimitiveStyle::with_fill(palette::DIVIDER)).draw(target)?;
        }

        let contribution = self.chrome_contribution();
        let title_text = contribution.as_ref().and_then(|c| c.title.as_deref()).unwrap_or(self.title.as_str());
        let readout_text = contribution.as_ref().and_then(|c| c.readout.as_deref());
        let status = contribution.as_ref().and_then(|c| c.status);
        let keyboard = contribution.as_ref().and_then(|c| c.keyboard);
        let hint_text = contribution.as_ref().and_then(|c| c.hint.as_deref()).unwrap_or(self.hint.as_str());

        // Vertically centered in the title bar via `VerticalPosition::Center`
        // rather than a hand-picked baseline offset (the "+11" this
        // retires) — `u8g2-fonts` derives the correct baseline from the
        // font's own ascent/descent metrics for us.
        let title_mid_y = chrome.title.top_left.y + chrome.title.size.height as i32 / 2;

        let title_text_x = draw_shield_mark(chrome.title.top_left.x, title_mid_y, target);

        // Right side, built right-to-left so the status dot and readout
        // can each be omitted independently: status dot first (rightmost),
        // then the readout to its left.
        let mut right_cursor = chrome.title.top_left.x + chrome.title.size.width as i32 - TITLE_SIDE_MARGIN;

        if let Some(status) = status {
            let dot_color = match status {
                ChromeStatus::Success => palette::STATUS_SUCCESS,
                ChromeStatus::Error => palette::STATUS_ERROR,
                ChromeStatus::Neutral => palette::TEXT_SECONDARY,
            };
            let dot_center = Point::new(right_cursor - STATUS_DOT_DIAMETER as i32 / 2, title_mid_y);
            Circle::with_center(dot_center, STATUS_DOT_DIAMETER)
                .into_styled(PrimitiveStyle::with_fill(dot_color))
                .draw(target)?;
            right_cursor -= STATUS_DOT_DIAMETER as i32 + TITLE_ELEMENT_GAP;
        }

        // Bluetooth glyph, immediately left of the status dot (Uma's spec,
        // bead `ai-bitwarden-hw-key-gty.7`). `Unavailable` omits the glyph
        // entirely -- same as `ble` being `None` -- rather than drawing it
        // in some "definitely not connected" color: a platform with no
        // keyboard-output capability at all has nothing meaningful to
        // report here, distinct from `Disconnected` ("capability exists,
        // not paired yet").
        // One glyph at a time (design z6u): USB when USB is the chosen
        // target, else the BLE glyph in its state colour.
        if let Some(KeyboardIndicator { state, transport }) = keyboard.filter(|k| k.state != HidLinkState::Unavailable) {
            right_cursor = match transport {
                OutputTransport::Usb if state == HidLinkState::Connected => draw_usb_glyph(right_cursor, title_mid_y, target),
                _ => draw_ble_glyph(state, right_cursor, title_mid_y, target),
            };
        }

        if let Some(battery) = battery {
            right_cursor = draw_battery(battery, right_cursor, title_mid_y, target)?;
        }

        let readout_font = font::title();
        if let Some(readout) = readout_text {
            let _ = readout_font.render_aligned(
                readout,
                Point::new(right_cursor, title_mid_y),
                VerticalPosition::Center,
                HorizontalAlignment::Right,
                FontColor::Transparent(palette::TEXT_SECONDARY),
                target,
            );
            right_cursor -= text_width(&readout_font, readout) as i32 + TITLE_ELEMENT_GAP;
        }

        // Title text: clipped to `[title_text_x, right_cursor)` so a long
        // title can never bleed into the readout/status dot — retiring the
        // old un-clipped single-blob title draw this bead's description
        // calls out.
        #[cfg(not(any(test, feature = "test-banner")))]
        let _ = test_build;
        #[cfg(any(test, feature = "test-banner"))]
        if test_build {
            let colors = (palette::STATUS_ERROR, palette::TEXT_PRIMARY);
            right_cursor = draw_title_label(TEST_BANNER, colors, right_cursor, chrome.title, target)?;
        }
        if safe_usb {
            let colors = (palette::STATUS_WARNING, palette::BACKGROUND);
            right_cursor = draw_title_label(SAFE_USB_LABEL, colors, right_cursor, chrome.title, target)?;
        }

        let title_clip_width = (right_cursor - title_text_x).max(0) as u32;
        let title_rect = Rectangle::new(
            Point::new(title_text_x, chrome.title.top_left.y),
            Size::new(title_clip_width, chrome.title.size.height),
        );
        let mut title_target = target.clipped(&title_rect);
        let _ = font::title().render_aligned(
            title_text,
            Point::new(title_text_x, title_mid_y),
            VerticalPosition::Center,
            HorizontalAlignment::Left,
            FontColor::Transparent(palette::TEXT_PRIMARY),
            &mut title_target,
        );

        for (widget, area) in self.widgets.iter().zip(self.widget_areas(chrome.content)) {
            widget.render(area, target)?;
        }

        if chrome.hint.size.height > 0 {
            let hint_mid_y = chrome.hint.top_left.y + chrome.hint.size.height as i32 / 2;
            let _ = font::hint().render_aligned(
                hint_text,
                Point::new(chrome.hint.top_left.x + HINT_SIDE_MARGIN, hint_mid_y),
                VerticalPosition::Center,
                HorizontalAlignment::Left,
                FontColor::Transparent(palette::TEXT_SECONDARY),
                target,
            );
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::list::{ListItem, VerticalList};

    fn list_screen(n: usize) -> Screen {
        let items = (0..n).map(|i| ListItem::new(format!("item-{i}"))).collect();
        Screen::new("Test", vec![Box::new(VerticalList::new(items))])
    }

    fn title_bar_with(battery: Option<BatteryIndicator>) -> FrameBuffer565 {
        let mut fb = FrameBuffer565::new(320, 170);
        let chrome = super::super::chrome::compute_chrome(Size::new(320, 170));
        Screen::new("Test", vec![]).render(&chrome, &mut fb, false, false, battery).unwrap();
        fb
    }

    fn has(fb: &FrameBuffer565, color: Rgb565) -> bool {
        fb.pixels().any(|p| p.0.x >= 200 && p.0.y < 15 && p.1 == color)
    }

    #[test]
    fn battery_indicator_colours_follow_level_and_charging() {
        let indicator = |percent, external_power, charging| Some(BatteryIndicator { percent, external_power, charging });
        assert!(!has(&title_bar_with(None), palette::TEXT_SECONDARY));
        let normal = title_bar_with(indicator(50, false, false));
        assert!(has(&normal, palette::TEXT_PRIMARY) && !has(&normal, palette::STATUS_ERROR));
        assert!(has(&title_bar_with(indicator(BATTERY_LOW_PERCENT, false, false)), palette::STATUS_ERROR));
        let charging = title_bar_with(indicator(5, true, true));
        assert!(has(&charging, palette::STATUS_SUCCESS) && !has(&charging, palette::STATUS_ERROR));
        assert!(!has(&title_bar_with(indicator(100, true, false)), palette::STATUS_SUCCESS));
    }

    #[test]
    fn initialize_focus_focuses_the_first_focusable_widget() {
        let mut screen = list_screen(3);
        assert_eq!(screen.focused_index(), None);
        screen.initialize_focus();
        assert_eq!(screen.focused_index(), Some(0));
    }

    #[test]
    fn initialize_focus_on_a_screen_with_no_focusable_widgets_is_a_noop() {
        let mut screen = list_screen(0);
        screen.initialize_focus();
        assert_eq!(screen.focused_index(), None);
    }

    #[test]
    fn focus_next_wraps_around_a_single_widget() {
        let mut screen = list_screen(3);
        screen.initialize_focus();
        screen.focus_next();
        // Only one focusable widget on this screen: wraps back to itself.
        assert_eq!(screen.focused_index(), Some(0));
    }

    #[test]
    fn render_does_not_panic_and_writes_into_the_provided_chrome_regions() {
        let mut screen = list_screen(5);
        screen.initialize_focus();
        let chrome = super::super::chrome::compute_chrome(Size::new(320, 170));
        let mut fb = FrameBuffer565::new(320, 170);
        screen.render(&chrome, &mut fb, false, false, None).unwrap();
        // Title bar was filled with its background color.
        assert_eq!(fb.pixel(Point::new(0, 0)), palette::SURFACE);
    }

    // --- BLE glyph (bead ai-bitwarden-hw-key-gty.7) ---

    /// A single-purpose focusable widget whose only job is reporting a
    /// caller-settable `ChromeContribution::ble` -- everything else is
    /// `None`/default, so a test only ever samples pixels this specific
    /// glyph rendering could plausibly have painted (no status dot, no
    /// readout, a one-character title to keep the shield/title text away
    /// from the right edge this glyph draws into).
    struct BleOnlyWidget(std::cell::Cell<Option<KeyboardIndicator>>);

    impl Widget for BleOnlyWidget {
        fn measure(&self, _constraints: Size) -> Size {
            Size::zero()
        }
        fn render(&self, _area: Rectangle, _target: &mut FrameBuffer565) -> Result<(), Infallible> {
            Ok(())
        }
        fn is_focusable(&self) -> bool {
            true
        }
        fn chrome_contribution(&self) -> Option<ChromeContribution> {
            Some(ChromeContribution { keyboard: self.0.get(), ..Default::default() })
        }
    }

    fn ble_screen(state: Option<HidLinkState>) -> Screen {
        indicator_screen(state.map(KeyboardIndicator::ble))
    }

    fn indicator_screen(state: Option<KeyboardIndicator>) -> Screen {
        let mut screen = Screen::new("T", vec![Box::new(BleOnlyWidget(std::cell::Cell::new(state)))]);
        screen.initialize_focus();
        screen
    }

    /// Renders `screen` into a fresh 320x170 framebuffer and reports
    /// whether `color` appears anywhere in the rightmost 20 columns of the
    /// title bar -- the glyph's drawing region when (per `ble_screen`)
    /// there is no status dot/readout ahead of it, so it lands flush
    /// against the title bar's right margin. Narrow and right-aligned
    /// enough to never collide with the "T" title text or the shield mark,
    /// both drawn from the left edge.
    fn any_pixel_near_the_right_title_edge(screen: &Screen, color: embedded_graphics::pixelcolor::Rgb565) -> bool {
        let chrome = super::super::chrome::compute_chrome(Size::new(320, 170));
        let mut fb = FrameBuffer565::new(320, 170);
        screen.render(&chrome, &mut fb, false, false, None).unwrap();
        (300..320).any(|x| (0..super::super::chrome::TITLE_BAR_HEIGHT as i32).any(|y| fb.pixel(Point::new(x, y)) == color))
    }

    #[test]
    fn connected_link_state_paints_the_glyph_in_the_brand_bright_color() {
        let screen = ble_screen(Some(HidLinkState::Connected));
        assert!(
            any_pixel_near_the_right_title_edge(&screen, palette::BRAND_BRIGHT),
            "a Connected link should paint the BLE glyph in BRAND_BRIGHT near the title bar's right edge"
        );
    }

    #[test]
    fn pairing_link_state_paints_the_glyph_in_the_warning_color() {
        let screen = ble_screen(Some(HidLinkState::Pairing));
        assert!(
            any_pixel_near_the_right_title_edge(&screen, palette::STATUS_WARNING),
            "a Pairing link should paint the BLE glyph in STATUS_WARNING"
        );
    }

    #[test]
    fn disconnected_link_state_paints_the_glyph_in_the_muted_secondary_color() {
        let screen = ble_screen(Some(HidLinkState::Disconnected));
        assert!(
            any_pixel_near_the_right_title_edge(&screen, palette::TEXT_SECONDARY),
            "a Disconnected link should paint the BLE glyph in TEXT_SECONDARY"
        );
    }

    #[test]
    fn usb_target_paints_the_usb_glyph_pixel_exact_in_brand_bright_and_not_the_ble_glyph() {
        let chrome = super::super::chrome::compute_chrome(Size::new(320, 170));
        let render = |k| {
            let mut fb = FrameBuffer565::new(320, 170);
            indicator_screen(Some(k)).render(&chrome, &mut fb, false, false, None).unwrap();
            fb
        };
        let usb = render(KeyboardIndicator::usb());
        let ble = render(KeyboardIndicator::ble(HidLinkState::Connected));
        let mid_y = chrome.title.top_left.y + chrome.title.size.height as i32 / 2;
        let left = 320 - TITLE_SIDE_MARGIN - USB_GLYPH_WIDTH;
        let top = mid_y - USB_GLYPH_HEIGHT / 2;
        for (dy, row) in USB_GLYPH_ROWS.iter().enumerate() {
            for (dx, ch) in row.bytes().enumerate() {
                let got = usb.pixel(Point::new(left + dx as i32, top + dy as i32));
                let want = if ch == b'#' { palette::BRAND_BRIGHT } else { palette::SURFACE };
                assert_eq!(got, want, "USB glyph pixel ({dx},{dy})");
            }
        }
        let differs = (300..320).any(|x| (0..8).any(|y| usb.pixel(Point::new(x, y)) != ble.pixel(Point::new(x, y))));
        assert!(differs, "USB and BLE glyphs must differ");
    }

    #[test]
    fn a_usb_indicator_that_is_not_connected_never_draws_a_dimmed_usb_glyph() {
        // No VBUS sensing: only a Connected USB target draws the USB glyph.
        let k = KeyboardIndicator { state: HidLinkState::Disconnected, transport: OutputTransport::Usb };
        let screen = indicator_screen(Some(k));
        assert!(any_pixel_near_the_right_title_edge(&screen, palette::TEXT_SECONDARY), "falls back to the BLE glyph");
    }

    #[test]
    fn safe_usb_is_labelled_in_the_title_bar_only_when_set() {
        let chrome = super::super::chrome::compute_chrome(Size::new(320, 170));
        let labelled = |safe_usb| {
            let mut fb = FrameBuffer565::new(320, 170);
            list_screen(2).render(&chrome, &mut fb, false, safe_usb, None).unwrap();
            (0..320).any(|x| {
                (0..super::super::chrome::TITLE_BAR_HEIGHT as i32)
                    .any(|y| fb.pixel(Point::new(x, y)) == palette::STATUS_WARNING)
            })
        };
        assert!(labelled(true));
        assert!(!labelled(false));
    }

    #[test]
    fn unavailable_link_state_omits_the_glyph_entirely() {
        let connected = ble_screen(Some(HidLinkState::Connected));
        let unavailable = ble_screen(Some(HidLinkState::Unavailable));
        let none = ble_screen(None);

        assert!(
            any_pixel_near_the_right_title_edge(&connected, palette::BRAND_BRIGHT),
            "sanity check: Connected does paint something to compare against"
        );
        assert!(
            !any_pixel_near_the_right_title_edge(&unavailable, palette::BRAND_BRIGHT)
                && !any_pixel_near_the_right_title_edge(&unavailable, palette::STATUS_WARNING)
                && !any_pixel_near_the_right_title_edge(&unavailable, palette::TEXT_SECONDARY),
            "Unavailable must omit the glyph -- no ble-glyph color anywhere near the right edge"
        );
        assert!(
            !any_pixel_near_the_right_title_edge(&none, palette::BRAND_BRIGHT)
                && !any_pixel_near_the_right_title_edge(&none, palette::STATUS_WARNING)
                && !any_pixel_near_the_right_title_edge(&none, palette::TEXT_SECONDARY),
            "ble: None must omit the glyph exactly like Some(Unavailable)"
        );
    }
}
