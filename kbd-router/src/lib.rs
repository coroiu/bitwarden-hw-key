//! Transport router and typing worker for the USB and BLE keyboards
//! (design `.planning/design/2026-12-20-usb-hid-keyboard.md`).
//!
//! [`Router`] runs on the UI thread: it picks the transport with
//! [`choose_transport`], pins it and its link session, validates the whole
//! request and hands one job to the [`Worker`]. The firmware implements the
//! two sinks; everything else is here so it is host-tested.
//!
//! - One request in flight; another is refused until it is done.
//! - A request with an unmappable character or anything that would press
//!   Enter is refused whole.
//! - A dropped link aborts. It never fails over to the other transport.
//! - A key-up that could not be delivered stays owed and is sent when the
//!   link is back, or a key held down on a sleeping host would auto-repeat.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::Duration;

use bhk_core::platform::{
    choose_transport, HidKey, HidLinkState, OutputRequest, OutputRequestBody, OutputStep, OutputTransport,
    TypingTarget, UsbKbdState,
};
use hid_keymap::typist::{self, Link, Outcome, Plan, SendError, Timing};
use hid_keymap::HidReport;

/// How often an owed key-up is retried.
pub const RELEASE_RETRY: Duration = Duration::from_millis(100);

/// One keyboard transport. Clones share the link.
pub trait ReportSink: Clone {
    /// Changes whenever the host session does (bus reset, BLE connect or
    /// disconnect, radio teardown).
    fn generation(&self) -> u32;
    /// The link is up and still in session `generation`.
    fn alive(&self, generation: u32) -> bool;
    /// Delivers one report to whatever host is there.
    ///
    /// # Errors
    ///
    /// [`SendError`] if there is no link or the report was not taken.
    fn send(&self, report: &HidReport) -> Result<(), SendError>;
}

pub trait UsbSink: ReportSink {
    fn state(&self) -> UsbKbdState;
}

pub trait BleSink: ReportSink {
    fn state(&self) -> HidLinkState;
}

/// Why [`Router::enqueue`] refused a request. Carries no request content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    NoLink,
    /// A request is still being typed.
    Busy,
    /// A character with no US-ASCII key.
    Unmappable,
    /// Enter is never sent.
    Enter,
    /// The worker is gone.
    Stopped,
}

struct Job {
    transport: OutputTransport,
    generation: u32,
    plan: Plan,
}

pub struct Router<U, B> {
    usb: U,
    ble: B,
    jobs: SyncSender<Job>,
    busy: Arc<AtomicBool>,
}

pub struct Worker<U, B> {
    usb: U,
    ble: B,
    jobs: Receiver<Job>,
    busy: Arc<AtomicBool>,
    /// A key-up still to be delivered, per transport (USB, BLE).
    owed: [bool; 2],
}

/// The UI half and the thread half of one keyboard.
pub fn new<U: UsbSink, B: BleSink>(usb: U, ble: B) -> (Router<U, B>, Worker<U, B>) {
    let (sender, receiver) = sync_channel(1);
    let busy = Arc::new(AtomicBool::new(false));
    let router = Router { usb: usb.clone(), ble: ble.clone(), jobs: sender, busy: Arc::clone(&busy) };
    (router, Worker { usb, ble, jobs: receiver, busy, owed: [false; 2] })
}

impl<U: UsbSink, B: BleSink> Router<U, B> {
    /// The transport a request enqueued now would be pinned to.
    #[must_use]
    pub fn transport(&self) -> Option<OutputTransport> {
        choose_transport(self.usb.state(), self.ble.state(), TypingTarget::Auto)
    }

    /// `Connected` with a target, else why BLE is not one.
    #[must_use]
    pub fn link_state(&self) -> HidLinkState {
        let ble = self.ble.state();
        if choose_transport(self.usb.state(), ble, TypingTarget::Auto).is_some() {
            HidLinkState::Connected
        } else {
            ble
        }
    }

    /// Plans `request` and hands it to the worker without blocking.
    ///
    /// # Errors
    ///
    /// [`Rejected`]; nothing of the request is typed then.
    pub fn enqueue(&mut self, request: OutputRequest) -> Result<OutputTransport, Rejected> {
        // Sessions are read first: a change after this aborts the job.
        let generations = (self.usb.generation(), self.ble.generation());
        let transport = self.transport().ok_or(Rejected::NoLink)?;
        let generation = match transport {
            OutputTransport::Usb => generations.0,
            OutputTransport::Ble => generations.1,
        };
        if self.busy.load(Ordering::SeqCst) {
            return Err(Rejected::Busy);
        }
        let plan = plan(request)?;
        self.busy.store(true, Ordering::SeqCst);
        if self.jobs.try_send(Job { transport, generation, plan }).is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return Err(Rejected::Stopped);
        }
        Ok(transport)
    }
}

fn plan(request: OutputRequest) -> Result<Plan, Rejected> {
    let steps = match request.body {
        OutputRequestBody::TypeText(text) => vec![OutputStep::Type(text)],
        OutputRequestBody::Sequence(steps) => steps,
    };
    let texts = steps
        .into_iter()
        .map(|step| match step {
            OutputStep::Type(text) => Ok(text),
            OutputStep::Key(HidKey::Tab) => Ok(HidKey::Tab.as_char().to_string()),
            OutputStep::Key(HidKey::Enter) => Err(Rejected::Enter),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // The keymap turns a newline inside a field into Enter.
    if texts.iter().any(|text| text.contains(['\n', '\r'])) {
        return Err(Rejected::Enter);
    }
    Plan::build(&texts, Timing::default()).map_err(|_| Rejected::Unmappable)
}

/// The sink and session one job is pinned to.
struct Pinned<'a, S, P> {
    sink: &'a S,
    generation: u32,
    pause: &'a P,
    /// The last delivered report held a key.
    held: bool,
}

impl<S: ReportSink, P: Fn(u32)> Link for Pinned<'_, S, P> {
    fn alive(&mut self) -> bool {
        self.sink.alive(self.generation)
    }

    fn send(&mut self, report: &HidReport) -> Result<(), SendError> {
        self.sink.send(report)?;
        self.held = *report != typist::release();
        Ok(())
    }

    fn pause(&mut self, ms: u32) {
        (self.pause)(ms);
    }
}

/// Types one plan; returns how it ended and whether a key-up is still owed.
fn drive<S: ReportSink, P: Fn(u32)>(sink: &S, job: &Job, pause: &P) -> (Outcome, bool) {
    let mut link = Pinned { sink, generation: job.generation, pause, held: false };
    let outcome = typist::run(&job.plan, &mut link);
    (outcome, link.held)
}

impl<U: UsbSink, B: BleSink> Worker<U, B> {
    /// Types jobs until the router is dropped. `pause` waits that many
    /// milliseconds.
    pub fn run(mut self, pause: impl Fn(u32)) {
        loop {
            let job = if self.owed == [false; 2] {
                // Nothing to retry: sleep until there is work.
                self.jobs.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                self.jobs.recv_timeout(RELEASE_RETRY)
            };
            match job {
                Ok(job) => self.type_job(&job, &pause),
                Err(RecvTimeoutError::Timeout) => self.settle(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn type_job(&mut self, job: &Job, pause: &impl Fn(u32)) {
        let (slot, (outcome, held)) = match job.transport {
            OutputTransport::Usb => (0, drive(&self.usb, job, pause)),
            OutputTransport::Ble => (1, drive(&self.ble, job, pause)),
        };
        // A completed or released job leaves no key down on this transport.
        self.owed[slot] = held;
        self.busy.store(false, Ordering::SeqCst);
        if outcome == Outcome::Aborted {
            log::warn!("typing over {} aborted", job.transport.label());
        }
    }

    /// Tries the owed key-ups.
    fn settle(&mut self) {
        let up = typist::release();
        self.owed[0] = self.owed[0] && self.usb.send(&up).is_err();
        self.owed[1] = self.owed[1] && self.ble.send(&up).is_err();
    }
}

#[cfg(test)]
mod tests;
