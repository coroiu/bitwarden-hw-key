//! A chip-less, single-line, vertically-centered "action row" style —
//! distinct from `list.rs`'s two-line credential row (name+username+
//! letter/icon chip). Introduced for the detail-page action UX redesign
//! (bead `ai-bitwarden-hw-key-gty.13`, per Andreas's explicit
//! implementation note): the field action menu (bead
//! `ai-bitwarden-hw-key-gty.4`, e.g. "Reveal"/"Type password") was reusing
//! `list::VerticalList`/`ListItem`, which drew every row with a
//! letter-chip badge and reserved two-line title+subtitle height —
//! visually indistinguishable from a *vault item*, when these rows are
//! *actions*. [`MenuList`]/[`MenuItem`] give menu screens their own narrow
//! widget instead of bolting a third chip-less mode onto `VerticalList`
//! (which would let `CredentialListView`/`HomeMenu` — `VerticalList`'s two
//! other, unrelated consumers — accidentally end up chip-less too).
//!
//! [`draw_row`] (the shared row-drawing primitive, `pub(crate)`) is also
//! reused directly by `credential_detail_view::CredentialDetailView`'s own
//! item-level Autofill row (same bead): the same chip-less/single-line/
//! vertically-centered visual language as the menu it complements, just a
//! bolder label font for visual prominence — see that module's
//! `render_autofill_row`.

// Identical allow (and rationale) as `list.rs`/`credential_detail_view.rs`:
// this module does the same `embedded-graphics` `Point`(i32)/`Size`(u32)
// coordinate math directly, so the same justification applies — no
// display this project targets is anywhere near large enough for these
// conversions to wrap, truncate, or lose a sign in practice.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::convert::Infallible;

use embedded_graphics::draw_target::{DrawTarget, DrawTargetExt};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::Drawable;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::FontRenderer;

use crate::input::NavIntent;

use super::framebuffer::FrameBuffer565;
use super::theme::{self, font, icon, palette};
use super::widget::{Action, FocusEvent, Widget};

/// A single menu row's label. Display-only, like [`super::list::ListItem`]
/// — no domain/identity fields, and no sublabel/icon/chip slots at all
/// (unlike `ListItem`'s): this style has none of those.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
}

impl MenuItem {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into() }
    }
}

/// Left margin (px) from a row's left edge to its label text — matches
/// `credential_detail_view.rs`'s `FIELD_SIDE_MARGIN`, so a menu row's text
/// lines up with the detail view's own field-row text directly above it
/// (the screen a menu is always pushed from).
const TEXT_LEFT_MARGIN: i32 = 8;
/// Right margin (px) reserved for the focused row's disclosure caret —
/// matches `list.rs`'s `CARET_RIGHT_MARGIN`.
const CARET_RIGHT_MARGIN: i32 = 6;
/// Vertical padding (px) above/below a row's single centered text line.
/// Deliberately its own constant, not `list::ROW_PADDING` (tuned for a
/// two-line block) — see [`row_height`]'s doc comment.
const ROW_PADDING: i32 = 10;
/// Fallback line height (px), same rationale/value as
/// `credential_detail_view.rs`'s private `FALLBACK_LINE_HEIGHT`: only used
/// if a font's metrics are somehow unavailable.
const FALLBACK_LINE_HEIGHT: i32 = 16;

/// Measures a font's worst-case single-line pixel footprint — identical
/// technique to `credential_detail_view.rs`'s private `line_height` (same
/// "all five ASCII descenders (+ a capital, for ascent)" probe string);
/// duplicated rather than shared because that one is a private fn of a
/// different module and this module has no other reason to depend on
/// `credential_detail_view`.
fn line_height(font: &FontRenderer) -> i32 {
    font.get_rendered_dimensions_aligned("Agjpqy", Point::zero(), VerticalPosition::Top, HorizontalAlignment::Left)
        .unwrap_or(None)
        .map_or(FALLBACK_LINE_HEIGHT, |bbox| bbox.size.height as i32)
}

/// Pixel height of one chip-less action row: `ROW_PADDING` above and below
/// a single [`font::value`]-sized text line. Deliberately shorter than
/// `list::ROW_HEIGHT` (`list.rs`'s two-line name+username+padding block) —
/// per Andreas's explicit ask, this style is a one-line footprint, not
/// `ROW_HEIGHT`.
#[must_use]
pub(crate) fn row_height() -> u32 {
    (ROW_PADDING * 2 + line_height(&font::value())) as u32
}

/// Draws one chip-less action row: the shared selection fill + left accent
/// bar (via [`theme::draw_selection`]) when `selected`, else a plain
/// bottom hairline divider; `label` vertically centered in `font` at the
/// row's left margin; and, when `selected`, the shared right-edge
/// disclosure caret — the same visual vocabulary [`super::list::draw_row`]
/// uses for its own selection/divider/caret, just without a chip or a
/// second (sublabel) line. `font` is caller-supplied (not hardcoded to
/// [`font::value`]) so [`MenuList`]'s plain action rows and
/// `credential_detail_view::CredentialDetailView`'s bolder, more prominent
/// Autofill row can share this one drawing routine without visually
/// drifting apart on everything BUT weight — see the module doc.
///
/// # Errors
///
/// Returns `Infallible`'s uninhabited variant in practice — see
/// [`super::widget::Widget::render`]'s doc comment for why the `Result`
/// return exists at all.
pub(crate) fn draw_row<D>(
    target: &mut D,
    row_rect: Rectangle,
    label: &str,
    font: &FontRenderer,
    selected: bool,
) -> Result<(), Infallible>
where
    D: DrawTarget<Color = Rgb565, Error = Infallible>,
{
    if selected {
        theme::draw_selection(row_rect, target)?;
    } else {
        let divider = Rectangle::new(
            Point::new(row_rect.top_left.x, row_rect.top_left.y + row_rect.size.height as i32 - 1),
            Size::new(row_rect.size.width, 1),
        );
        divider.into_styled(PrimitiveStyle::with_fill(palette::DIVIDER)).draw(target)?;
    }

    let text_x = row_rect.top_left.x + TEXT_LEFT_MARGIN;
    let text_y = row_rect.top_left.y + row_rect.size.height as i32 / 2;
    let _ = font.render_aligned(
        label,
        Point::new(text_x, text_y),
        VerticalPosition::Center,
        HorizontalAlignment::Left,
        FontColor::Transparent(palette::TEXT_PRIMARY),
        target,
    );

    if selected {
        let mut buf = [0_u8; 4];
        let caret: &str = icon::CARET_RIGHT.encode_utf8(&mut buf);
        let caret_x = row_rect.top_left.x + row_rect.size.width as i32 - CARET_RIGHT_MARGIN;
        let caret_y = row_rect.top_left.y + row_rect.size.height as i32 / 2;
        let _ = font::icon_1x().render_aligned(
            caret,
            Point::new(caret_x, caret_y),
            VerticalPosition::Center,
            HorizontalAlignment::Right,
            FontColor::Transparent(palette::TEXT_PRIMARY),
            target,
        );
    }

    Ok(())
}

/// Callback invoked with the selected row's index on activation — the
/// only activation seam this widget needs (mirrors
/// `list::VerticalList::on_activate_index`; this style has no
/// `on_activate`-by-`&MenuItem` sibling since every current caller already
/// dispatches on a fixed, known row order).
type OnActivateIndex = Box<dyn Fn(usize) -> Action>;

/// A focusable, chip-less vertical menu of [`MenuItem`]s — the restyled
/// field action menu (bead `ai-bitwarden-hw-key-gty.4`/`gty.13`). No
/// scrolling: every current caller has at most two rows, well within any
/// content area this app renders into, so `list::reconcile_top_index`'s
/// viewport-edge scrolling isn't needed here (unlike `VerticalList`, which
/// does need it for arbitrarily long credential lists). A row beyond the
/// viewport is simply not drawn, the same as a `VerticalList` row would be
/// once clipped — see [`Widget::render`]'s early `break`.
pub struct MenuList {
    items: Vec<MenuItem>,
    selected: usize,
    focused: bool,
    on_activate_index: Option<OnActivateIndex>,
}

impl MenuList {
    #[must_use]
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self { items, selected: 0, focused: false, on_activate_index: None }
    }

    /// Registers a callback invoked with the selected row's index when the
    /// menu is activated while focused.
    #[must_use]
    pub fn on_activate_index(mut self, callback: impl Fn(usize) -> Action + 'static) -> Self {
        self.on_activate_index = Some(Box::new(callback));
        self
    }

    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    fn move_selection(&mut self, delta: i32) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as i32;
        let next = (self.selected as i32 + delta).clamp(0, len - 1);
        self.selected = next as usize;
    }
}

impl Widget for MenuList {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn is_focusable(&self) -> bool {
        !self.items.is_empty()
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Gained => {
                self.focused = true;
                Action::None
            }
            FocusEvent::Lost => {
                self.focused = false;
                Action::None
            }
            FocusEvent::Activated => {
                if let Some(callback) = &self.on_activate_index {
                    callback(self.selected)
                } else {
                    Action::None
                }
            }
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Next => self.move_selection(1),
            NavIntent::Prev => self.move_selection(-1),
            NavIntent::NextN(n) => self.move_selection(i32::from(n)),
            NavIntent::Activate | NavIntent::Back => {}
        }
        Action::None
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let mut clipped = target.clipped(&area);
        let height = row_height();

        for (index, item) in self.items.iter().enumerate() {
            let row_top = area.top_left.y + (index as u32 * height) as i32;
            if row_top >= area.top_left.y + area.size.height as i32 {
                break;
            }
            let row_rect = Rectangle::new(Point::new(area.top_left.x, row_top), Size::new(area.size.width, height));
            let selected = self.focused && index == self.selected;
            draw_row(&mut clipped, row_rect, &item.label, &font::value(), selected)?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<MenuItem> {
        (0..n).map(|i| MenuItem::new(format!("item-{i}"))).collect()
    }

    #[test]
    fn empty_menu_is_not_focusable() {
        let menu = MenuList::new(vec![]);
        assert!(!menu.is_focusable());
    }

    #[test]
    fn non_empty_menu_is_focusable() {
        let menu = MenuList::new(items(2));
        assert!(menu.is_focusable());
    }

    #[test]
    fn next_and_prev_move_selection_and_clamp_at_the_ends() {
        let mut menu = MenuList::new(items(2));
        assert_eq!(menu.selected_index(), 0);
        menu.on_intent(NavIntent::Prev);
        assert_eq!(menu.selected_index(), 0);
        menu.on_intent(NavIntent::Next);
        assert_eq!(menu.selected_index(), 1);
        menu.on_intent(NavIntent::Next);
        assert_eq!(menu.selected_index(), 1);
    }

    #[test]
    fn activate_without_callback_is_a_noop() {
        let mut menu = MenuList::new(items(1));
        let action = menu.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::None));
    }

    #[test]
    fn activate_invokes_the_callback_with_the_selected_rows_index() {
        let mut menu = MenuList::new(items(3)).on_activate_index(|index| {
            assert_eq!(index, 1);
            Action::PopView
        });
        menu.on_intent(NavIntent::Next);
        let action = menu.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::PopView));
    }

    #[test]
    fn row_height_is_shorter_than_the_two_line_list_row_height() {
        assert!(
            row_height() < crate::render::ROW_HEIGHT,
            "a chip-less single-line row must be shorter than the two-line list row"
        );
    }

    #[test]
    fn render_never_draws_the_credential_row_letter_chip_fill_color() {
        // The whole point of this widget: unlike `list::draw_row`, it must
        // never paint `palette::BRAND` (the letter-chip's fill) anywhere.
        let menu = MenuList::new(vec![MenuItem::new("Reveal"), MenuItem::new("Type password")]);
        let mut fb = FrameBuffer565::new(200, 100);
        let area = Rectangle::new(Point::new(0, 0), Size::new(200, 100));
        menu.render(area, &mut fb).unwrap();

        let any_chip_fill = fb.pixels().any(|p| p.1 == palette::BRAND);
        assert!(!any_chip_fill, "the restyled menu must never draw the credential-row letter-chip fill color");
    }

    #[test]
    fn render_focused_row_shows_the_shared_selection_fill() {
        let mut menu = MenuList::new(items(2)).on_activate_index(|_| Action::None);
        menu.on_focus(FocusEvent::Gained);
        let mut fb = FrameBuffer565::new(200, 100);
        let area = Rectangle::new(Point::new(0, 0), Size::new(200, 100));
        menu.render(area, &mut fb).unwrap();

        let any_selection_ink = fb.pixels().any(|p| p.1 == palette::SURFACE_ELEVATED);
        assert!(any_selection_ink, "the focused row must show the shared selection fill");
    }
}
