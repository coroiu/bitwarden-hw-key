//! `CredentialDetailView`: the M1 credential detail screen widget, pushed
//! by [`crate::credential_list_view::CredentialListView`]'s `on_activate`
//! seam (wired in `app.rs`). Per Uma's UX spec, Fern's B4 framework design,
//! and `.planning/decisions/2026-08-12-m1-vault-store-data-ownership.md`
//! (bead `ai-bitwarden-hw-key-0v8.6`):
//!
//! - **Single-container shape**: one focusable [`Widget`] that manages
//!   field focus (USERNAME/PASSWORD/WEBSITE/NOTES) *internally*, rather
//!   than one `Widget` per field on a multi-widget `Screen`. This is a
//!   deliberate choice, not the simplest thing that could work: per
//!   `Navigator::dispatch`'s "known simplification" doc comment, a
//!   multi-widget screen would have every `Next`/`Prev` both move a
//!   focused field widget's own internal state *and* re-trigger the
//!   screen's top-level `focus_next`/`focus_previous` cycling — the "both
//!   fire" footgun. A single container sidesteps it entirely: this widget
//!   is always the screen's one (and thus always-focused) widget, so
//!   `Screen::focus_next`/`focus_previous` are no-ops here (see
//!   `Screen::set_focus`'s early return when the index doesn't change),
//!   and all real field navigation happens inside
//!   [`CredentialDetailView::on_intent`] instead.
//! - **Live-by-id reads**: holds an `Rc<RefCell<VaultStore>>` clone plus
//!   the credential's `Uuid`, and reads `store.get(id)` fresh on every
//!   render — never a cached snapshot. This is what makes sync-
//!   preservation and deletion-detection fall out for free per the ADR: a
//!   background sync updating the store never rebuilds the `Navigator` or
//!   destroys this pushed screen, and a sync that removes this credential
//!   is detected the moment `get(id)` starts returning `None`.
//! - **Gone state**: when `store.get(id)` is `None` (deleted upstream
//!   while viewing), the field stack is replaced with a centered "this
//!   item was removed" message — never a panic or a blank screen.
//! - **Field action menu** (bead `ai-bitwarden-hw-key-gty.4`, per
//!   `.planning/decisions/2026-08-18-m2-ble-hid-output-seam.md`):
//!   activating a focused field pushes a small [`field_action_menu_screen`]
//!   — a normal pushed [`Screen`], not a new gesture or overlay — with
//!   rows appropriate to the field (Reveal / Type username / Type
//!   password / Type website). This retires the old direct
//!   "Activate-on-Password-toggles-reveal" binding: reveal is now that
//!   menu's default-focused "Reveal" row, so an accidental double-press
//!   on a field can never type a secret. "Type X" rows read the field's
//!   value live (`store.get(id)`) at the moment they're activated, not a
//!   value captured when the menu was opened, to minimize plaintext
//!   lifetime. NOTES gets no menu at all (nothing to reveal or type
//!   defined for it yet) — Activate on it remains a no-op, same as
//!   before this bead.
//! - **Item-level Autofill** (bead `ai-bitwarden-hw-key-gty.13`, Uma's
//!   design + Andreas's approved calls): modeled as an internal focus
//!   *row* — [`Row::Autofill`] — at index 0, above USERNAME, default-
//!   focused the instant this view is pushed. Not a separate `Screen` and
//!   not a menu row: same single-container reasoning as this module's own
//!   USERNAME/PASSWORD/WEBSITE/NOTES field focus (see the bullet above),
//!   just one more entry in the same internal focus stack ([`Row`] wraps
//!   either `Autofill` or a [`Field`] — see [`detail_rows`]). Pressing it
//!   while [`HidLinkState::Connected`] emits **one atomic**
//!   `Sequence[Type(username), Key(Tab), Type(password)]` — never with a
//!   trailing `Key(Enter)`: Andreas's explicit, approved call is NO
//!   auto-submit by default (the device is blind to host focus, so a
//!   stray Enter into an unknown field is the one irreversible harm this
//!   avoids; auto-submit is a possible *future* opt-in, not built here).
//!   Pressing it while not `Connected` relabels the row "Connect to
//!   autofill" and routes to [`not_connected_screen`], exactly like the
//!   field action menu's "Type X" rows ([`emit_or_route`]) — never a dead,
//!   silently-no-op row. Default-focusing a press-capable action on open
//!   is deliberate, not an oversight: entering this detail screen was
//!   already a deliberate press, the row is connected-gated (an idle,
//!   disconnected device is inert here), it never auto-submits (worst
//!   case is recoverable), and encoder jitter only rotates focus, never
//!   fires it. See [`CredentialDetailView::activate_autofill`] for the
//!   input-latched "Typed via USB/Bluetooth"/"Couldn't autofill" feedback and its one
//!   documented honesty limitation.

// Identical allow (and rationale) as `bhk_core::render`/`credential_list_view`:
// this module does the same `embedded-graphics` `Point`(i32)/`Size`(u32)
// coordinate math directly (field-row/label/value layout), so the same
// justification applies — no display this project targets is anywhere
// near large enough for these conversions to wrap, truncate, or lose a
// sign in practice.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::rc::Rc;

use embedded_graphics::{
    draw_target::DrawTargetExt,
    prelude::{Point, Primitive, Size},
    primitives::{PrimitiveStyle, Rectangle},
    Drawable,
};
use u8g2_fonts::{
    types::{FontColor, HorizontalAlignment, VerticalPosition},
    FontRenderer,
};
use uuid::Uuid;

use crate::input::NavIntent;
use crate::platform::{HidLinkState, HidKey, KeyboardIndicator, OutputRequest, OutputRequestBody, OutputStep, OutputTransport};
use crate::render::theme::{font, icon, palette};
use crate::render::{
    Action, ChromeContribution, ChromeStatus, FocusEvent, FrameBuffer565, MenuItem, MenuList, MessageView, Screen,
    SecretField, Widget,
};
use crate::vault_item::VaultItem;
use crate::vault_store::{SyncStatus, VaultStore};

/// Horizontal margin (px) from a field row's left/right edges to its
/// label/value text.
const FIELD_SIDE_MARGIN: i32 = 8;
/// Vertical padding (px) above a field row's label and below its value.
const FIELD_PADDING: i32 = 6;
/// Gap (px) between a field's label line and its value line.
const LABEL_VALUE_GAP: i32 = 3;

/// Fallback line height (px) used only if a font's metrics are somehow
/// unavailable (`get_rendered_dimensions_aligned` returning `None` — see
/// `font`'s module doc: this happens for a glyph with no coverage, not for
/// the fixed ASCII probe string used here, but the render core must never
/// panic on a font-metrics hiccup).
const FALLBACK_LINE_HEIGHT: i32 = 16;

/// Measures a font's worst-case single-line pixel footprint from a
/// `VerticalPosition::Top`-anchored position, using the same "all five
/// ASCII descenders (+ a capital, for ascent)" probe string convention
/// `core/src/render/list.rs`'s `NAME_LINE_FOOTPRINT`/`USERNAME_LINE_FOOTPRINT`
/// doc comment describes — except computed here at runtime via
/// `get_rendered_dimensions_aligned` (the same mechanism `screen.rs`'s
/// `text_width` already uses for width) rather than hardcoded from an
/// offline probe. A field's value font varies per field kind (`profont17`
/// for the password field, `helvR12` for everything else), so a single
/// hardcoded constant can't cover every combination the way `list.rs`'s
/// two fixed fonts could — measuring at runtime is what keeps this correct
/// without a probe-per-font-combination.
fn line_height(font: &FontRenderer) -> i32 {
    font.get_rendered_dimensions_aligned("Agjpqy", Point::zero(), VerticalPosition::Top, HorizontalAlignment::Left)
        .unwrap_or(None)
        .map_or(FALLBACK_LINE_HEIGHT, |bbox| bbox.size.height as i32)
}

/// Row-relative Y offset for a field's value line, given its label's font.
fn value_top_offset(label_font: &FontRenderer) -> i32 {
    FIELD_PADDING + line_height(label_font) + LABEL_VALUE_GAP
}

/// Total pixel height of a field row: top padding, label line, the gap,
/// value line, bottom padding. Fields can have different heights (the
/// password field's `profont17` value line is taller than the others'
/// `helvR12`), so this is computed per-field rather than being a single
/// shared constant like list rows' `ROW_HEIGHT`.
fn field_height(label_font: &FontRenderer, value_font: &FontRenderer) -> u32 {
    (FIELD_PADDING + line_height(label_font) + LABEL_VALUE_GAP + line_height(value_font) + FIELD_PADDING) as u32
}

/// Reconciles the detail view's scroll **pixel offset** against a newly
/// focused field's row — the pixel-range analogue of `list.rs`'s
/// `reconcile_top_index` (bead `ai-bitwarden-hw-key-47g`), replacing the
/// retired `scroll_offset_for_focus` (see its old doc comment's git
/// history for why this file used to pin the focused row to the
/// viewport's bottom edge on every render — a `focused`-only pure
/// function had no way to know the view *hadn't* scrolled off past that
/// row, only where it currently is).
///
/// Pixel-based (not row-index-based like `reconcile_top_index`) because
/// this view's rows are variable height — see `field_height`'s doc
/// comment on why a single `ROW_HEIGHT` constant doesn't work here.
///
/// # Why this runs at render time, not in `on_intent`
///
/// Same reasoning as `reconcile_top_index`: `on_intent` never sees
/// `viewport_height` (that's a `Widget::render`-time input, never passed
/// to `on_intent`), so this is called from `render_fields`, fed whatever
/// `scroll` was persisted from the *previous* render. The rule below is
/// an idempotent clamp, so re-running it every render is exactly as
/// correct as running it once per intent would be, just simpler.
///
/// # The rule
///
/// - No rows, or the whole stack already fits (`total_height <=
///   viewport_height`): scroll is always `0`.
/// - `prev_scroll` is first clamped to `max_scroll` (`total_height -
///   viewport_height`) — handles the field stack having shrunk since the
///   last render (e.g. a live sync dropping the uri/notes rows), so a
///   stale scroll can't leave blank space below the last row.
/// - If the focused field's top is above the current window
///   (`field_top < scroll`): scroll up exactly enough to make it the
///   *first* visible pixel row.
/// - If the focused field's bottom is below the current window
///   (`field_bottom > scroll + viewport_height`): scroll down exactly
///   enough to make it the *last* visible pixel row.
/// - Otherwise (the field is already fully within `[scroll, scroll +
///   viewport_height)`): **`scroll` is left unchanged.** This is the
///   actual fix — the old formula recomputed a fresh bottom-anchored
///   scroll position from `focused` alone on every call, so moving focus
///   *up* onto a field that was already fully visible re-pinned it to
///   the viewport's bottom edge anyway (the same defect bead 47g fixed
///   for the list, here in pixel space).
#[must_use]
fn reconcile_scroll_px(prev_scroll: u32, heights: &[u32], focused: usize, viewport_height: u32) -> u32 {
    let total_height: u32 = heights.iter().sum();
    if viewport_height == 0 || total_height <= viewport_height {
        return 0;
    }
    let max_scroll = total_height - viewport_height;
    let mut scroll = prev_scroll.min(max_scroll);

    let field_top: u32 = heights[..focused].iter().sum();
    let field_bottom = field_top + heights[focused];

    if field_top < scroll {
        scroll = field_top;
    } else if field_bottom > scroll + viewport_height {
        scroll = field_bottom - viewport_height;
    }
    // else: the focused field is already fully visible -- leave `scroll`
    // unchanged. THE FIX.

    scroll.min(max_scroll)
}

/// One of a credential's detail fields. Display-only ordering/shape; not
/// `VaultItem` itself, same "widget layer shouldn't know the credential
/// domain beyond this adapter" split `credential_list_view.rs`'s module
/// doc describes for `ListItem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Username,
    Password,
    Website,
    Notes,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Username => "USERNAME",
            Field::Password => "PASSWORD",
            Field::Website => "WEBSITE",
            Field::Notes => "NOTES",
        }
    }

    fn value(self, item: &VaultItem) -> &str {
        match self {
            Field::Username => item.username.as_str(),
            Field::Password => item.password.as_str(),
            Field::Website => item.uri.as_deref().unwrap_or_default(),
            Field::Notes => item.notes.as_deref().unwrap_or_default(),
        }
    }

    /// The font a field's *value* line renders in. The password field
    /// uses the monospaced secret font (see `SecretField`'s doc comment on
    /// why); every other field uses the plain detail-value font.
    fn value_font(self) -> FontRenderer {
        match self {
            Field::Password => font::secret(),
            Field::Username | Field::Website | Field::Notes => font::value(),
        }
    }
}

/// The fields to show for `item`, in display order: USERNAME and PASSWORD
/// always; WEBSITE only if `item.uri` is `Some`; NOTES only if
/// `item.notes` is `Some`. Per the bead spec — a credential with no URI
/// saved doesn't get an empty WEBSITE row, it doesn't get a row at all.
fn available_fields(item: &VaultItem) -> Vec<Field> {
    let mut fields = vec![Field::Username, Field::Password];
    if item.uri.is_some() {
        fields.push(Field::Website);
    }
    if item.notes.is_some() {
        fields.push(Field::Notes);
    }
    fields
}

/// One row of the detail view's internal focus stack: the item-level
/// Autofill action (bead `ai-bitwarden-hw-key-gty.13`, always row/focus
/// index 0, default-focused) followed by the credential's regular fields.
/// See the module doc's "Item-level Autofill" bullet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Autofill,
    Field(Field),
}

/// The full row stack for `item`: [`Row::Autofill`] first, then
/// [`available_fields`]`(item)` wrapped as [`Row::Field`]. Named distinctly
/// from `available_fields` (not `rows`) so it never shadows/gets confused
/// with a local `Vec<Row>` binding at call sites.
fn detail_rows(item: &VaultItem) -> Vec<Row> {
    std::iter::once(Row::Autofill).chain(available_fields(item).into_iter().map(Row::Field)).collect()
}

/// Input-latched feedback shown on the Autofill row after a press —
/// cleared on the next input (any `NavIntent`, or another `Activate`),
/// never on a timer. See
/// [`CredentialDetailView::activate_autofill`]'s doc comment for exactly
/// which of these two variants this widget can actually detect, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutofillFeedback {
    /// The Sequence was dispatched as an `Action::Emit` — renders "Typed
    /// via USB" / "Typed via Bluetooth". The transport is the one chosen
    /// at press time, which the platform pins for the whole request.
    Sent(OutputTransport),
    /// A locally observable reason the row couldn't act (e.g. the
    /// credential disappeared from the store between focus and press) —
    /// renders "Couldn't autofill".
    Failed,
}

/// Builds the field action menu pushed when a focused field is activated
/// (see the module doc). A normal pushed [`Screen`] like
/// `credential_detail_screen`'s own list->detail push in `app.rs` — rotate
/// moves the menu's rows, `Activate` runs whichever row is selected, and a
/// long-press `Back` cancels back to the detail view via `Navigator`'s
/// existing pop handling. No new `NavIntent`, no compositing/overlay.
///
/// Rows per field, per Uma's UX:
/// - `PASSWORD`: "Reveal" (row 0, default-focused -- the safe row, so an
///   accidental double-press on the field can never type the secret) +
///   "Type password".
/// - `USERNAME`: "Type username".
/// - `WEBSITE`: "Type website".
/// - `NOTES`: never reaches here -- the caller (`on_focus`) doesn't push a
///   menu for it.
///
/// "Type X" rows read `store.get(id)` **at activation time** (inside the
/// `on_activate_index` closure), not a value snapshotted when this screen
/// was built -- the live-by-id philosophy `store: Rc<RefCell<VaultStore>>`
/// already uses elsewhere in this module, applied here to minimize how
/// long a plaintext credential field needs to live before being read once
/// and handed to `Action::Emit`.
fn field_action_menu_screen(
    store: Rc<RefCell<VaultStore>>,
    link_state: Rc<Cell<KeyboardIndicator>>,
    id: Uuid,
    field: Field,
    secret: Rc<SecretField>,
) -> Screen {
    let items = match field {
        Field::Password => vec![MenuItem::new("Reveal"), MenuItem::new("Type password")],
        Field::Username => vec![MenuItem::new("Type username")],
        Field::Website => vec![MenuItem::new("Type website")],
        // Unreachable in practice (see the doc comment above): kept as a
        // real, non-panicking case anyway, mirroring `home_screen`'s
        // `_ => Action::None` choice for "this shouldn't happen, but if
        // it somehow does, do nothing" over a `panic!`/`unreachable!` in
        // the render loop.
        Field::Notes => vec![],
    };

    let list = MenuList::new(items).on_activate_index(move |index| {
        match (field, index) {
            (Field::Password, 0) => {
                // The safe row: toggle reveal, then return to the detail
                // view so the (now un/masked) password is immediately
                // visible there -- never types anything. Not gated on
                // `link_state`: revealing is a display-only action, never
                // sent over the keyboard-output link.
                secret.on_focus(FocusEvent::Activated);
                Action::PopView
            }
            (Field::Password, 1) => emit_or_route(&store, &link_state, id, |item| Some(item.password.clone())),
            (Field::Username, 0) => emit_or_route(&store, &link_state, id, |item| Some(item.username.clone())),
            (Field::Website, 0) => emit_or_route(&store, &link_state, id, |item| item.uri.clone()),
            // Unreachable: `items` above only ever has the row counts
            // matched above for each `field`, so `on_activate_index` can
            // never actually be called with any other index.
            _ => Action::None,
        }
    });

    Screen::new(field.label(), vec![Box::new(list)]).with_hint("Hold to go back")
}

/// Reads `field_value(store.get(id))` live and emits it as a `TypeText`
/// `OutputRequest` -- but only when the keyboard-output link is currently
/// `HidLinkState::Connected` (bead `ai-bitwarden-hw-key-gty.7`). Any other
/// link state pushes [`not_connected_screen`] instead of silently doing
/// nothing: per Uma's UX spec, a "Type X" row must never behave like a
/// dead, greyed-out row that quietly no-ops when pressed (see the module
/// doc's "field action menu" section). `link_state` is read live, at
/// activation time, exactly like `store` -- so a link that connects or
/// drops while this menu is open is reflected the moment the row is
/// pressed, not whatever it was when the menu was built.
///
/// Falls back to popping back to the detail view (which renders its own
/// "this item was removed" state) if the credential has disappeared out
/// from under the menu since it was opened -- unchanged from before this
/// bead, and only reachable once `link_state` has already cleared the
/// `Connected` gate above.
fn emit_or_route(
    store: &Rc<RefCell<VaultStore>>,
    link_state: &Rc<Cell<KeyboardIndicator>>,
    id: Uuid,
    field_value: impl FnOnce(&VaultItem) -> Option<String>,
) -> Action {
    if !link_state.get().connected() {
        return not_connected(link_state.get().state);
    }
    match store.borrow().get(id).and_then(field_value) {
        Some(value) => Action::Emit(OutputRequest { body: OutputRequestBody::TypeText(value) }),
        None => Action::PopView,
    }
}

/// Pushed by [`emit_or_route`] instead of emitting, when the keyboard-
/// output link isn't `Connected` -- a real, pushable message screen
/// (mirrors `app.rs`'s `placeholder_screen` shape: a real `Screen`, not a
/// disabled row), per Uma's "route to a 'no keyboard connected' affordance,
/// never a dead row" spec. Deliberately a plain [`MessageView`], not yet
/// the real pairing flow -- that's bead `ai-bitwarden-hw-key-gty.10`; this
/// is the proportionate "simple inline message" version the bead
/// description explicitly calls out as sufficient for now.
fn not_connected(state: HidLinkState) -> Action {
    Action::PushView(Box::new(move || not_connected_screen(state)))
}

/// `Unavailable`: Bluetooth is off, so only USB can help.
fn not_connected_screen(state: HidLinkState) -> Screen {
    let view = MessageView::new("No computer connected")
        .with_icon(icon::LINK_BROKEN)
        .with_icon_color(palette::TEXT_SECONDARY)
        .with_subline(if state == HidLinkState::Unavailable {
            "Bluetooth is off. Plug in USB"
        } else {
            "Plug in USB or connect Bluetooth"
        });
    Screen::new("Not Connected", vec![Box::new(view)]).with_hint("Hold to go back")
}

/// The credential detail screen's content widget. See the module doc for
/// the full design.
pub struct CredentialDetailView {
    store: Rc<RefCell<VaultStore>>,
    id: Uuid,
    /// The index (into that render's `available_fields(item)`) of the
    /// internally focused field. `Cell`, not a plain field, for the same
    /// reason `CredentialListView::selected_id`/`last_index` are `Cell`s:
    /// `Widget::render` (`&self`) still needs to clamp/resolve this
    /// against the live item's current field count on every call, since a
    /// store mutation can land between any two renders without an
    /// intervening `on_intent` call.
    focused_field: Cell<usize>,
    /// The scroll offset (in pixels) currently at the top of the field
    /// viewport — the persistent scroll state bead `ai-bitwarden-hw-key-8kx`
    /// adds so auto-scroll only happens at the viewport edges, not on
    /// every focus move. `Cell` for the same reason `focused_field` is:
    /// reconciled inside `render_fields` (`&self`) via
    /// [`reconcile_scroll_px`] — see that function's doc comment for why
    /// this reconciliation belongs in `render`, not `on_intent`.
    scroll_px: Cell<u32>,
    /// `Rc`, not a plain field, so [`field_action_menu_screen`]'s "Reveal"
    /// row (built in a `PushView` closure that outlives this method call
    /// and is owned by a *different* `Screen` on the navigator stack) can
    /// still toggle the exact same reveal state this widget renders from —
    /// the same "share the handle, not a snapshot" reasoning
    /// `store: Rc<RefCell<VaultStore>>` already uses. `SecretField`'s own
    /// methods all take `&self` (its reveal flag is a `Cell`), so `Rc`
    /// alone (no `RefCell`) is enough.
    secret: Rc<SecretField>,
    /// The keyboard-output link state, shared live with `App` (bead
    /// `ai-bitwarden-hw-key-gty.7`) -- read for `chrome_contribution`'s
    /// `ble` glyph, and cloned into each [`field_action_menu_screen`] this
    /// view pushes so its "Type X" rows can gate on it at activation time
    /// (see [`emit_or_route`]).
    link_state: Rc<Cell<KeyboardIndicator>>,
    /// Input-latched feedback for the Autofill row (bead
    /// `ai-bitwarden-hw-key-gty.13`) — see [`AutofillFeedback`] and
    /// [`Self::activate_autofill`]. `Cell`, not a plain field, for the
    /// same `&self`-in-`render`/`on_focus` reason `focused_field` is.
    autofill_feedback: Cell<Option<AutofillFeedback>>,
    /// Whether this widget currently holds the screen's top-level focus.
    /// Always `true` in practice once the screen is pushed (this is the
    /// screen's one and only widget — see the module doc), but tracked
    /// explicitly (mirroring `CredentialListView::focused`) rather than
    /// assumed, so a hypothetical future multi-widget detail screen
    /// wouldn't silently paint focus highlighting while unfocused.
    focused: bool,
}

impl CredentialDetailView {
    #[must_use]
    pub fn new(store: Rc<RefCell<VaultStore>>, link_state: Rc<Cell<KeyboardIndicator>>, id: Uuid) -> Self {
        Self {
            store,
            id,
            focused_field: Cell::new(0),
            scroll_px: Cell::new(0),
            secret: Rc::new(SecretField::new()),
            link_state,
            autofill_feedback: Cell::new(None),
            focused: false,
        }
    }

    /// The credential id this view is showing. Exposed for tests/
    /// diagnostics; not needed by any production caller today.
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Clamps `focused_field` to `[0, field_count)` (or `None` if
    /// `field_count == 0`) and returns the resolved index. Unlike
    /// `CredentialListView::resolve_selection`, this clamps by position
    /// only (fields have no identity to track across a live field-count
    /// change) — an edge case not exercised by the bead's spec (a
    /// credential's own uri/notes presence changing mid-view), so the
    /// simpler behavior is deliberate, not an oversight.
    fn resolve_focus(&self, field_count: usize) -> Option<usize> {
        if field_count == 0 {
            self.focused_field.set(0);
            return None;
        }
        let clamped = self.focused_field.get().min(field_count - 1);
        self.focused_field.set(clamped);
        Some(clamped)
    }

    /// Moves the internally focused field by `delta`, **clamped** (not
    /// wrapping) at `[0, fields.len())` — per the bead spec, distinct from
    /// `CredentialListView`'s row selection (also clamped) and
    /// `Screen::focus_next`/`focus_previous`'s top-level wrap-around.
    ///
    /// If focus is leaving the password field (for any other field),
    /// forwards `FocusEvent::Lost` to the `SecretField` — the "auto
    /// re-mask on blur" requirement. Takes `&self`: both `focused_field`
    /// and `SecretField`'s reveal flag are `Cell`s, so this needs no
    /// exclusive borrow of `self`, which is what lets `on_intent` call it
    /// while still holding the `Ref` from `self.store.borrow()` — the
    /// same pattern `CredentialListView::on_intent`/`move_selection` uses.
    fn move_focus(&self, rows: &[Row], delta: i32) {
        if rows.is_empty() {
            return;
        }
        let current = self.resolve_focus(rows.len()).unwrap_or(0) as i32;
        let len = rows.len() as i32;
        let next = (current + delta).clamp(0, len - 1) as usize;

        if rows[current as usize] == Row::Field(Field::Password) && rows[next] != Row::Field(Field::Password) {
            self.secret.on_focus(FocusEvent::Lost);
        }
        self.focused_field.set(next);
    }

    /// Handles `Activate` on the Autofill row (see the module doc's
    /// "Item-level Autofill" bullet). Connected-gated exactly like
    /// [`emit_or_route`]'s "Type X" rows: routes to [`not_connected_screen`]
    /// instead of emitting when the link isn't `Connected`, read live at
    /// press time. When `Connected`, emits ONE atomic
    /// `Sequence[Type(username), Key(Tab), Type(password)]` — never
    /// auto-submitting with `Key(Enter)` (see the module doc on why).
    ///
    /// # The feedback latch is an honest approximation, not a completion
    /// signal
    ///
    /// Sets `autofill_feedback` to `Sent` ("Typed via USB/Bluetooth") the moment the
    /// `Sequence` is dispatched as an `Action::Emit` — this is the
    /// earliest, and ONLY, point in the current architecture where this
    /// widget can react at all: `Action::Emit` is fire-and-forget
    /// (`Navigator::take_output`/`run.rs`'s drain calls
    /// `Platform::keyboard().type_text()` later, on a separate pass, with
    /// no return path back to the widget that requested it — see
    /// `KeyboardOutput::type_text`'s doc comment). So this can only ever
    /// report "dispatched", never "the host actually received it" —
    /// exactly the gap Uma's own design comment already flags as a "KNOWN
    /// SEAM LIMIT ... richer completion channel is a separate future
    /// decision." `Failed` ("Couldn't autofill") is therefore only wired
    /// to a condition this widget CAN observe locally without that
    /// channel: the credential having disappeared from the store between
    /// the row being focused and pressed (mirrors `emit_or_route`'s
    /// existing gone-credential fallback). A future completion channel
    /// (threading `KeyboardOutput::type_text`'s real `bool` back through
    /// `Action`/`Navigator`) would let `Failed` also cover a live enqueue
    /// rejection (e.g. a full outbound queue) — that's a framework-level
    /// (`Action` shape) change, out of this bead's scope, flagged here
    /// rather than hacked around.
    fn activate_autofill(&self) -> Action {
        if !self.link_state.get().connected() {
            return not_connected(self.link_state.get().state);
        }

        if let Some(item) = self.store.borrow().get(self.id) {
            let steps =
                vec![OutputStep::Type(item.username.clone()), OutputStep::Key(HidKey::Tab), OutputStep::Type(item.password.clone())];
            self.autofill_feedback.set(Some(AutofillFeedback::Sent(self.link_state.get().transport)));
            Action::Emit(OutputRequest { body: OutputRequestBody::Sequence(steps) })
        } else {
            self.autofill_feedback.set(Some(AutofillFeedback::Failed));
            Action::None
        }
    }

    /// Maps the store's `SyncStatus` to the chrome's semantic
    /// `ChromeStatus`, identically to `CredentialListView::chrome_status` —
    /// both widgets report the same app-wide sync health, just from
    /// whichever screen currently has focus.
    fn chrome_status(&self) -> ChromeStatus {
        match self.store.borrow().status() {
            Some(SyncStatus::Synced) => ChromeStatus::Success,
            Some(SyncStatus::Error(_)) => ChromeStatus::Error,
            Some(SyncStatus::Empty) | None => ChromeStatus::Neutral,
        }
    }

    fn render_fields(&self, area: Rectangle, item: &VaultItem, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let rows = detail_rows(item);
        let focused_index = self.resolve_focus(rows.len());
        let label_font = font::label();
        let heights: Vec<u32> = rows
            .iter()
            .map(|row| match row {
                Row::Autofill => crate::render::menu::row_height(),
                Row::Field(field) => field_height(&label_font, &field.value_font()),
            })
            .collect();

        // "Only scroll at the viewport edges" (bead 47g's rule, pixel-range
        // variant here per bead 8kx) -- see `reconcile_scroll_px`'s doc
        // comment for the full rule and why this reconciliation happens
        // here, in `render`, rather than in `on_intent` (which has no
        // viewport dimensions to work with). Needed at all because four
        // stacked fields (label + value each) routinely don't all fit the
        // content area at once (e.g. USERNAME/PASSWORD/WEBSITE/NOTES on a
        // 320x170 panel): without this, navigating focus onto NOTES could
        // leave it permanently off-screen with no way to see what's
        // focused.
        let scroll = match focused_index {
            Some(index) => {
                let scroll = reconcile_scroll_px(self.scroll_px.get(), &heights, index, area.size.height);
                self.scroll_px.set(scroll);
                scroll
            }
            None => 0,
        };

        // Clip once to `area` (not per-row): a row scrolled partially
        // above/below the content area must still have its visible slice
        // drawn, not be skipped outright — the same reason
        // `CredentialListView::render_list` clips to the whole `rows_area`
        // up front rather than per-row.
        let mut clipped = target.clipped(&area);

        let mut y = area.top_left.y - scroll as i32;
        let bottom = area.top_left.y + area.size.height as i32;

        for (index, row) in rows.iter().enumerate() {
            let height = heights[index];
            let row_bottom = y + height as i32;

            // Skip rows fully outside the viewport — mirrors
            // `VerticalList::render`'s identical early-out; `clipped`
            // would drop their pixels anyway, but there's no point issuing
            // draw calls for off-screen rows.
            if row_bottom > area.top_left.y && y < bottom {
                let row_rect = Rectangle::new(Point::new(area.top_left.x, y), Size::new(area.size.width, height));
                let is_focused = self.focused && focused_index == Some(index);
                match row {
                    Row::Autofill => self.render_autofill_row(row_rect, is_focused, &mut clipped)?,
                    Row::Field(field) => self.render_field(row_rect, *field, item, is_focused, &mut clipped)?,
                }
            }

            y += height as i32;
        }

        Ok(())
    }

    /// Renders the Autofill row (see the module doc's "Item-level
    /// Autofill" bullet): the same chip-less, single-line, vertically-
    /// centered action-row style [`crate::render::menu`] introduces for the
    /// restyled field action menu (bead `ai-bitwarden-hw-key-gty.13`), just
    /// in [`font::name`] (bold) rather than [`font::value`] — visually more
    /// prominent than a plain "Reveal"/"Type X" menu row, since this is
    /// the one press most users actually want.
    ///
    /// The label reflects, in priority order: an active
    /// [`AutofillFeedback`] latch (sticks until the next input — see
    /// [`Self::activate_autofill`]), else the live `link_state` ("Autofill"
    /// when `Connected`, "Connect to autofill" otherwise, mirroring
    /// [`emit_or_route`]'s not-connected relabeling for "Type X" rows).
    fn render_autofill_row<D>(&self, row_rect: Rectangle, is_focused: bool, target: &mut D) -> Result<(), Infallible>
    where
        D: embedded_graphics::draw_target::DrawTarget<Color = embedded_graphics::pixelcolor::Rgb565, Error = Infallible>,
    {
        let label = match self.autofill_feedback.get() {
            Some(AutofillFeedback::Sent(OutputTransport::Usb)) => "Typed via USB",
            Some(AutofillFeedback::Sent(OutputTransport::Ble)) => "Typed via Bluetooth",
            Some(AutofillFeedback::Failed) => "Couldn't autofill",
            None if self.link_state.get().connected() => "Autofill",
            None => "Connect to autofill",
        };
        crate::render::menu::draw_row(target, row_rect, label, palette::TEXT_PRIMARY, &font::name(), is_focused, crate::render::menu::Trailing::Caret)
    }

    fn render_field<D>(
        &self,
        row_rect: Rectangle,
        field: Field,
        item: &VaultItem,
        is_focused: bool,
        target: &mut D,
    ) -> Result<(), Infallible>
    where
        D: embedded_graphics::draw_target::DrawTarget<Color = embedded_graphics::pixelcolor::Rgb565, Error = Infallible>,
    {
        let mut clipped = target.clipped(&row_rect);

        if is_focused {
            crate::render::theme::draw_selection(row_rect, &mut clipped)?;
        } else {
            let divider = Rectangle::new(
                Point::new(row_rect.top_left.x, row_rect.top_left.y + row_rect.size.height as i32 - 1),
                Size::new(row_rect.size.width, 1),
            );
            divider.into_styled(PrimitiveStyle::with_fill(palette::DIVIDER)).draw(&mut clipped)?;
        }

        let label_font = font::label();
        let label_x = row_rect.top_left.x + FIELD_SIDE_MARGIN;
        let label_y = row_rect.top_left.y + FIELD_PADDING;
        let _ = label_font.render_aligned(
            field.label(),
            Point::new(label_x, label_y),
            VerticalPosition::Top,
            HorizontalAlignment::Left,
            FontColor::Transparent(palette::TEXT_SECONDARY),
            &mut clipped,
        );

        let value_y = row_rect.top_left.y + value_top_offset(&label_font);
        let value_width = row_rect.size.width.saturating_sub((FIELD_SIDE_MARGIN as u32) * 2);
        let value_area = Rectangle::new(
            Point::new(row_rect.top_left.x + FIELD_SIDE_MARGIN, value_y),
            Size::new(value_width, line_height(&field.value_font()) as u32),
        );

        if field == Field::Password {
            self.secret.render(value_area, item.password.as_str(), &mut clipped)?;
        } else {
            let value_font = field.value_font();
            let _ = value_font.render_aligned(
                field.value(item),
                value_area.top_left,
                VerticalPosition::Top,
                HorizontalAlignment::Left,
                FontColor::Transparent(palette::TEXT_PRIMARY),
                &mut clipped,
            );
        }

        Ok(())
    }
}

impl Widget for CredentialDetailView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    /// Always `true`, for the same "focus-init runs once" reason
    /// `CredentialListView::is_focusable` is: this is the screen's only
    /// widget, and it must be focusable the instant it's pushed regardless
    /// of the live item's current field count (which could in principle be
    /// zero for a moment if the item is already gone at push time).
    fn is_focusable(&self) -> bool {
        true
    }

    fn on_sleep(&mut self) {
        self.secret.on_focus(FocusEvent::Lost);
    }

    fn on_focus(&mut self, event: FocusEvent) -> Action {
        match event {
            FocusEvent::Gained => {
                self.focused = true;
                Action::None
            }
            FocusEvent::Lost => {
                self.focused = false;
                // Defensive, not load-bearing today: this screen never
                // actually loses top-level focus while it exists (it's the
                // screen's one widget), but forcing the secret hidden here
                // too keeps the invariant "a secret is only ever visible
                // while its field is genuinely in view" true even if a
                // future multi-widget detail screen changes that.
                self.secret.on_focus(FocusEvent::Lost);
                self.autofill_feedback.set(None);
                Action::None
            }
            FocusEvent::Activated => {
                // Clear any stale Autofill feedback latch before deciding
                // what this Activate does -- "input-latched ... holds
                // until the next input" (the module doc's Autofill
                // section) means ANY subsequent input clears it, not just
                // another rotate; `activate_autofill` (below) re-sets it
                // fresh if this Activate is itself the Autofill row.
                self.autofill_feedback.set(None);

                // Scoped so the `Ref` (from `store.borrow()`) drops before
                // this match's other arms need to move `self.store` (an
                // `Rc` clone, not the `Ref`) into the pushed screen's
                // closure, or re-borrow it inside `activate_autofill` --
                // `resolve_focus` only needs `&self`, which a live
                // immutable borrow of `self.store` doesn't conflict with,
                // but there is no reason to hold it any longer than this
                // lookup needs.
                let focused_row = {
                    let store = self.store.borrow();
                    store.get(self.id).and_then(|item| {
                        let rows = detail_rows(item);
                        self.resolve_focus(rows.len()).map(|index| rows[index])
                    })
                };

                match focused_row {
                    // NOTES has no menu (see the module doc): nothing is
                    // defined to reveal or type for it yet, so activating
                    // it stays the same no-op it always was.
                    None | Some(Row::Field(Field::Notes)) => Action::None,
                    Some(Row::Autofill) => self.activate_autofill(),
                    Some(Row::Field(field)) => {
                        let store = Rc::clone(&self.store);
                        let link_state = Rc::clone(&self.link_state);
                        let id = self.id;
                        let secret = Rc::clone(&self.secret);
                        Action::PushView(Box::new(move || field_action_menu_screen(store, link_state, id, field, secret)))
                    }
                }
            }
        }
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        // Any rotate clears a stale Autofill feedback latch too -- see the
        // matching comment in the `Activated` arm above.
        self.autofill_feedback.set(None);
        let store = self.store.borrow();
        if let Some(item) = store.get(self.id) {
            let rows = detail_rows(item);
            match intent {
                NavIntent::Next => self.move_focus(&rows, 1),
                NavIntent::Prev => self.move_focus(&rows, -1),
                NavIntent::NextN(n) => self.move_focus(&rows, i32::from(n)),
                NavIntent::Activate | NavIntent::Back => {}
            }
        }
        Action::None
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let item = self.store.borrow().get(self.id).cloned();
        if let Some(item) = item {
            return self.render_fields(area, &item, target);
        }

        MessageView::new("This item was removed")
            .with_icon(icon::SHIELD)
            .with_icon_color(palette::STATUS_ERROR)
            .with_subline("Hold to go back")
            .render(area, target)
    }

    /// The credential's live name as the title, a hint that reflects the
    /// focused field (the `SecretField`'s own reveal-state hint while
    /// PASSWORD is focused, a generic field-navigation hint otherwise),
    /// and the same sync-status dot the list shows.
    fn chrome_contribution(&self) -> Option<ChromeContribution> {
        let store = self.store.borrow();
        let item = store.get(self.id);

        let title = item.map(|item| item.name.clone());
        let hint = match item {
            None => "Hold to go back".to_string(),
            Some(item) => {
                let rows = detail_rows(item);
                match self.resolve_focus(rows.len()).and_then(|index| rows.get(index).copied()) {
                    Some(Row::Field(Field::Password)) => self.secret.hint().to_string(),
                    Some(Row::Autofill | Row::Field(Field::Username | Field::Website | Field::Notes)) | None => {
                        "Rotate to switch fields - Hold to go back".to_string()
                    }
                }
            }
        };

        Some(ChromeContribution {
            title,
            readout: None,
            hint: Some(hint),
            status: Some(self.chrome_status()),
            keyboard: Some(self.link_state.get()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Screen;
    use embedded_graphics::prelude::{OriginDimensions, RgbColor};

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

    fn full_item(name: &str) -> VaultItem {
        VaultItem {
            uri: Some(format!("https://{name}.example.com")),
            notes: Some("some notes".to_string()),
            ..item(name)
        }
    }

    fn store_with(items: Vec<VaultItem>) -> Rc<RefCell<VaultStore>> {
        let store = Rc::new(RefCell::new(VaultStore::new()));
        store.borrow_mut().apply_sync_ok(items);
        store
    }

    /// A fresh, independently-settable `HidLinkState` cell for tests that
    /// don't care about link state -- `Connected`, so every existing "Type
    /// X" test in this module keeps emitting exactly as it did before bead
    /// `ai-bitwarden-hw-key-gty.7` added the gate. Tests that specifically
    /// exercise the gate (see the `link_state_gating_tests` module) build
    /// and set their own cell instead.
    fn stub_link_state() -> Rc<Cell<KeyboardIndicator>> {
        Rc::new(Cell::new(HidLinkState::Connected.into()))
    }

    const AREA: Rectangle = Rectangle::new(Point::new(0, 0), Size::new(320, 150));

    #[test]
    fn available_fields_omits_website_and_notes_when_absent() {
        let sparse = item("GitHub");
        assert_eq!(available_fields(&sparse), vec![Field::Username, Field::Password]);

        let full = full_item("GitHub");
        assert_eq!(available_fields(&full), vec![Field::Username, Field::Password, Field::Website, Field::Notes]);
    }

    #[test]
    fn is_always_focusable() {
        let store = store_with(vec![item("GitHub")]);
        let id = store.borrow().items()[0].id;
        let view = CredentialDetailView::new(store, stub_link_state(), id);
        assert!(view.is_focusable());
    }

    #[test]
    fn field_focus_starts_at_zero_and_clamps_instead_of_wrapping() {
        // Row 0 is now Autofill (bead `ai-bitwarden-hw-key-gty.13`); the
        // full-item row stack is [Autofill, Username, Password, Website,
        // Notes] -- 5 rows.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);

        assert_eq!(view.resolve_focus(5), Some(0)); // Autofill, default-focused

        view.on_intent(NavIntent::Prev); // clamp below zero
        assert_eq!(view.resolve_focus(5), Some(0));

        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        assert_eq!(view.resolve_focus(5), Some(4)); // Notes, the last row

        view.on_intent(NavIntent::Next); // clamp at the end, does not wrap to 0
        assert_eq!(view.resolve_focus(5), Some(4));
    }

    #[test]
    fn field_focus_clamps_down_when_the_live_field_count_shrinks() {
        // Focus Notes (index 4 of 5, with Autofill at index 0), then a
        // live sync drops uri/notes -- the widget must clamp rather than
        // panic on an out-of-range index.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store.clone(), stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);
        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        view.on_intent(NavIntent::Next);
        assert_eq!(view.resolve_focus(5), Some(4));

        let mut sparse = item("GitHub");
        sparse.id = id;
        store.borrow_mut().apply_sync_ok(vec![sparse]);

        // Only Autofill+Username+Password now (3 rows); resolving against
        // that live count must clamp, not panic or stay at an invalid
        // index 4.
        assert_eq!(view.resolve_focus(3), Some(2));
    }

    #[test]
    fn activating_the_password_field_pushes_an_action_menu_instead_of_toggling_reveal_directly() {
        // Migrated behavior (bead `ai-bitwarden-hw-key-gty.4`): `Activate`
        // no longer flips the secret reveal flag on the field itself --
        // it opens the field action menu instead (see the module doc).
        // The menu's own "Reveal" row is what now performs the toggle --
        // proved through a real `Navigator` by the
        // `field_action_menu_tests` module below, since that's the only
        // way the pushed `Screen` this returns actually gets applied.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);
        view.on_intent(NavIntent::Next); // Autofill -> Username
        view.on_intent(NavIntent::Next); // Username -> Password
        assert_eq!(view.resolve_focus(5), Some(2));

        let action = view.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::PushView(_)), "activating a field must push its action menu");
        assert!(!view.secret.is_revealed(), "opening the menu must not itself reveal the secret");
    }

    #[test]
    fn activating_the_notes_field_remains_a_no_op() {
        // NOTES gets no menu (see the module doc's "field action menu"
        // bullet) -- Activate on it is unchanged from before this bead.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);
        view.on_intent(NavIntent::Next); // Autofill -> Username
        view.on_intent(NavIntent::Next); // Password
        view.on_intent(NavIntent::Next); // Website
        view.on_intent(NavIntent::Next); // Notes
        assert_eq!(view.resolve_focus(5), Some(4));

        let action = view.on_focus(FocusEvent::Activated);
        assert!(matches!(action, Action::None), "activating NOTES must stay a no-op");
    }

    #[test]
    fn moving_focus_away_from_the_revealed_password_field_re_masks_it() {
        // Drives `secret.on_focus(Activated)` directly (the exact call
        // the menu's "Reveal" row makes) rather than through
        // `view.on_focus(Activated)`, since that now opens the menu
        // instead of toggling reveal itself -- this test's real subject
        // (the auto-re-mask-on-blur behavior in `move_focus`) doesn't
        // depend on *how* reveal got toggled.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);
        view.on_intent(NavIntent::Next); // Autofill -> Username
        view.on_intent(NavIntent::Next); // Username -> Password
        view.secret.on_focus(FocusEvent::Activated);
        assert!(view.secret.is_revealed());

        view.on_intent(NavIntent::Next); // Password -> Website: must re-mask
        assert!(!view.secret.is_revealed());
    }

    #[test]
    fn renders_all_present_fields_with_labels_and_values_visible() {
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let view = CredentialDetailView::new(store, stub_link_state(), id);

        let mut fb = FrameBuffer565::new(320, 170);
        view.render(AREA, &mut fb).unwrap();

        let any_label_ink = fb.pixels().any(|p| p.1 == palette::TEXT_SECONDARY);
        assert!(any_label_ink, "field labels should render in the muted label color");
        let any_value_ink = fb.pixels().any(|p| p.1 == palette::TEXT_PRIMARY);
        assert!(any_value_ink, "field values should render in the primary text color");
    }

    mod reconcile_scroll_px_tests {
        use super::super::reconcile_scroll_px;

        // Mirrors `render/list.rs`'s `reconcile_top_index_tests`, in
        // pixel space: each trace checked directly against the pure
        // function rather than through the widget, so the exact rule is
        // pinned down unambiguously.

        #[test]
        fn scrolls_down_the_minimum_to_reveal_a_field_below_the_viewport() {
            // Four 20px-tall rows, a 50px viewport (2.5 rows visible).
            // Focusing row 3 (bottom [60, 80)) from scroll=0 must scroll
            // down exactly enough to make its bottom the viewport's
            // bottom edge: 80 - 50 = 30.
            let heights = [20, 20, 20, 20];
            assert_eq!(reconcile_scroll_px(0, &heights, 3, 50), 30);
        }

        #[test]
        fn scrolls_up_the_minimum_to_reveal_a_field_above_the_viewport() {
            // Continuing from scroll=30 (window [30, 80)): focusing row 0
            // (top=0, above the window) scrolls up so it becomes the
            // first visible pixel row.
            let heights = [20, 20, 20, 20];
            assert_eq!(reconcile_scroll_px(30, &heights, 0, 50), 0);
        }

        #[test]
        fn leaves_scroll_unchanged_when_the_focused_field_is_already_fully_visible() {
            // THE FIX: with scroll=20 (window [20, 70)), focusing row 1
            // ([20, 40), fully inside) or row 2 ([40, 60), fully inside)
            // must never change scroll -- this is exactly what the old
            // bottom-anchored formula got wrong (it re-pinned to the
            // viewport bottom on every focus move regardless of whether
            // the row was already visible).
            let heights = [20, 20, 20, 20];
            assert_eq!(reconcile_scroll_px(20, &heights, 1, 50), 20);
            assert_eq!(reconcile_scroll_px(20, &heights, 2, 50), 20);
        }

        #[test]
        fn a_shrinking_field_stack_clamps_scroll_so_there_is_no_blank_space_below_the_last_row() {
            // The field stack shrank to 2 rows (e.g. a live sync dropping
            // uri/notes) while scroll was still 30 from a taller stack --
            // max_scroll is now 40-30=10, so scroll must clamp down to
            // 10, not leave the viewport rendering blank space below the
            // last row.
            let heights = [20, 20];
            assert_eq!(reconcile_scroll_px(30, &heights, 1, 30), 10);
        }

        #[test]
        fn zero_or_fitting_total_height_always_reports_scroll_zero() {
            let heights = [20, 20];
            assert_eq!(reconcile_scroll_px(30, &heights, 1, 100), 0); // total (40) fits in viewport (100)
            assert_eq!(reconcile_scroll_px(30, &heights, 1, 0), 0); // zero viewport
        }

        #[test]
        fn regression_8kx_moving_below_the_window_then_back_up_one_row_leaves_scroll_unchanged() {
            // The exact detail-view analogue of bead 47g's list bug
            // (bead 8kx), reproduced against the pure function directly:
            // focus advances far enough that the window has to scroll,
            // then focus moves back up ONE row that is still inside that
            // window -- scroll must stay exactly where it was, not
            // recompute a fresh bottom-anchored position from the new
            // `focused` alone.
            let heights = [20, 20, 20, 20, 20]; // 5 rows, 100px total
            let viewport = 50;

            let mut scroll = 0;
            for focused in 0..=3 {
                scroll = reconcile_scroll_px(scroll, &heights, focused, viewport);
            }
            assert_eq!(scroll, 30, "sanity check: the window should have scrolled to keep row 3 ([60,80)) visible");

            let scroll_before_prev = scroll;
            let scroll_after_prev = reconcile_scroll_px(scroll, &heights, 2, viewport);
            assert_eq!(
                scroll_after_prev, scroll_before_prev,
                "moving back into an already-visible row must not scroll the view"
            );
        }
    }

    #[test]
    fn moving_focus_up_to_an_already_visible_field_does_not_re_pin_scroll_to_the_bottom() {
        // Widget-level version of the `reconcile_scroll_px_tests`
        // regression above: drives the real `CredentialDetailView`
        // through focus moves and renders, inspecting the persisted
        // `scroll_px` Cell directly (same technique the existing tests
        // use for `view.secret`'s private state).
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);

        let short_area = Rectangle::new(Point::new(0, 0), Size::new(320, 90));
        let mut fb = FrameBuffer565::new(320, 170);

        // Autofill -> Username -> Password -> Website -> Notes: each Next
        // re-renders, reconciling scroll forward as focus reaches the
        // bottom.
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut fb).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut fb).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut fb).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut fb).unwrap();
        assert_eq!(view.resolve_focus(5), Some(4)); // Notes

        let scroll_at_notes = view.scroll_px.get();
        assert!(scroll_at_notes > 0, "scrolling onto Notes in a short viewport must scroll down");

        // Move back up ONE field, to Website -- if Website is still
        // fully visible in the current window, scroll must NOT jump back
        // to a bottom-anchored position (the bug this bead fixes).
        view.on_intent(NavIntent::Prev);
        view.render(short_area, &mut fb).unwrap();
        assert_eq!(view.resolve_focus(5), Some(3)); // Website

        let scroll_at_website = view.scroll_px.get();
        assert!(
            scroll_at_website <= scroll_at_notes,
            "moving focus up must never increase scroll (old bug re-pinned to the bottom on every move)"
        );
    }

    /// Dumps `fb` to a PNG (3x nearest-neighbor zoom, same technique
    /// `core/tests/render_png_dump.rs` uses for the list) in the OS temp
    /// dir, for visual inspection. Not cleaned up by the caller.
    fn dump_png(fb: &FrameBuffer565, suffix: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("bhk-core-8kx-detail-scroll-{suffix}.png"));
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

    /// Visual verification companion to the pixel-check test above:
    /// dumps a real PNG of the exact same repro -- focus scrolled down to
    /// Notes, then moved back up to Website -- so the fix can be
    /// eyeballed, not just asserted on.
    #[test]
    fn visual_dump_moving_focus_up_shows_the_field_revealed_in_place() {
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);

        let short_area = Rectangle::new(Point::new(0, 0), Size::new(320, 90));

        // `scratch` drives the incremental focus/scroll reconciliation
        // (rendering once per intent, exactly as `App`'s real per-frame
        // loop does) but its pixels are thrown away: this raw
        // widget-level `render` call -- unlike production's
        // `Navigator::render`, which clears to `palette::BACKGROUND`
        // every frame -- doesn't clear on its own, so reusing one buffer
        // across renders leaves stale pixels behind. Each PNG snapshot
        // below re-renders the already-settled state once more into a
        // fresh buffer (idempotent -- same focus/scroll in, same layout
        // out) purely to get a clean frame to dump.
        let mut scratch = FrameBuffer565::new(320, 170);
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut scratch).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut scratch).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut scratch).unwrap();
        view.on_intent(NavIntent::Next);
        view.render(short_area, &mut scratch).unwrap();
        assert_eq!(view.resolve_focus(5), Some(4)); // Notes, scrolled to the bottom

        let mut fb_notes = FrameBuffer565::new(320, 170);
        view.render(short_area, &mut fb_notes).unwrap();
        let path_notes = dump_png(&fb_notes, "1-notes-focused");

        view.on_intent(NavIntent::Prev);
        view.render(short_area, &mut scratch).unwrap();
        assert_eq!(view.resolve_focus(5), Some(3)); // Website, moved back up

        let mut fb_website = FrameBuffer565::new(320, 170);
        view.render(short_area, &mut fb_website).unwrap();
        let path_website = dump_png(&fb_website, "2-website-focused");

        eprintln!("wrote {} and {}", path_notes.display(), path_website.display());
    }

    #[test]
    fn focusing_a_field_that_would_otherwise_overflow_scrolls_it_into_view() {
        // Four stacked fields (USERNAME/PASSWORD/WEBSITE/NOTES) routinely
        // don't all fit a short viewport at once — without auto-scroll
        // (mirroring `list.rs`'s `scroll_offset_for_selection`), navigating
        // focus onto NOTES would leave it permanently off-screen with no
        // visible focus highlight anywhere.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);

        let short_area = Rectangle::new(Point::new(0, 0), Size::new(320, 90));

        view.on_intent(NavIntent::Next); // Autofill -> Username
        view.on_intent(NavIntent::Next); // Password
        view.on_intent(NavIntent::Next); // Website
        view.on_intent(NavIntent::Next); // Notes (last row)
        assert_eq!(view.resolve_focus(5), Some(4));

        let mut fb = FrameBuffer565::new(320, 170);
        view.render(short_area, &mut fb).unwrap();

        let any_focus_highlight = fb.pixels().any(|p| p.1 == palette::SURFACE_ELEVATED);
        assert!(any_focus_highlight, "the focused (Notes) field must be scrolled into view, not left off-screen");
    }

    #[test]
    fn website_and_notes_rows_are_absent_when_the_credential_has_none() {
        let sparse = item("GitHub"); // uri: None, notes: None
        let id = sparse.id;
        let store = store_with(vec![sparse.clone()]);
        let sparse_view = CredentialDetailView::new(Rc::clone(&store), stub_link_state(), id);

        let full = full_item("GitHub");
        let full_store = store_with(vec![VaultItem { id, ..full }]);
        let full_view = CredentialDetailView::new(full_store, stub_link_state(), id);

        let mut fb_sparse = FrameBuffer565::new(320, 170);
        sparse_view.render(AREA, &mut fb_sparse).unwrap();
        let mut fb_full = FrameBuffer565::new(320, 170);
        full_view.render(AREA, &mut fb_full).unwrap();

        let sparse_pixels: Vec<_> = fb_sparse.pixels().map(|p| p.1).collect();
        let full_pixels: Vec<_> = fb_full.pixels().map(|p| p.1).collect();
        assert_ne!(sparse_pixels, full_pixels, "a credential with a uri/notes must render more than one without");
    }

    #[test]
    fn gone_state_renders_when_the_id_is_absent_from_the_store() {
        let store = store_with(vec![item("GitHub")]); // some other item
        let missing_id = Uuid::new_v4();
        let view = CredentialDetailView::new(store, stub_link_state(), missing_id);

        let mut fb = FrameBuffer565::new(320, 170);
        view.render(AREA, &mut fb).unwrap();

        let any_error_icon_ink = fb.pixels().any(|p| p.1 == palette::STATUS_ERROR);
        assert!(any_error_icon_ink, "the gone-state icon should render in the error color");
    }

    #[test]
    fn gone_state_replaces_a_previously_rendered_field_stack_after_deletion() {
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let view = CredentialDetailView::new(Rc::clone(&store), stub_link_state(), id);

        let mut fb_present = FrameBuffer565::new(320, 170);
        view.render(AREA, &mut fb_present).unwrap();

        store.borrow_mut().apply_sync_ok(vec![]); // deleted upstream

        let mut fb_gone = FrameBuffer565::new(320, 170);
        view.render(AREA, &mut fb_gone).unwrap();

        let present_pixels: Vec<_> = fb_present.pixels().map(|p| p.1).collect();
        let gone_pixels: Vec<_> = fb_gone.pixels().map(|p| p.1).collect();
        assert_ne!(present_pixels, gone_pixels, "the very next render must reflect the deletion");
    }

    #[test]
    fn chrome_contribution_reports_the_live_item_name_as_the_title() {
        let full = full_item("Bitwarden.com");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained);

        let contribution = view.chrome_contribution().unwrap();
        assert_eq!(contribution.title.as_deref(), Some("Bitwarden.com"));
    }

    #[test]
    fn chrome_hint_reflects_the_secret_fields_reveal_state_only_while_it_is_focused() {
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let mut view = CredentialDetailView::new(store, stub_link_state(), id);
        view.on_focus(FocusEvent::Gained); // Autofill focused

        let hint_on_autofill = view.chrome_contribution().unwrap().hint.unwrap();
        assert_eq!(hint_on_autofill, "Rotate to switch fields - Hold to go back");

        view.on_intent(NavIntent::Next); // Username focused
        let hint_on_username = view.chrome_contribution().unwrap().hint.unwrap();
        assert_eq!(hint_on_username, "Rotate to switch fields - Hold to go back");

        view.on_intent(NavIntent::Next); // Password focused
        let hint_on_password = view.chrome_contribution().unwrap().hint.unwrap();
        assert_eq!(hint_on_password, "Press to reveal");

        // Direct `secret.on_focus` call, not `view.on_focus` -- see
        // `moving_focus_away_from_the_revealed_password_field_re_masks_it`'s
        // doc comment: `Activate` on the field now opens the action menu
        // instead of toggling reveal itself.
        view.secret.on_focus(FocusEvent::Activated);
        let hint_after_reveal = view.chrome_contribution().unwrap().hint.unwrap();
        assert_eq!(hint_after_reveal, "Press to hide");
    }

    #[test]
    fn chrome_contribution_on_gone_state_has_no_title_and_a_back_hint() {
        let store = store_with(vec![item("GitHub")]);
        let missing_id = Uuid::new_v4();
        let mut view = CredentialDetailView::new(store, stub_link_state(), missing_id);
        view.on_focus(FocusEvent::Gained);

        let contribution = view.chrome_contribution().unwrap();
        assert_eq!(contribution.title, None);
        assert_eq!(contribution.hint.as_deref(), Some("Hold to go back"));
    }

    #[test]
    fn integrates_with_navigator_push_and_pop_via_a_screen() {
        // Proves this widget behaves correctly when actually mounted on a
        // `Screen`/`Navigator`, not just exercised directly — the same
        // "focus_survives..." style proof `credential_list_view.rs` uses.
        let full = full_item("GitHub");
        let id = full.id;
        let store = store_with(vec![full]);
        let view = CredentialDetailView::new(store, stub_link_state(), id);
        let screen = Screen::new("Credential", vec![Box::new(view)]);
        let navigator = crate::render::Navigator::new(screen);

        let mut fb = FrameBuffer565::new(320, 170);
        navigator.render(&mut fb).unwrap();
        assert_eq!(fb.size(), Size::new(320, 170));

        let any_value_ink = fb.pixels().any(|p| p.1 == palette::TEXT_PRIMARY);
        assert!(any_value_ink);
    }

    /// End-to-end proof of the field action menu (bead
    /// `ai-bitwarden-hw-key-gty.4`), driven through a real `Navigator` --
    /// unlike the raw `view.on_focus(...)` tests above, this is the only
    /// way to actually observe `Action::PushView`/`Action::Emit` take
    /// effect (`Navigator::apply_action` is what applies them), matching
    /// how `run.rs`'s own `Action::Emit` proof drives a `Screen` through a
    /// `Navigator`/`App` rather than calling a widget's `Action` return
    /// directly.
    mod field_action_menu_tests {
        use super::*;
        use crate::platform::{OutputRequest, OutputRequestBody};
        use crate::render::Navigator;

        /// Builds a `Navigator` rooted at a `CredentialDetailView` for
        /// `id`, plus an `Rc` clone of that view's `secret` handle taken
        /// *before* the view is moved into the `Screen` -- the only way a
        /// test can still inspect the shared reveal state after the view
        /// itself is owned by the navigator stack. Defaults to a
        /// `Connected` link state (see [`navigator_with_detail_and_link_state`]
        /// for a caller-controlled one) so every pre-`gty.7` test in this
        /// module keeps emitting exactly as it did before the gate existed.
        fn navigator_with_detail(store: Rc<RefCell<VaultStore>>, id: Uuid) -> (Navigator, Rc<SecretField>) {
            navigator_with_detail_and_link_state(store, stub_link_state(), id)
        }

        /// Like [`navigator_with_detail`], but with a caller-supplied
        /// `link_state` cell -- the seam bead `ai-bitwarden-hw-key-gty.7`'s
        /// `link_state_gating_tests` module below uses to prove the "Type
        /// X" gate against a settable `HidLinkState`, without needing a
        /// real `Platform`/`KeyboardOutput` in these widget-level tests
        /// (that plumbing -- `run` copying `Platform::keyboard().link_state()`
        /// into this exact kind of cell -- is proven separately in
        /// `crate::run`'s own tests).
        pub(super) fn navigator_with_detail_and_link_state(
            store: Rc<RefCell<VaultStore>>,
            link_state: Rc<Cell<KeyboardIndicator>>,
            id: Uuid,
        ) -> (Navigator, Rc<SecretField>) {
            let view = CredentialDetailView::new(store, link_state, id);
            let secret = Rc::clone(&view.secret);
            let screen = Screen::new("Credential", vec![Box::new(view)]);
            (Navigator::new(screen), secret)
        }

        #[test]
        fn activating_the_password_field_pushes_a_menu_titled_password_with_reveal_default_focused() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, _secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // opens the menu

            assert_eq!(nav.depth(), 2, "activating a field must push the action menu");
            assert_eq!(nav.current().title, "PASSWORD");
            // "Reveal" (the safe row) is row 0, and a screen's own
            // `initialize_focus` always focuses row 0 first -- proving the
            // safe row is what a bare `Activate` on the freshly opened
            // menu would run.
            assert_eq!(nav.current().focused_index(), Some(0));
        }

        #[test]
        fn the_reveal_row_toggles_the_shared_secret_state_and_pops_back_to_the_detail_view() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // opens the PASSWORD menu, Reveal focused
            assert!(!secret.is_revealed());

            nav.dispatch(NavIntent::Activate); // runs "Reveal"
            assert_eq!(nav.depth(), 1, "Reveal must pop back to the detail view");
            assert!(secret.is_revealed(), "Reveal must toggle the same secret the detail view renders from");
            assert!(nav.take_output().is_empty(), "Reveal must never emit an OutputRequest");

            // Re-opening and pressing Reveal again re-masks it (mirrors
            // the pre-migration "activate again re-masks" behavior, now
            // one level deeper through the menu).
            nav.dispatch(NavIntent::Activate);
            nav.dispatch(NavIntent::Activate);
            assert!(!secret.is_revealed());
        }

        #[test]
        fn type_password_row_emits_the_live_password_value_read_at_activation_time() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, _secret) = navigator_with_detail(Rc::clone(&store), id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // opens the menu, Reveal (row 0) focused
            nav.dispatch(NavIntent::Next); // -> "Type password" (row 1)

            // Mutate the store's password *after* the menu was opened but
            // *before* the row is activated -- the emitted value must
            // reflect this live mutation, not whatever the password was
            // when the menu was built, per the "read live at emit time"
            // requirement.
            let mut updated = store.borrow().get(id).unwrap().clone();
            updated.password = "correct-horse-battery-staple".to_string();
            store.borrow_mut().apply_sync_ok(vec![updated]);

            nav.dispatch(NavIntent::Activate); // runs "Type password"

            assert_eq!(nav.depth(), 2, "typing must not itself dismiss the menu (no auto-dismiss yet, bead gty.7)");
            let output = nav.take_output();
            assert_eq!(
                output,
                vec![OutputRequest { body: OutputRequestBody::TypeText("correct-horse-battery-staple".to_string()) }]
            );
        }

        #[test]
        fn activating_the_username_field_opens_a_single_row_menu_that_types_the_username() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, _secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Activate); // opens Username's menu
            assert_eq!(nav.current().title, "USERNAME");

            nav.dispatch(NavIntent::Activate); // the menu's only row: "Type username"
            let output = nav.take_output();
            assert_eq!(output, vec![OutputRequest { body: OutputRequestBody::TypeText("GitHub-user".to_string()) }]);
        }

        #[test]
        fn activating_the_website_field_opens_a_single_row_menu_that_types_the_uri() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, _secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Password
            nav.dispatch(NavIntent::Next); // Website
            nav.dispatch(NavIntent::Activate);
            assert_eq!(nav.current().title, "WEBSITE");

            nav.dispatch(NavIntent::Activate); // "Type website"
            let output = nav.take_output();
            assert_eq!(
                output,
                vec![OutputRequest { body: OutputRequestBody::TypeText("https://GitHub.example.com".to_string()) }]
            );
        }

        #[test]
        fn long_press_back_cancels_the_menu_without_emitting_anything() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // opens the menu
            assert_eq!(nav.depth(), 2);

            nav.dispatch(NavIntent::Back); // cancel
            assert_eq!(nav.depth(), 1, "Back must return to the detail view");
            assert!(nav.take_output().is_empty());
            assert!(!secret.is_revealed(), "cancelling the menu must not have revealed anything");
        }

        #[test]
        fn activating_the_notes_field_never_opens_a_menu() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let (mut nav, _secret) = navigator_with_detail(store, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Password
            nav.dispatch(NavIntent::Next); // Website
            nav.dispatch(NavIntent::Next); // Notes
            nav.dispatch(NavIntent::Activate);

            assert_eq!(nav.depth(), 1, "NOTES has no action menu (see the module doc)");
            assert!(nav.take_output().is_empty());
        }
    }

    /// Bead `ai-bitwarden-hw-key-gty.7`: proves the "Type X" gate itself --
    /// a settable `HidLinkState` cell, driven through the same real
    /// `Navigator` path `field_action_menu_tests` uses (so `Action::Emit`/
    /// `Action::PushView` are actually observed, not just returned).
    mod link_state_gating_tests {
        use super::field_action_menu_tests::navigator_with_detail_and_link_state;
        use super::*;
        use crate::platform::{OutputRequest, OutputRequestBody};

        #[test]
        fn type_username_emits_when_connected() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Connected.into()));
            let (mut nav, _secret) = navigator_with_detail_and_link_state(store, link_state, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Activate); // Username's menu ("Type username", default-focused)
            nav.dispatch(NavIntent::Activate); // runs it

            assert_eq!(nav.take_output(), vec![OutputRequest { body: OutputRequestBody::TypeText("GitHub-user".to_string()) }]);
        }

        #[test]
        fn type_username_routes_to_a_not_connected_screen_instead_of_emitting_when_disconnected() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let (mut nav, _secret) = navigator_with_detail_and_link_state(store, link_state, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Activate); // Username's menu
            assert_eq!(nav.depth(), 2);

            nav.dispatch(NavIntent::Activate); // "Type username" -- must not emit

            assert!(nav.take_output().is_empty(), "a disconnected link must never emit a TypeText request");
            assert_eq!(nav.depth(), 3, "must route to a real pushed screen, not silently no-op in place");
            assert_eq!(nav.current().title, "Not Connected");
        }

        #[test]
        fn type_password_also_routes_to_not_connected_when_pairing_or_unavailable() {
            // Every non-`Connected` state gates identically -- `Pairing`
            // and `Unavailable` are exercised alongside `Disconnected`
            // (covered above) so this isn't just a `Disconnected`-shaped
            // coincidence.
            for state in [HidLinkState::Pairing, HidLinkState::Unavailable] {
                let full = full_item("GitHub");
                let id = full.id;
                let store = store_with(vec![full]);
                let link_state = Rc::new(Cell::new(state.into()));
                let (mut nav, _secret) = navigator_with_detail_and_link_state(store, link_state, id);

                nav.dispatch(NavIntent::Next); // Autofill -> Username
                nav.dispatch(NavIntent::Next); // Username -> Password
                nav.dispatch(NavIntent::Activate); // menu: Reveal (0, focused), Type password (1)
                nav.dispatch(NavIntent::Next); // -> "Type password"
                nav.dispatch(NavIntent::Activate); // run it

                assert!(nav.take_output().is_empty(), "{state:?} must never emit");
                assert_eq!(nav.current().title, "Not Connected", "{state:?} must route to the not-connected screen");
            }
        }

        #[test]
        fn reveal_is_never_gated_by_link_state() {
            // The safe "Reveal" row is a display-only action -- it must
            // keep working (and never itself emit) regardless of link
            // state, per `emit_or_route`'s doc comment: only "Type X" rows
            // are gated.
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let (mut nav, secret) = navigator_with_detail_and_link_state(store, link_state, id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // menu, Reveal focused
            nav.dispatch(NavIntent::Activate); // run "Reveal"

            assert!(secret.is_revealed(), "Reveal must still work while disconnected");
            assert_eq!(nav.depth(), 1, "Reveal must still pop back to the detail view, not route to Not Connected");
            assert!(nav.take_output().is_empty());
        }

        #[test]
        fn reconnecting_after_a_routed_not_connected_screen_lets_a_retried_type_row_emit() {
            // The gate reads `link_state` live at activation time (see
            // `emit_or_route`'s doc comment) -- a link that reconnects
            // between two activations of the same row must be reflected
            // immediately, with no menu rebuild required.
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let (mut nav, _secret) = navigator_with_detail_and_link_state(store, Rc::clone(&link_state), id);

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Activate); // Username's menu
            nav.dispatch(NavIntent::Activate); // "Type username" while disconnected -> routes
            assert_eq!(nav.current().title, "Not Connected");
            assert!(nav.take_output().is_empty());

            nav.dispatch(NavIntent::Back); // back to the USERNAME menu
            link_state.set(HidLinkState::Connected.into()); // the link comes up
            nav.dispatch(NavIntent::Activate); // retry "Type username"

            assert_eq!(nav.take_output(), vec![OutputRequest { body: OutputRequestBody::TypeText("GitHub-user".to_string()) }]);
        }
    }

    /// Bead `ai-bitwarden-hw-key-gty.13`: the item-level Autofill row (see
    /// the module doc's "Item-level Autofill" bullet) — default focus,
    /// the atomic `Sequence` emit, connected-gating (mirroring
    /// `link_state_gating_tests`' "Type X" proofs), and the input-latched
    /// feedback.
    mod autofill_tests {
        use super::*;
        use crate::platform::{HidKey, OutputStep};
        use crate::render::Navigator;

        #[test]
        fn autofill_is_default_focused_on_open() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let mut view = CredentialDetailView::new(store, stub_link_state(), id);
            view.on_focus(FocusEvent::Gained);
            assert_eq!(view.resolve_focus(5), Some(0));
        }

        #[test]
        fn activating_autofill_when_connected_emits_one_atomic_sequence_and_sets_the_typed_latch() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let mut view = CredentialDetailView::new(store, stub_link_state(), id);
            view.on_focus(FocusEvent::Gained);

            let action = view.on_focus(FocusEvent::Activated);
            match action {
                Action::Emit(OutputRequest { body: OutputRequestBody::Sequence(steps) }) => {
                    assert_eq!(
                        steps,
                        vec![
                            OutputStep::Type("GitHub-user".to_string()),
                            OutputStep::Key(HidKey::Tab),
                            OutputStep::Type("hunter2".to_string()),
                        ],
                        "Autofill must emit exactly one Sequence[Type(username), Key(Tab), Type(password)] -- \
                         never a trailing Key(Enter) (no auto-submit by default)"
                    );
                }
                Action::None => panic!("activating Autofill while Connected must emit a Sequence, got Action::None"),
                _ => panic!("activating Autofill while Connected must emit a Sequence"),
            }
            assert_eq!(
                view.autofill_feedback.get(),
                Some(AutofillFeedback::Sent(OutputTransport::Ble)),
                "a dispatched Autofill must latch the Typed-via-Bluetooth feedback"
            );
        }

        #[test]
        fn activating_autofill_when_not_connected_routes_to_pairing_instead_of_emitting() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let mut view = CredentialDetailView::new(store, link_state, id);
            view.on_focus(FocusEvent::Gained);

            let action = view.on_focus(FocusEvent::Activated);
            assert!(
                matches!(action, Action::PushView(_)),
                "activating Autofill while not Connected must route to pairing, never emit"
            );
            assert_eq!(
                view.autofill_feedback.get(),
                None,
                "the not-connected route (a real pushed screen) is the affordance here, not the Failed latch text"
            );
        }

        #[test]
        fn autofill_latch_pins_the_transport_chosen_at_press_time() {
            for transport in [OutputTransport::Usb, OutputTransport::Ble] {
                let full = full_item("GitHub");
                let id = full.id;
                let link = Rc::new(Cell::new(KeyboardIndicator { state: HidLinkState::Connected, transport }));
                let view = CredentialDetailView::new(store_with(vec![full]), Rc::clone(&link), id);
                view.activate_autofill();
                // The link flips afterwards: the latch keeps what was pinned.
                link.set(KeyboardIndicator { state: HidLinkState::Connected, transport: OutputTransport::Ble });
                assert_eq!(view.autofill_feedback.get(), Some(AutofillFeedback::Sent(transport)));
            }
        }

        #[test]
        fn autofill_row_wording_per_state_and_transport() {
            let full = full_item("GitHub");
            let id = full.id;
            let link = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let view = CredentialDetailView::new(store_with(vec![full]), Rc::clone(&link), id);
            let label = |v: &CredentialDetailView| match v.autofill_feedback.get() {
                Some(AutofillFeedback::Sent(OutputTransport::Usb)) => "Typed via USB",
                Some(AutofillFeedback::Sent(OutputTransport::Ble)) => "Typed via Bluetooth",
                Some(AutofillFeedback::Failed) => "Couldn't autofill",
                None if v.link_state.get().connected() => "Autofill",
                None => "Connect to autofill",
            };
            assert_eq!(label(&view), "Connect to autofill");
            link.set(KeyboardIndicator::usb());
            assert_eq!(label(&view), "Autofill");
            view.activate_autofill();
            assert_eq!(label(&view), "Typed via USB");
        }

        #[test]
        fn autofill_feedback_clears_on_the_next_rotate() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let mut view = CredentialDetailView::new(store, stub_link_state(), id);
            view.on_focus(FocusEvent::Gained);
            view.on_focus(FocusEvent::Activated);
            assert_eq!(view.autofill_feedback.get(), Some(AutofillFeedback::Sent(OutputTransport::Ble)));

            view.on_intent(NavIntent::Next); // Autofill -> Username: any input clears the latch
            assert_eq!(view.autofill_feedback.get(), None, "input-latched feedback must clear on the next input");
        }

        #[test]
        fn autofill_feedback_clears_when_a_different_row_is_activated_next() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let mut view = CredentialDetailView::new(store, stub_link_state(), id);
            view.on_focus(FocusEvent::Gained);
            view.on_focus(FocusEvent::Activated); // Autofill: sets Sent
            assert_eq!(view.autofill_feedback.get(), Some(AutofillFeedback::Sent(OutputTransport::Ble)));

            view.on_intent(NavIntent::Next); // Username
            view.on_focus(FocusEvent::Activated); // opens Username's menu -- unrelated to Autofill
            assert_eq!(view.autofill_feedback.get(), None);
        }

        #[test]
        fn autofill_acts_in_place_when_connected_unlike_field_rows_which_always_push_a_menu() {
            // Proved through a real `Navigator` so `apply_action`'s actual
            // handling of `Action::Emit` (into the pending-output buffer,
            // not the screen stack) is exercised, not just the raw
            // `Action` value `on_focus` returns.
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let view = CredentialDetailView::new(store, stub_link_state(), id);
            let screen = Screen::new("Credential", vec![Box::new(view)]);
            let mut nav = Navigator::new(screen);

            nav.dispatch(NavIntent::Activate); // Autofill is focused by default

            assert_eq!(nav.depth(), 1, "Autofill must act in place, never push a screen, when Connected");
            assert_eq!(
                nav.take_output(),
                vec![OutputRequest {
                    body: OutputRequestBody::Sequence(vec![
                        OutputStep::Type("GitHub-user".to_string()),
                        OutputStep::Key(HidKey::Tab),
                        OutputStep::Type("hunter2".to_string()),
                    ])
                }]
            );
        }

        #[test]
        fn autofill_routes_to_the_not_connected_screen_via_navigator_when_disconnected() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let link_state = Rc::new(Cell::new(HidLinkState::Disconnected.into()));
            let view = CredentialDetailView::new(store, link_state, id);
            let screen = Screen::new("Credential", vec![Box::new(view)]);
            let mut nav = Navigator::new(screen);

            nav.dispatch(NavIntent::Activate);

            assert_eq!(nav.depth(), 2, "not-connected Autofill must route to a real pushed screen");
            assert_eq!(nav.current().title, "Not Connected");
            assert!(nav.take_output().is_empty());
        }

        /// Zoomed visual proof of the redesigned detail page: Autofill
        /// default-focused (row 0, above USERNAME) and, in a second frame,
        /// the restyled (chip-less, single-line) field action menu pushed
        /// from PASSWORD. Same `dump_png` technique bead `ai-bitwarden-hw-key-8kx`'s
        /// scroll tests already use for zoomed inspection.
        #[test]
        fn visual_dump_autofill_default_focused_and_the_restyled_action_menu() {
            let full = full_item("GitHub");
            let id = full.id;
            let store = store_with(vec![full]);
            let view = CredentialDetailView::new(store, stub_link_state(), id);
            let screen = Screen::new("Credential", vec![Box::new(view)]);
            let mut nav = Navigator::new(screen);

            let mut fb_detail = FrameBuffer565::new(320, 170);
            nav.render(&mut fb_detail).unwrap();
            let path_detail = dump_png(&fb_detail, "3-gty13-autofill-default-focused");

            nav.dispatch(NavIntent::Next); // Autofill -> Username
            nav.dispatch(NavIntent::Next); // Username -> Password
            nav.dispatch(NavIntent::Activate); // opens the restyled PASSWORD menu

            let mut fb_menu = FrameBuffer565::new(320, 170);
            nav.render(&mut fb_menu).unwrap();
            let path_menu = dump_png(&fb_menu, "4-gty13-restyled-action-menu");

            eprintln!("wrote {} and {}", path_detail.display(), path_menu.display());
        }
    }
}
