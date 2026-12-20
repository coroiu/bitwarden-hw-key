//! The screen shown while the security key waits for the user.
//!
//! Placeholder until the real request screens (M3-19): it names the relying
//! party and can only deny. It deliberately cannot approve, because an
//! approval needs the press-debounce and PIN rules those screens bring.

use std::convert::Infallible;

use embedded_graphics::prelude::Size;
use embedded_graphics::primitives::Rectangle;

use crate::fido::{PendingPrompt, PromptAnswer};
use crate::input::NavIntent;
use crate::render::{Action, FrameBuffer565, MessageView, Screen, Widget};

struct Placeholder {
    prompt_id: u32,
    rp_id: String,
    seconds_left: u64,
    message: MessageView,
}

impl Placeholder {
    fn message(rp_id: &str, seconds_left: u64) -> MessageView {
        MessageView::new("Security key request").with_subline(format!("{rp_id} ({seconds_left} s)"))
    }
}

fn seconds_left(pending: &PendingPrompt) -> u64 {
    u64::try_from(pending.remaining.as_millis().div_ceil(1000)).unwrap_or(u64::MAX)
}

impl Widget for Placeholder {
    fn measure(&self, constraints: Size) -> Size {
        self.message.measure(constraints)
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        self.message.render(area, target)
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn captures_back(&self) -> bool {
        true
    }

    fn on_prompt(&mut self, pending: &PendingPrompt) -> bool {
        let seconds = seconds_left(pending);
        if seconds == self.seconds_left {
            return false;
        }
        self.seconds_left = seconds;
        self.message = Self::message(&self.rp_id, seconds);
        true
    }

    fn on_intent(&mut self, intent: NavIntent) -> Action {
        match intent {
            NavIntent::Back => Action::Answer {
                prompt_id: self.prompt_id,
                answer: PromptAnswer::Deny,
            },
            _ => Action::None,
        }
    }
}

/// The interrupt screen for `pending`.
#[must_use]
pub fn fido_request_screen(pending: &PendingPrompt) -> Screen {
    let rp_id = pending.prompt.rp_id.clone();
    let seconds = seconds_left(pending);
    let widget = Placeholder {
        prompt_id: pending.prompt.id,
        message: Placeholder::message(&rp_id, seconds),
        rp_id,
        seconds_left: seconds,
    };
    Screen::new("Security key", vec![Box::new(widget)]).with_hint("Hold: deny")
}
