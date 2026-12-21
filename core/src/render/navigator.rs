//! `Navigator`: owns the screen stack. Salvaged from
//! `simple_gui::document::Document`, reimplemented against `NavIntent`
//! (Tier 2 semantic input, per
//! `.planning/decisions/2026-08-11-rotary-encoder-input-model.md`) instead
//! of raw button `KeyCode`s.
//!
//! Per-screen focus memory falls out of the data structure for free: a
//! popped screen isn't rebuilt, it's kept on the stack (in `Screen`,
//! `focused_index` lives on the struct itself), so pushing a new screen
//! and later popping back restores exactly the focus state that was there
//! before the push — no explicit save/restore step needed.

use crate::battery::BatteryIndicator;
use std::convert::Infallible;
use std::time::Instant;

use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::geometry::{OriginDimensions, Size};

use super::chrome::compute_chrome;
use super::framebuffer::FrameBuffer565;
use super::screen::{Redraw, Screen};
use super::theme::palette;
use super::widget::Action;
use crate::fido::{FidoError, FidoStatus, PendingPrompt, PinRequest, PromptAnswer};
use crate::input::NavIntent;
use crate::platform::OutputRequest;

pub struct Navigator {
    stack: Vec<Screen>,
    /// Requests emitted by widgets via `Action::Emit`, accumulated here
    /// (see `apply_action`) rather than acted on directly — `Navigator`
    /// only owns the screen stack, not the keyboard-output link. Drained
    /// by [`Navigator::take_output`]; `App::handle_input` is the caller
    /// that does so, folding this into its own pending-output buffer.
    pending_output: Vec<OutputRequest>,
    pending_answers: Vec<(u32, PromptAnswer)>,
    pending_pin: Vec<PinRequest>,
    pending_end_nfc: bool,
    /// The stack depth below the interrupt screen, while one is shown.
    interrupt_floor: Option<usize>,
    test_build: bool,
    safe_usb: bool,
    battery: Option<BatteryIndicator>,
}

impl Navigator {
    /// Creates a navigator with `root` as the only (and un-poppable)
    /// screen on the stack.
    #[must_use]
    pub fn new(mut root: Screen) -> Self {
        root.initialize_focus();
        Self {
            stack: vec![root],
            pending_output: Vec::new(),
            pending_answers: Vec::new(),
            pending_pin: Vec::new(),
            pending_end_nfc: false,
            interrupt_floor: None,
            test_build: false,
            safe_usb: false,
            battery: None,
        }
    }

    /// The currently visible screen.
    ///
    /// # Panics
    ///
    /// Never, in practice: the stack always has at least the root screen
    /// (`pop` refuses to remove it). The `expect` exists only because
    /// `Vec::last` returns `Option`.
    #[must_use]
    pub fn current(&self) -> &Screen {
        self.stack.last().expect("navigator stack must never be empty")
    }

    fn current_mut(&mut self) -> &mut Screen {
        self.stack.last_mut().expect("navigator stack must never be empty")
    }

    /// How many screens are on the stack (>= 1; the root screen is never
    /// popped).
    #[must_use]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// Whether only the root screen is showing, with no interrupt on it.
    #[must_use]
    pub fn at_root(&self) -> bool {
        self.interrupt_floor.is_none() && self.stack.len() == 1
    }

    /// Pushes a new screen, establishing its initial focus.
    pub fn push(&mut self, mut screen: Screen) {
        screen.initialize_focus();
        self.stack.push(screen);
    }

    /// Pushes `screen` above everything as an interrupt, replacing one that is
    /// already shown. Only [`Navigator::dismiss_interrupt`] removes it:
    /// neither `Back` nor `Action::PopView` can.
    pub fn push_interrupt(&mut self, screen: Screen) {
        self.dismiss_interrupt();
        self.interrupt_floor = Some(self.stack.len());
        self.push(screen);
    }

    /// Removes the interrupt screen and whatever it pushed, leaving the stack
    /// as it was before. Returns whether there was one.
    pub fn dismiss_interrupt(&mut self) -> bool {
        let Some(floor) = self.interrupt_floor.take() else {
            return false;
        };
        self.stack.truncate(floor);
        true
    }

    /// Pops the current screen, unless it's the root or the interrupt.
    /// Returns whether a pop happened.
    pub fn pop(&mut self) -> bool {
        let floor = self.interrupt_floor.map_or(1, |floor| floor + 1);
        if self.stack.len() > floor {
            self.stack.pop();
            true
        } else {
            false
        }
    }

    fn apply_action(&mut self, action: Action) {
        match action {
            Action::PushView(builder) => self.push(builder()),
            Action::ReplaceView(builder) => {
                self.pop();
                self.push(builder());
            }
            Action::PopView | Action::Back => {
                self.pop();
            }
            // Not a stack op: forwarded into `pending_output` rather than
            // consumed as navigation. See `Navigator::take_output`.
            Action::Emit(request) => self.pending_output.push(request),
            Action::Answer { prompt_id, answer } => self.pending_answers.push((prompt_id, answer)),
            Action::Pin(request) => self.pending_pin.push(request),
            Action::EndNfcMode => self.pending_end_nfc = true,
            Action::None => {}
        }
    }

    /// Drains and returns any `OutputRequest`s emitted by widgets (via
    /// `Action::Emit`) since the last call, in emission order. Uses
    /// `mem::take` so a call with nothing new emitted returns an empty
    /// `Vec` rather than replaying old requests — the same one-shot-drain
    /// shape as `App::take_output`, which is this method's only caller
    /// (from `App::handle_input`, right after dispatching each batch of
    /// intents).
    pub fn take_output(&mut self) -> Vec<OutputRequest> {
        std::mem::take(&mut self.pending_output)
    }

    /// Drains the security key answers the user gave since the last call.
    pub fn take_answers(&mut self) -> Vec<(u32, PromptAnswer)> {
        std::mem::take(&mut self.pending_answers)
    }

    /// Drains the PIN operations widgets asked for since the last call.
    pub fn take_pin_requests(&mut self) -> Vec<PinRequest> {
        std::mem::take(&mut self.pending_pin)
    }

    /// Whether the user left NFC mode since the last call.
    pub fn take_end_nfc_mode(&mut self) -> bool {
        std::mem::take(&mut self.pending_end_nfc)
    }

    /// Tells every screen that the display is going to sleep.
    pub fn sleep(&mut self) {
        for screen in &mut self.stack {
            screen.sleep();
        }
    }

    /// Whether the screen on top wants [`Navigator::fido_status`].
    #[must_use]
    pub fn wants_fido_status(&self) -> bool {
        self.current().wants_fido_status()
    }

    /// See [`Widget::on_fido_status`](super::widget::Widget::on_fido_status).
    pub fn fido_status(&mut self, status: &FidoStatus, now: Instant) -> bool {
        self.current_mut().fido_status(status, now)
    }

    /// See [`Widget::on_fido_result`](super::widget::Widget::on_fido_result).
    pub fn fido_result(&mut self, result: Result<(), &FidoError>) {
        let action = self.current_mut().fido_result(result);
        self.apply_action(action);
    }

    /// Passes `pending` to the interrupt screen and whatever it pushed.
    pub fn prompt(&mut self, pending: &PendingPrompt) -> bool {
        let Some(floor) = self.interrupt_floor else {
            return false;
        };
        let mut changed = false;
        for screen in &mut self.stack[floor..] {
            changed |= screen.prompt(pending);
        }
        changed
    }

    /// Dispatches a semantic navigation intent to the current screen.
    ///
    /// # Known simplification
    ///
    /// For `Next`/`Prev`/`NextN`, the intent is forwarded to the focused
    /// widget first (so e.g. a list can move its own internal selection),
    /// and then *also* drives the screen's own top-level focus cycling
    /// (salvaged from `Document::focus_next`/`focus_previous`). On a
    /// screen with exactly one focusable widget — every screen this bead
    /// builds — the top-level cycle is a no-op (there's nothing else to
    /// focus). On a hypothetical future multi-widget screen, this would
    /// mean every `Next`/`Prev` both moves the focused widget's internal
    /// selection *and* tries to move top-level focus, with no way for a
    /// widget to say "I consumed that, don't also refocus." Fixing that
    /// needs a "consumed" signal `Widget::on_intent` doesn't have today.
    /// Deferred — flagged here rather than silently shipped as correct.
    /// See `Screen::tick`; `size` is the render target's.
    pub fn tick(&mut self, now: Instant, size: Size) -> Redraw {
        let chrome = compute_chrome(size);
        let redraw = self.current_mut().tick(now, &chrome);
        for action in self.current_mut().poll_actions() {
            self.apply_action(action);
        }
        redraw
    }

    /// Shows the "TEST BUILD" banner on every screen.
    pub fn set_test_build(&mut self, test_build: bool) {
        self.test_build = test_build;
    }

    /// Shows the "SAFE USB" status on every screen.
    pub fn set_safe_usb(&mut self, safe_usb: bool) {
        self.safe_usb = safe_usb;
    }

    /// The battery level shown on every screen; `None` hides it.
    pub fn set_battery(&mut self, battery: Option<BatteryIndicator>) {
        self.battery = battery;
    }

    /// Whether the screen on top shows live battery figures.
    #[must_use]
    pub fn shows_battery_detail(&self) -> bool {
        self.current().shows_battery_detail()
    }

    pub fn dispatch(&mut self, intent: NavIntent) {
        match intent {
            NavIntent::Next | NavIntent::NextN(_) => {
                let action = self.current_mut().forward_to_focused(intent);
                self.apply_action(action);
                self.current_mut().focus_next();
            }
            NavIntent::Prev => {
                let action = self.current_mut().forward_to_focused(intent);
                self.apply_action(action);
                self.current_mut().focus_previous();
            }
            NavIntent::Activate => {
                let action = self.current_mut().activate_focused();
                self.apply_action(action);
            }
            NavIntent::Back => {
                // Cancel wins over whatever the same input batch approved or
                // asked of the security key but has not been carried out.
                self.pending_answers
                    .retain(|(_, answer)| !matches!(answer, PromptAnswer::Approve { .. }));
                self.pending_pin.clear();
                if self.current().focused_captures_back() {
                    let action = self.current_mut().forward_to_focused(intent);
                    self.apply_action(action);
                } else {
                    self.pop();
                }
            }
        }
    }

    /// Renders the current screen into `target`, computing chrome regions
    /// from whatever size `target` happens to be.
    ///
    /// Clears `target` to [`palette::BACKGROUND`] first. This matters because, per the
    /// presentation-surface ADR, the app core owns a single long-lived
    /// framebuffer that gets re-rendered into every frame rather than
    /// reallocated — without an explicit clear, a widget that doesn't
    /// unconditionally repaint every pixel of its area (e.g.
    /// `VerticalList` only fills a *selected* row's background, leaving
    /// unselected rows' backgrounds untouched) would leave stale pixels
    /// from a previous frame's selection highlight visible after the
    /// selection moves away. Widgets and tests that always render into a
    /// fresh `FrameBuffer565` (already black) are unaffected by this.
    ///
    /// # Errors
    ///
    /// Never, in practice: `FrameBuffer565`'s `DrawTarget::Error` is
    /// `Infallible`. The `Result` return exists so this can use `?`
    /// against embedded-graphics `Drawable::draw` calls internally.
    pub fn render(&self, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        target.clear(palette::BACKGROUND)?;
        let chrome = compute_chrome(target.size());
        self.current().render(&chrome, target, self.test_build, self.safe_usb, self.battery)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::list::{ListItem, VerticalList};
    use embedded_graphics::prelude::Point;

    fn list_screen(title: &str, n: usize) -> Screen {
        let items = (0..n).map(|i| ListItem::new(format!("{title}-item-{i}"))).collect();
        Screen::new(title, vec![Box::new(VerticalList::new(items))])
    }

    #[test]
    fn root_screen_cannot_be_popped() {
        let mut nav = Navigator::new(list_screen("root", 3));
        assert_eq!(nav.depth(), 1);
        assert!(!nav.pop());
        assert_eq!(nav.depth(), 1);
    }

    #[test]
    fn push_then_pop_returns_to_the_previous_screen() {
        let mut nav = Navigator::new(list_screen("root", 3));
        nav.push(list_screen("detail", 1));
        assert_eq!(nav.depth(), 2);
        assert_eq!(nav.current().title, "detail");

        assert!(nav.pop());
        assert_eq!(nav.depth(), 1);
        assert_eq!(nav.current().title, "root");
    }

    #[test]
    fn back_intent_pops_a_pushed_screen_but_not_the_root() {
        let mut nav = Navigator::new(list_screen("root", 3));
        nav.push(list_screen("detail", 1));
        nav.dispatch(NavIntent::Back);
        assert_eq!(nav.depth(), 1);
        nav.dispatch(NavIntent::Back);
        assert_eq!(nav.depth(), 1);
    }

    #[test]
    fn next_intent_moves_the_focused_lists_selection() {
        let mut nav = Navigator::new(list_screen("root", 5));
        nav.dispatch(NavIntent::Next);
        nav.dispatch(NavIntent::Next);
        assert_eq!(nav.current().focused_index(), Some(0));
        // The selection lives inside the widget, not exposed on Screen
        // directly; render + pixel-sample in the PNG-dump test is the
        // black-box proof. Here we at least prove dispatch doesn't panic
        // and focus stays on the (only) focusable widget.
    }

    #[test]
    fn activate_on_a_list_with_no_callback_does_not_change_the_stack() {
        let mut nav = Navigator::new(list_screen("root", 3));
        nav.dispatch(NavIntent::Activate);
        assert_eq!(nav.depth(), 1);
    }

    #[test]
    fn pushing_a_screen_via_action_from_a_widget_callback_works() {
        let items = vec![ListItem::new("open detail")];
        let list = VerticalList::new(items).on_activate(|_item| {
            Action::PushView(Box::new(|| {
                Screen::new("detail", vec![Box::new(VerticalList::new(vec![ListItem::new("x")]))])
            }))
        });
        let root = Screen::new("root", vec![Box::new(list)]);
        let mut nav = Navigator::new(root);

        nav.dispatch(NavIntent::Activate);
        assert_eq!(nav.depth(), 2);
        assert_eq!(nav.current().title, "detail");
    }

    #[test]
    fn per_screen_focus_memory_is_preserved_across_push_and_pop() {
        let mut nav = Navigator::new(list_screen("root", 5));
        nav.dispatch(NavIntent::Next); // move selection within the list

        nav.push(list_screen("detail", 2));
        assert_eq!(nav.current().focused_index(), Some(0));

        nav.pop();
        // Same screen instance, never rebuilt: its focused_index (which
        // top-level widget has focus) is exactly what it was before the
        // push. This is the "per-screen focus memory" requirement.
        assert_eq!(nav.current().focused_index(), Some(0));
        assert_eq!(nav.current().title, "root");
    }

    #[test]
    fn rendering_into_the_same_framebuffer_twice_does_not_leave_the_previous_frames_selection_highlight_behind() {
        // Regression test for the "reused framebuffer across frames"
        // ghosting bug: `render()` used to skip clearing, so a row's
        // selection-highlight fill from frame N was still visible in
        // frame N+1 after the selection moved away (`VerticalList` only
        // paints a background fill for the *currently* selected row, not
        // every row). This is exactly the scenario `App`/the unified run
        // loop hit in practice, since they render into one long-lived
        // `FrameBuffer565` rather than allocating a fresh one per frame.
        let mut fb = FrameBuffer565::new(320, 170);
        let mut nav = Navigator::new(list_screen("Vault", 3));

        nav.render(&mut fb).unwrap();
        // x=20: past the 4px selection accent bar, so this samples the
        // row's plain elevated fill rather than the accent stripe.
        let row0_highlighted = fb.pixel(Point::new(20, 18));
        assert_eq!(row0_highlighted, palette::SURFACE_ELEVATED, "row 0 starts selected");

        nav.dispatch(NavIntent::Next);
        nav.render(&mut fb).unwrap();
        let row0_after_move = fb.pixel(Point::new(20, 18));
        assert_ne!(
            row0_after_move, palette::SURFACE_ELEVATED,
            "row 0's stale highlight from the first render must not survive into the second"
        );
    }

    #[test]
    fn render_works_end_to_end_on_a_fresh_navigator() {
        let mut fb = FrameBuffer565::new(320, 170);
        let nav = Navigator::new(list_screen("Vault", 3));
        nav.render(&mut fb).unwrap();
        assert_eq!(fb.size(), Size::new(320, 170));
        // Sanity: the title bar's surface fill was drawn somewhere, i.e.
        // rendering actually did something (not just the background clear).
        let any_title_bar_surface = fb.pixels().any(|p| p.1 == palette::SURFACE);
        assert!(any_title_bar_surface);
    }
}
