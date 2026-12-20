use std::collections::VecDeque;
use std::convert::Infallible;

use super::*;
use crate::input::NavIntent;
use crate::platform::DisplayPower;

#[derive(Default)]
struct Display {
    flushed: usize,
}

impl DisplaySurface for Display {
    type Error = Infallible;

    fn flush(&mut self, _: &FrameBuffer565) -> Result<(), Infallible> {
        self.flushed += 1;
        Ok(())
    }

    fn set_power(&mut self, _: DisplayPower) -> Result<(), Infallible> {
        Ok(())
    }
}

/// One intent per poll; running out means the screen ignored the script.
struct Script(VecDeque<NavIntent>);

impl InputSource for Script {
    fn poll(&mut self) -> Vec<NavIntent> {
        vec![self.0.pop_front().expect("the script ran out without a choice")]
    }
}

fn run(script: &[NavIntent]) -> (RecoveryChoice, usize) {
    let mut display = Display::default();
    let mut input = Script(script.iter().copied().collect());
    let choice = run_storage_recovery(&mut display, &mut input, "ESP_ERR_NVS_NO_FREE_PAGES", (320, 170), Duration::ZERO);
    assert!(input.0.is_empty(), "chose before the script ended: {:?}", input.0);
    (choice, display.flushed)
}

use NavIntent::{Activate, Back, Next, Prev};

#[test]
fn the_default_row_restarts() {
    assert_eq!(run(&[Activate]), (RecoveryChoice::Restart, 1));
}

#[test]
fn erasing_takes_a_choice_and_a_confirmation() {
    assert_eq!(run(&[Next, Activate, Next, Activate]).0, RecoveryChoice::Erase);
}

#[test]
fn a_double_press_does_not_erase() {
    // The confirmation starts on Cancel, which goes back without erasing.
    assert_eq!(run(&[Next, Activate, Activate, Prev, Activate]).0, RecoveryChoice::Restart);
}

#[test]
fn back_leaves_the_confirmation_without_erasing() {
    assert_eq!(run(&[Next, Activate, Next, Back, Back, Next, Activate, Next, Activate]).0, RecoveryChoice::Erase);
    assert_eq!(run(&[Next, Activate, Back, Prev, Activate]).0, RecoveryChoice::Restart);
}
