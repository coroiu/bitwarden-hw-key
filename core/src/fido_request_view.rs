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
    message: MessageView,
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
    let message =
        MessageView::new("Security key request").with_subline(pending.prompt.rp_id.clone());
    let widget = Placeholder {
        prompt_id: pending.prompt.id,
        message,
    };
    Screen::new("Security key", vec![Box::new(widget)]).with_hint("Hold: deny")
}
