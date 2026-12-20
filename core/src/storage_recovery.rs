//! The screen of a boot whose persistent storage cannot be opened. Nothing is
//! erased unless the user asks for it here and confirms; both screens start on
//! the row that keeps the data.
//!
//! It runs instead of [`crate::run::run`], which needs that storage.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::platform::{DisplaySurface, InputSource};
use crate::render::theme::palette;
use crate::render::{Action, ConfirmView, FrameBuffer565, MenuItem, Navigator, Screen};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryChoice {
    /// Try again, keeping everything.
    Restart,
    /// Erase the storage; the user has confirmed.
    Erase,
}

type Choice = Rc<Cell<Option<RecoveryChoice>>>;

const TITLE: &str = "Nothing was erased";

fn confirm_erase_screen(choice: Choice) -> Screen {
    let confirm = ConfirmView::new(
        "Erase storage?",
        vec![MenuItem::new("Cancel"), MenuItem::new("Erase for good").with_label_color(palette::STATUS_ERROR)],
    )
    .with_subline("Passkeys, PIN, settings, pairings")
    .on_activate_index(move |index| {
        if index == 0 {
            return Action::PopView;
        }
        choice.set(Some(RecoveryChoice::Erase));
        Action::None
    });
    Screen::new(TITLE, vec![Box::new(confirm)]).with_hint("Press to select - Hold: cancel")
}

fn error_screen(error: &str, choice: Choice) -> Screen {
    let confirm = ConfirmView::new(
        "Storage can't be opened",
        vec![MenuItem::new("Restart"), MenuItem::new("Erase storage").with_label_color(palette::STATUS_ERROR)],
    )
    .with_subline(error)
    .on_activate_index(move |index| {
        if index == 0 {
            choice.set(Some(RecoveryChoice::Restart));
            return Action::None;
        }
        let choice = Rc::clone(&choice);
        Action::PushView(Box::new(move || confirm_erase_screen(Rc::clone(&choice))))
    });
    Screen::new(TITLE, vec![Box::new(confirm)]).with_hint("Turn: choose - Press: select")
}

/// Shows the screen until the user has chosen. `error` is what opening the
/// storage reported.
pub fn run_storage_recovery<D, I>(
    display: &mut D,
    input: &mut I,
    error: &str,
    (width, height): (u32, u32),
    frame_budget: Duration,
) -> RecoveryChoice
where
    D: DisplaySurface,
    D::Error: core::fmt::Debug,
    I: InputSource,
{
    let choice: Choice = Rc::default();
    let mut navigator = Navigator::new(error_screen(error, Rc::clone(&choice)));
    let mut framebuffer = FrameBuffer565::new(width, height);
    let mut dirty = true;
    loop {
        if dirty {
            let Ok(()) = navigator.render(&mut framebuffer);
            // Retried next frame: a lost frame would leave the panel stale.
            match display.flush(&framebuffer) {
                Ok(()) => dirty = false,
                Err(e) => log::warn!("storage recovery: flush failed: {e:?}"),
            }
        }
        std::thread::sleep(frame_budget);
        for intent in input.poll() {
            navigator.dispatch(intent);
            dirty = true;
            if let Some(choice) = choice.get() {
                return choice;
            }
        }
    }
}

#[cfg(test)]
mod tests;
