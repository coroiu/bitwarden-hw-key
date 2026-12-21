use std::sync::{Arc, Mutex};

use super::*;

#[derive(Debug, Default)]
struct State {
    usb: UsbKbdState,
    ble_up: bool,
    ble_off: bool,
    generation: u32,
    sent: Vec<HidReport>,
    /// The link drops (or suspends) once this many reports are delivered.
    drop_at: Option<usize>,
}

#[derive(Clone, Default)]
struct Usb(Arc<Mutex<State>>);
#[derive(Clone, Default)]
struct Ble(Arc<Mutex<State>>);

impl ReportSink for Usb {
    fn generation(&self) -> u32 {
        self.0.lock().unwrap().generation
    }
    fn alive(&self, generation: u32) -> bool {
        let state = self.0.lock().unwrap();
        state.usb.usable() && state.generation == generation
    }
    fn send(&self, report: &HidReport) -> Result<(), SendError> {
        let mut state = self.0.lock().unwrap();
        if !state.usb.usable() {
            return Err(SendError);
        }
        state.sent.push(*report);
        if state.drop_at == Some(state.sent.len()) {
            state.usb.suspended = true;
            state.drop_at = None;
        }
        Ok(())
    }
}

impl UsbSink for Usb {
    fn state(&self) -> UsbKbdState {
        self.0.lock().unwrap().usb
    }
}

impl ReportSink for Ble {
    fn generation(&self) -> u32 {
        self.0.lock().unwrap().generation
    }
    fn alive(&self, generation: u32) -> bool {
        let state = self.0.lock().unwrap();
        state.ble_up && !state.ble_off && state.generation == generation
    }
    fn send(&self, report: &HidReport) -> Result<(), SendError> {
        let mut state = self.0.lock().unwrap();
        if !state.ble_up || state.ble_off {
            return Err(SendError);
        }
        state.sent.push(*report);
        if state.drop_at == Some(state.sent.len()) {
            state.ble_up = false;
            state.drop_at = None;
        }
        Ok(())
    }
}

impl BleSink for Ble {
    fn state(&self) -> HidLinkState {
        let state = self.0.lock().unwrap();
        match (state.ble_off, state.ble_up) {
            (true, _) => HidLinkState::Unavailable,
            (false, true) => HidLinkState::Connected,
            (false, false) => HidLinkState::Disconnected,
        }
    }
}

struct Rig {
    usb: Usb,
    ble: Ble,
    router: Router<Usb, Ble>,
    worker: Worker<Usb, Ble>,
}

impl Rig {
    fn new(usb_up: bool, ble_up: bool) -> Self {
        let (usb, ble) = (Usb::default(), Ble::default());
        usb.0.lock().unwrap().usb = UsbKbdState { keyboard_present: true, mounted: usb_up, suspended: false };
        ble.0.lock().unwrap().ble_up = ble_up;
        let (router, worker) = new(usb.clone(), ble.clone());
        Self { usb, ble, router, worker }
    }

    fn work(&mut self) {
        let job = self.worker.jobs.try_recv().expect("a queued job");
        self.worker.type_job(&job, &|_| {});
    }

    fn usb_sent(&self) -> Vec<HidReport> {
        self.usb.0.lock().unwrap().sent.clone()
    }

    fn ble_sent(&self) -> Vec<HidReport> {
        self.ble.0.lock().unwrap().sent.clone()
    }
}

fn text(s: &str) -> OutputRequest {
    OutputRequest { body: OutputRequestBody::TypeText(s.into()) }
}

fn sequence(steps: Vec<OutputStep>) -> OutputRequest {
    OutputRequest { body: OutputRequestBody::Sequence(steps) }
}

fn autofill() -> OutputRequest {
    sequence(vec![OutputStep::Type("ab".into()), OutputStep::Key(HidKey::Tab), OutputStep::Type("cd".into())])
}

#[test]
fn usb_wins_over_ble_and_only_it_is_typed_on() {
    let mut rig = Rig::new(true, true);
    assert_eq!(rig.router.enqueue(autofill()), Ok(OutputTransport::Usb));
    rig.work();
    assert_eq!(rig.usb_sent().len(), 10);
    assert_eq!(rig.usb_sent().last(), Some(&typist::release()));
    assert!(rig.ble_sent().is_empty());
}

#[test]
fn ble_without_usb_and_usb_with_bluetooth_off() {
    let mut rig = Rig::new(false, true);
    assert_eq!(rig.router.enqueue(text("a")), Ok(OutputTransport::Ble));
    rig.work();
    assert_eq!(rig.ble_sent().len(), 2);

    let mut rig = Rig::new(true, false);
    rig.ble.0.lock().unwrap().ble_off = true;
    assert_eq!(rig.router.link_state(), HidLinkState::Connected);
    assert_eq!(rig.router.enqueue(text("a")), Ok(OutputTransport::Usb));
    rig.work();
    assert_eq!(rig.usb_sent().len(), 2);
}

#[test]
fn no_link_reports_the_ble_state() {
    let mut rig = Rig::new(false, false);
    assert_eq!(rig.router.link_state(), HidLinkState::Disconnected);
    assert_eq!(rig.router.transport(), None);
    assert_eq!(rig.router.enqueue(text("a")), Err(Rejected::NoLink));
    rig.ble.0.lock().unwrap().ble_off = true;
    assert_eq!(rig.router.link_state(), HidLinkState::Unavailable);
}

#[test]
fn suspended_usb_is_no_target() {
    let rig = Rig::new(true, false);
    rig.usb.0.lock().unwrap().usb.suspended = true;
    assert_eq!(rig.router.transport(), None);
}

#[test]
fn one_request_at_a_time() {
    let mut rig = Rig::new(true, false);
    assert!(rig.router.enqueue(text("a")).is_ok());
    assert_eq!(rig.router.enqueue(text("b")), Err(Rejected::Busy));
    rig.work();
    assert!(rig.router.enqueue(text("b")).is_ok());
}

#[test]
fn refused_whole_and_nothing_is_sent() {
    let mut rig = Rig::new(true, false);
    let enter = sequence(vec![OutputStep::Type("a".into()), OutputStep::Key(HidKey::Enter)]);
    assert_eq!(rig.router.enqueue(enter), Err(Rejected::Enter));
    assert_eq!(rig.router.enqueue(text("pass\nword")), Err(Rejected::Enter));
    assert_eq!(rig.router.enqueue(text("pass\rword")), Err(Rejected::Enter));
    assert_eq!(rig.router.enqueue(text("p\u{e4}ss")), Err(Rejected::Unmappable));
    assert!(rig.worker.jobs.try_recv().is_err());
    assert!(rig.router.enqueue(text("ok")).is_ok(), "a refusal must not leave the keyboard busy");
}

#[test]
fn a_session_change_before_typing_aborts_without_failover() {
    for usb_up in [true, false] {
        let mut rig = Rig::new(usb_up, true);
        rig.router.enqueue(text("secret")).unwrap();
        let pinned = if usb_up { &rig.usb.0 } else { &rig.ble.0 };
        pinned.lock().unwrap().generation += 1;
        rig.work();
        // Only the key-up, on the pinned transport.
        let (on, other) = if usb_up { (rig.usb_sent(), rig.ble_sent()) } else { (rig.ble_sent(), rig.usb_sent()) };
        assert_eq!(on, vec![typist::release()]);
        assert!(other.is_empty());
    }
}

#[test]
fn a_key_up_lost_to_suspend_is_sent_on_resume() {
    let mut rig = Rig::new(true, true);
    rig.router.enqueue(text("abc")).unwrap();
    // The host suspends right after taking the first key-down.
    rig.usb.0.lock().unwrap().drop_at = Some(1);
    rig.work();
    assert_eq!(rig.usb_sent().len(), 1);
    assert!(rig.ble_sent().is_empty(), "never fails over");
    assert_eq!(rig.worker.owed, [true, false]);

    rig.worker.settle();
    assert_eq!(rig.worker.owed, [true, false], "still suspended");
    rig.usb.0.lock().unwrap().usb.suspended = false;
    rig.worker.settle();
    assert_eq!(rig.usb_sent().len(), 2);
    assert_eq!(rig.usb_sent()[1], typist::release());
    assert_eq!(rig.worker.owed, [false, false]);
}

#[test]
fn a_ble_drop_mid_request_aborts_and_frees_the_keyboard() {
    let mut rig = Rig::new(false, true);
    rig.router.enqueue(text("abc")).unwrap();
    rig.ble.0.lock().unwrap().drop_at = Some(3);
    rig.work();
    assert_eq!(rig.ble_sent().len(), 3);
    rig.ble.0.lock().unwrap().ble_up = true;
    assert!(rig.router.enqueue(text("a")).is_ok());
}

#[test]
fn run_ends_when_the_router_is_dropped() {
    let Rig { usb, mut router, worker, .. } = Rig::new(true, false);
    router.enqueue(text("a")).unwrap();
    drop(router);
    worker.run(|_| {});
    assert_eq!(usb.0.lock().unwrap().sent.len(), 2);
}
