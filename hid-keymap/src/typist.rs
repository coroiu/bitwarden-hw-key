//! Pure typing engine shared by every keyboard transport (BLE, USB).
//!
//! Design: `.planning/design/2026-12-20-usb-hid-keyboard.md` sections 3, 4
//! and 6. This module knows nothing about BLE, USB, threads or `bhk-core`:
//! the firmware maps its request steps to strings, builds a [`Plan`], and
//! drives it through a [`Link`] implemented per transport.
//!
//! Rules enforced here:
//! - **Refuse whole.** [`Plan::build`] validates every step first and returns
//!   [`Refused`] if any character is unmappable, so a password is never
//!   typed partially. (The raw [`crate::text_to_reports`] still drops.)
//! - **Pacing.** A [`Timing`] pause follows every report; a longer pause
//!   precedes every step but the first (lets the host act on a Tab).
//! - **Release on abort.** [`run`] checks [`Link::alive`] before every
//!   report; on a dead link or a failed key-down it aborts and sends an
//!   all-zero key-up. A failed key-up is retried while the link is alive,
//!   because a lost key-up with the host attached means auto-repeat.
//!
//! The plan holds scancodes, never the source text, and [`Refused`] carries
//! only positions, so no secret leaks into logs.

use crate::{usage, HidReport};

/// Pacing constants (milliseconds). Defaults match the values used by the
/// BLE worker before this module existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Pause after every report.
    pub report_ms: u32,
    /// Extra pause before every step except the first.
    pub step_ms: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Self { report_ms: 10, step_ms: 50 }
    }
}

/// One thing for the driver to do.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Send this report.
    Report(HidReport),
    /// Wait this many milliseconds.
    Pause(u32),
}

/// Scancodes spell out the password, so `Debug` never prints them.
impl core::fmt::Debug for Action {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Report(_) => f.write_str("Report(<redacted>)"),
            Self::Pause(ms) => write!(f, "Pause({ms})"),
        }
    }
}

/// A request contained a character with no US-ASCII mapping. Position only,
/// never the character itself (it may be part of a password).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    /// Index of the offending step.
    pub step: usize,
    /// Character index within that step.
    pub position: usize,
}

/// A validated, ready-to-run typing plan.
#[derive(Clone, PartialEq, Eq)]
pub struct Plan {
    actions: Vec<Action>,
}

impl core::fmt::Debug for Plan {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Plan(<redacted, {} reports>)", self.report_count())
    }
}

impl Plan {
    /// Validate and plan `steps` (each step's text is typed in order).
    ///
    /// # Errors
    /// [`Refused`] if any character of any step is unmappable; nothing is
    /// planned in that case.
    pub fn build<S: AsRef<str>>(steps: &[S], timing: Timing) -> Result<Self, Refused> {
        let mut actions = Vec::new();
        for (step, text) in steps.iter().enumerate() {
            if step > 0 && timing.step_ms > 0 {
                actions.push(Action::Pause(timing.step_ms));
            }
            for (position, ch) in text.as_ref().chars().enumerate() {
                let Some((usage_id, modifiers)) = usage::lookup(ch) else {
                    return Err(Refused { step, position });
                };
                actions.push(Action::Report(HidReport::key_down(usage_id, modifiers)));
                if timing.report_ms > 0 {
                    actions.push(Action::Pause(timing.report_ms));
                }
                actions.push(Action::Report(HidReport::key_up()));
                if timing.report_ms > 0 {
                    actions.push(Action::Pause(timing.report_ms));
                }
            }
        }
        Ok(Self { actions })
    }

    /// The ordered actions.
    #[must_use]
    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    /// Number of reports (key-downs and key-ups) in the plan.
    #[must_use]
    pub fn report_count(&self) -> usize {
        self.actions.iter().filter(|a| matches!(a, Action::Report(_))).count()
    }
}

/// The all-zero report that releases every key.
#[must_use]
pub const fn release() -> HidReport {
    HidReport::key_up()
}

/// A report send failed or timed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendError;

/// Transport seen by [`run`]. Implemented per transport in firmware.
pub trait Link {
    /// True while the transport pinned at enqueue is still up and its
    /// generation (bus reset / connection id) is unchanged.
    fn alive(&mut self) -> bool;
    /// Send one report.
    ///
    /// # Errors
    /// [`SendError`] if it could not be delivered.
    fn send(&mut self, report: &HidReport) -> Result<(), SendError>;
    /// Wait `ms` milliseconds.
    fn pause(&mut self, ms: u32);
}

/// How [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Every action ran.
    Completed,
    /// Stopped early (link dead or key-down failed); key-up was attempted.
    Aborted,
}

/// Drive `plan` through `link`, honouring the abort and release rules.
pub fn run<L: Link>(plan: &Plan, link: &mut L) -> Outcome {
    for action in plan.actions() {
        match *action {
            Action::Pause(ms) => link.pause(ms),
            Action::Report(report) => {
                if !link.alive() {
                    abort_release(link);
                    return Outcome::Aborted;
                }
                if link.send(&report).is_err() {
                    // Key-down failed, or a key-up was lost: either way
                    // release (retrying) so the host cannot auto-repeat.
                    abort_release(link);
                    return Outcome::Aborted;
                }
            }
        }
    }
    Outcome::Completed
}

/// Best-effort key-up: retry while the link is alive; one attempt if it is
/// already dead (the host releases keys of a vanished device itself).
fn abort_release<L: Link>(link: &mut L) {
    let up = release();
    loop {
        if link.send(&up).is_ok() || !link.alive() {
            return;
        }
        link.pause(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Timing = Timing { report_ms: 10, step_ms: 50 };

    struct Fake {
        alive_budget: usize,
        fail_next_sends: usize,
        sent: Vec<HidReport>,
        pauses: Vec<u32>,
    }

    impl Fake {
        fn new() -> Self {
            Self { alive_budget: usize::MAX, fail_next_sends: 0, sent: vec![], pauses: vec![] }
        }
    }

    impl Link for Fake {
        fn alive(&mut self) -> bool {
            if self.alive_budget == usize::MAX {
                return true;
            }
            if self.alive_budget == 0 {
                return false;
            }
            self.alive_budget -= 1;
            true
        }
        fn send(&mut self, r: &HidReport) -> Result<(), SendError> {
            if self.fail_next_sends > 0 {
                self.fail_next_sends -= 1;
                return Err(SendError);
            }
            self.sent.push(*r);
            Ok(())
        }
        fn pause(&mut self, ms: u32) {
            self.pauses.push(ms);
        }
    }

    #[test]
    fn plan_pacing_and_shape() {
        let plan = Plan::build(&["ab", "c"], T).unwrap();
        let a = plan.actions();
        // a: down,pause,up,pause ; b: same ; step pause ; c: same
        assert_eq!(a.len(), 4 + 4 + 1 + 4);
        assert_eq!(a[1], Action::Pause(10));
        assert_eq!(a[8], Action::Pause(50));
        assert_eq!(plan.report_count(), 6);
        assert_eq!(a[2], Action::Report(HidReport::key_up()));
    }

    #[test]
    fn no_leading_step_pause() {
        let plan = Plan::build(&["a"], T).unwrap();
        assert!(matches!(plan.actions()[0], Action::Report(_)));
    }

    #[test]
    fn repeated_chars_have_key_up_between() {
        let plan = Plan::build(&["aa"], Timing { report_ms: 0, step_ms: 0 }).unwrap();
        let ups = plan.actions().iter().filter(|x| **x == Action::Report(HidReport::key_up())).count();
        assert_eq!(ups, 2);
        assert_eq!(plan.actions().len(), 4);
    }

    #[test]
    fn empty_request_is_empty_plan() {
        let plan = Plan::build::<&str>(&[], T).unwrap();
        assert!(plan.actions().is_empty());
    }

    #[test]
    fn unmappable_refuses_whole_request() {
        let r = Plan::build(&["good", "pa\u{e9}s"], T);
        assert_eq!(r, Err(Refused { step: 1, position: 2 }));
    }

    #[test]
    fn refusal_does_not_expose_character() {
        let e = Plan::build(&["\u{1f600}"], T).unwrap_err();
        assert_eq!(format!("{e:?}"), "Refused { step: 0, position: 0 }");
    }

    #[test]
    fn debug_shows_no_scancodes() {
        let plan = Plan::build(&["Ab"], T).unwrap();
        assert_eq!(format!("{plan:?}"), "Plan(<redacted, 4 reports>)");
        assert_eq!(format!("{:?}", plan.actions()[0]), "Report(<redacted>)");
        assert_eq!(format!("{:?}", HidReport::key_down(4, 0)), "HidReport(<redacted>)");
    }

    #[test]
    fn shift_and_control_chars_plan() {
        let plan = Plan::build(&["A", "\t"], T).unwrap();
        assert_eq!(plan.report_count(), 4);
    }

    #[test]
    fn completes_all_reports_in_order() {
        let plan = Plan::build(&["hi"], T).unwrap();
        let mut l = Fake::new();
        assert_eq!(run(&plan, &mut l), Outcome::Completed);
        assert_eq!(l.sent.len(), plan.report_count());
        assert_eq!(*l.sent.last().unwrap(), release());
    }

    #[test]
    fn link_dying_mid_request_aborts_with_key_up() {
        let plan = Plan::build(&["abc"], T).unwrap();
        let mut l = Fake::new();
        l.alive_budget = 3; // 3 alive checks pass, 4th fails (after a down)
        let before = plan.report_count();
        assert_eq!(run(&plan, &mut l), Outcome::Aborted);
        assert!(l.sent.len() < before);
        // The abort key-up was attempted even though link reports dead.
        assert_eq!(*l.sent.last().unwrap(), release());
    }

    #[test]
    fn dead_link_before_first_report_sends_only_key_up() {
        let plan = Plan::build(&["abc"], T).unwrap();
        let mut l = Fake::new();
        l.alive_budget = 0;
        assert_eq!(run(&plan, &mut l), Outcome::Aborted);
        assert_eq!(l.sent, vec![release()]);
    }

    #[test]
    fn failed_key_down_aborts_then_releases() {
        let plan = Plan::build(&["abc"], T).unwrap();
        let mut l = Fake::new();
        l.fail_next_sends = 1; // first key-down fails
        assert_eq!(run(&plan, &mut l), Outcome::Aborted);
        assert_eq!(l.sent, vec![release()]);
    }

    #[test]
    fn failed_key_up_is_retried_while_alive() {
        let plan = Plan::build(&["abc"], T).unwrap();
        let mut l = Fake::new();
        l.fail_next_sends = 4; // key-down + 3 release attempts fail
        assert_eq!(run(&plan, &mut l), Outcome::Aborted);
        assert_eq!(l.sent, vec![release()]);
    }

    #[test]
    fn key_up_retry_stops_when_link_dies() {
        let plan = Plan::build(&["a"], T).unwrap();
        let mut l = Fake::new();
        l.fail_next_sends = usize::MAX;
        l.alive_budget = 2; // first report check + one retry check, then dead
        assert_eq!(run(&plan, &mut l), Outcome::Aborted);
        assert!(l.sent.is_empty());
    }
}
