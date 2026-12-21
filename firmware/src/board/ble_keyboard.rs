//! [`bhk_core::platform::KeyboardOutput`] for the T-Embed — the real BLE
//! HID keyboard actuator (bead `ai-bitwarden-hw-key-gty.9`), replacing
//! the earlier `UnavailableKeyboard` placeholder (bead
//! `ai-bitwarden-hw-key-gty.1`), now removed.
//!
//! Advertises the device as a BLE HID keyboard via
//! [`esp32_nimble::BLEHIDDevice`] (HID service `0x1812`, Battery `0x180F`,
//! and Device Info `0x180A`, per the standard BLE HID-over-GATT profile),
//! accepts a single central connection, and types text enqueued through
//! [`KeyboardOutput::type_text`] via a dedicated `FreeRTOS` typing-worker
//! task — mirroring `main.rs`'s `serial_sync_rx_loop` shape (its own
//! thread, a generous stack, tight lock scoping around the shared state
//! only) so a slow host or a long type sequence never stalls the render
//! loop. `type_text` itself only pushes onto a bounded queue and returns
//! immediately, per the ADR's non-blocking-enqueue contract.
//!
//! # Security config — SCOPE BOUNDARY (bead `ai-bitwarden-hw-key-gty.9`)
//!
//! Uses [`SecurityIOCap::NoInputNoOutput`] + [`AuthReq::Bond`]: "Just
//! Works" pairing (no passkey exchange, nothing to display) with bonding
//! enabled so `CONFIG_BT_NIMBLE_NVS_PERSIST` (bead
//! `ai-bitwarden-hw-key-gty.8`) has a bond record to actually persist.
//! This is deliberately the *minimal* security config that gets a working
//! connection + typing — proper pairing UX (`SecurityIOCap::DisplayOnly`
//! plus an on-screen 6-digit passkey via `BLEServer::on_passkey_request`)
//! and verifying bond persistence across a real reboot is bead
//! `ai-bitwarden-hw-key-gty.10`'s job, not this one's. Do not add
//! passkey-display UI here.
//!
//! # What is and isn't verified
//!
//! This module **builds and links** for `xtensa-esp32s3-espidf` — the
//! first time real (non-spike) `NimBLE` Rust code is part of the product
//! binary (see bead `ai-bitwarden-hw-key-gty.3`'s spike for the isolated
//! feasibility probe this is built on). Nothing here has run against real
//! hardware: advertising, pairing, connection, and actual keystroke
//! delivery to a host are all UNVERIFIED until a board session — per the
//! bead's dispatch, this bead is BUILD ONLY, flashing is a separate step
//! the orchestrator + Andreas do together.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest, OutputRequestBody, OutputStep};
use esp_idf_svc::sys;
use esp32_nimble::{
    enums::{AuthReq, SecurityIOCap},
    hid::*,
    utilities::mutex::Mutex as NimbleMutex,
    BLEAdvertisementData, BLECharacteristic, BLEDevice, BLEError, BLEHIDDevice,
};
use hid_keymap::HidReport;

/// The one HID report ID this device uses. A single boot-keyboard
/// collection needs no report multiplexing (contrast the upstream
/// `esp32-nimble` keyboard example, which also defines a media-keys
/// collection under report ID `0x02` — out of scope for the M2 `PoC`).
const KEYBOARD_ID: u8 = 0x01;

/// Standard USB HID boot-keyboard report descriptor: an 8-byte input
/// report (1 modifier byte + 1 reserved byte + 6 simultaneous keycodes,
/// matching `hid_keymap::HidReport::to_bytes`'s wire format exactly) plus
/// a 1-byte LED output report (Num/Caps/Scroll Lock etc. — this actuator
/// never reads it, but a compliant boot-keyboard HID collection needs it
/// present for maximum host compatibility, per the bead's "8-byte input,
/// LED output" scope). Copied from `esp32-nimble`'s own
/// `examples/ble_keyboard.rs` (the "Keyboard" collection only — that
/// example's separate Media Keys collection is dropped, out of scope
/// here).
const HID_REPORT_DESCRIPTOR: &[u8] = hid!(
    (USAGE_PAGE, 0x01), // Generic Desktop Ctrls
    (USAGE, 0x06),      // Keyboard
    (COLLECTION, 0x01), // Application
    (REPORT_ID, KEYBOARD_ID),
    (USAGE_PAGE, 0x07), // Kbrd/Keypad
    (USAGE_MINIMUM, 0xE0),
    (USAGE_MAXIMUM, 0xE7),
    (LOGICAL_MINIMUM, 0x00),
    (LOGICAL_MAXIMUM, 0x01),
    (REPORT_SIZE, 0x01),
    (REPORT_COUNT, 0x08),
    (HIDINPUT, 0x02), // Modifier byte
    (REPORT_COUNT, 0x01),
    (REPORT_SIZE, 0x08),
    (HIDINPUT, 0x01), // Reserved byte
    (REPORT_COUNT, 0x05),
    (REPORT_SIZE, 0x01),
    (USAGE_PAGE, 0x08), // LEDs
    (USAGE_MINIMUM, 0x01),
    (USAGE_MAXIMUM, 0x05),
    (HIDOUTPUT, 0x02), // 5 LED bits
    (REPORT_COUNT, 0x01),
    (REPORT_SIZE, 0x03),
    (HIDOUTPUT, 0x01), // 3 padding bits
    (REPORT_COUNT, 0x06),
    (REPORT_SIZE, 0x08),
    (LOGICAL_MINIMUM, 0x00),
    (LOGICAL_MAXIMUM, 0x65),
    (USAGE_PAGE, 0x07),
    (USAGE_MINIMUM, 0x00),
    (USAGE_MAXIMUM, 0x65),
    (HIDINPUT, 0x00), // 6 keycode bytes
    (END_COLLECTION),
);

/// Bound on [`BleHidKeyboard`]'s outbound typing queue. Generous relative
/// to actual demand: today's UI can only ever have one "Type ..." action
/// menu row activated at a time (see
/// `core::credential_detail_view`'s action menu), so in practice at most
/// one [`OutputRequest`] is ever enqueued between typing-worker drains.
/// This headroom just absorbs a burst (e.g. a future feature that emits
/// more than one request per activation) without `type_text` starting to
/// reject requests the moment the worker is mid-sequence on the previous
/// one.
const QUEUE_CAPACITY: usize = 4;

/// Delay between consecutive HID reports (each character is a key-down
/// followed by a key-up, so this elapses twice per typed character).
/// Starting point per the bead's "~8-15ms, tune on hw" guidance — 10ms is
/// the middle of that range. Real-hardware pacing (does the host actually
/// register every character at this rate, or does it need to be slower/
/// can it be faster) is UNVERIFIED until a board session; this constant
/// is deliberately easy to find and retune once there's real evidence.
const INTER_REPORT_DELAY: Duration = Duration::from_millis(10);

/// Extra pause BEFORE every [`OutputStep`] but the first one in a
/// `Sequence` (bead `ai-bitwarden-hw-key-gty.13`) — on top of
/// [`INTER_REPORT_DELAY`]'s per-report pacing. Gives a real host time to
/// register the *previous* step (in particular, the `Key(Tab)` that moves
/// it to a new form field) before this step's keystrokes start arriving; a
/// lone `TypeText` request never needed this since it was always exactly
/// one step. Starting point per the same "pick a plausible value, tune on
/// hw" approach `INTER_REPORT_DELAY` used — real-hardware pacing is
/// UNVERIFIED until a board session exercises the Autofill sequence.
const INTER_STEP_DELAY: Duration = Duration::from_millis(50);

/// How long the typing-worker thread sleeps between polls of the shared
/// queue when it's empty. Not latency-sensitive (a user just activated a
/// menu row a moment before this queue could have anything in it, there's
/// no frame budget riding on this thread specifically), so a plain sleep
/// poll — not a condvar — keeps this consistent with `serial_sync_rx_loop`
/// and `usb-link-echo`'s own "sleep between polls" pattern in `main.rs`.
const QUEUE_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Least free internal RAM to bring the radio back up at runtime: `NimBLE`'s
/// init hangs, rather than fails, when the controller cannot allocate. About
/// 90K is free with the radio up, and more with it down.
const RADIO_MIN_FREE_INTERNAL: usize = 64 * 1024;

/// How long to wait for a dropped connection to close before the stack goes
/// down (which closes it anyway).
const DISCONNECT_WAIT: Duration = Duration::from_secs(1);

/// The input characteristics of the running stack.
struct Radio {
    input_report: Arc<NimbleMutex<BLECharacteristic>>,
    boot_input: Arc<NimbleMutex<BLECharacteristic>>,
}

/// What the typing worker shares with the render thread.
#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<OutputRequest>>,
    /// `None` while the radio is down. Held while a report is sent, so the
    /// stack is never torn down under a notify.
    radio: Mutex<Option<Radio>>,
    /// Counts teardowns: a request never carries over to a restarted radio.
    generation: AtomicU32,
}

/// The real BLE HID keyboard actuator. `type_text` only pushes onto a
/// shared, bounded queue and returns immediately; a dedicated typing-worker
/// thread drains it and writes HID reports over BLE.
///
/// Off means the `NimBLE` host and the controller are deinitialized, not just
/// not advertising. Bonds live in NVS and survive.
pub struct BleHidKeyboard {
    shared: Arc<Shared>,
    /// False for a boot that sits out BLE (safe mode): `NimBLE` must then not
    /// be touched, whatever the setting says.
    allowed: bool,
    /// The stack is running.
    on: bool,
    worker_started: bool,
}

impl BleHidKeyboard {
    /// Brings the radio up if `allowed` and `on`; see
    /// [`KeyboardOutput::set_bluetooth`] for later changes.
    ///
    /// # Errors
    ///
    /// Returns [`BLEError`] if any `NimBLE` GATT/advertising call fails
    /// (e.g. `BLEAdvertisementData` construction or `start()`).
    pub fn new(allowed: bool, on: bool) -> Result<Self, BLEError> {
        let mut keyboard = Self { shared: Arc::default(), allowed, on: false, worker_started: false };
        if allowed && on {
            keyboard.start()?;
        }
        Ok(keyboard)
    }

    /// Initializes `NimBLE` security + the HID-over-GATT service set, starts
    /// advertising, and spawns the typing-worker thread the first time.
    ///
    /// # Panics
    ///
    /// Panics if the typing-worker thread fails to spawn (an
    /// `std::thread::Builder::spawn` failure here means the OS/FreeRTOS
    /// couldn't allocate the thread's stack at all).
    fn start(&mut self) -> Result<(), BLEError> {
        // A no-op on the first start, where `take` below initializes; needed
        // after a `deinit`, where `take` does not.
        BLEDevice::init();
        let device = BLEDevice::take();
        // "Just Works" pairing + bonding — see this module's doc comment
        // for why this is the deliberately minimal security config for
        // THIS bead (gty.9); gty.10 upgrades to DisplayOnly + passkey UI.
        device.security().set_auth(AuthReq::Bond).set_io_cap(SecurityIOCap::NoInputNoOutput).resolve_rpa();

        let server = device.get_server();
        let mut hid = BLEHIDDevice::new(server);

        // Report-protocol-mode characteristics (what a paired, fully
        // negotiated host uses)...
        let input_report = hid.input_report(KEYBOARD_ID);
        let _output_report = hid.output_report(KEYBOARD_ID);
        // ...and boot-protocol-mode characteristics (what a host that
        // hasn't yet switched to report mode, e.g. very early in a BIOS/
        // pre-driver-load window, expects) — the bead's "boot+report
        // modes" ask. Writing every report to both (see `send_report`
        // below) is safe and simple: `BLECharacteristic::notify` only
        // actually sends to connections subscribed to *that*
        // characteristic (see `esp32-nimble`'s `notify`/`subscribed_list`),
        // so whichever mode the connected host didn't negotiate is a
        // harmless no-op rather than a wrong or duplicate keystroke.
        let boot_input = hid.boot_input();
        let _boot_output = hid.boot_output();

        hid.manufacturer("Bitwarden");
        // USB-IF-style PnP ID (sig=Bluetooth SIG assigned, per upstream's
        // own example) — not a registered Bitwarden VID/PID, just a
        // placeholder distinguishing value; no product requirement ties a
        // specific PnP ID to this device yet.
        hid.pnp(0x02, 0x05ac, 0x820a, 0x0210);
        hid.hid_info(0x00, 0x01);
        hid.report_map(HID_REPORT_DESCRIPTOR);
        hid.set_battery_level(100);

        let advertising = device.get_advertising();
        advertising.lock().scan_response(false).set_data(
            BLEAdvertisementData::new()
                .name("Bitwarden Key")
                .appearance(0x03C1) // HID Generic Keyboard
                .add_service_uuid(hid.hid_service().lock().uuid()),
        )?;
        advertising.lock().start()?;

        *self.shared.radio.lock().unwrap_or_else(PoisonError::into_inner) = Some(Radio { input_report, boot_input });
        if !self.worker_started {
            let shared = Arc::clone(&self.shared);
            std::thread::Builder::new()
                .name("ble-hid-typing".into())
                .stack_size(16 * 1024)
                .spawn(move || typing_worker_loop(&shared))
                .expect("failed to spawn the BLE HID typing-worker thread");
            self.worker_started = true;
        }
        self.on = true;
        Ok(())
    }

    /// Drops any connection, stops advertising and deinitializes the host and
    /// the controller. `false` if the stack would not stop.
    fn stop(&mut self) -> bool {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        *self.shared.radio.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).clear();

        let device = BLEDevice::take();
        let server = device.get_server();
        // Else the disconnect below starts advertising again.
        server.advertise_on_disconnect(false);
        if let Err(e) = device.get_advertising().lock().stop() {
            log::debug!("bluetooth off: advertising was not running: {e:?}");
        }
        let connections: Vec<u16> = server.connections().map(|c| c.conn_handle()).collect();
        for connection in connections {
            if let Err(e) = server.disconnect(connection) {
                log::warn!("bluetooth off: disconnect failed: {e:?}");
            }
        }
        let started = Instant::now();
        while server.connected_count() > 0 && started.elapsed() < DISCONNECT_WAIT {
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Err(e) = BLEDevice::deinit_full() {
            log::error!("bluetooth off: the BLE stack did not stop: {e}");
            return false;
        }
        self.on = false;
        log::info!("bluetooth off");
        super::mem_report::stage("bluetooth off");
        true
    }
}

/// `true` if a BLE central is currently connected. Only call with the stack
/// running: `take` initializes it on first use.
fn ble_connected() -> bool {
    BLEDevice::take().get_server().connected_count() > 0
}

impl KeyboardOutput for BleHidKeyboard {
    fn type_text(&mut self, request: OutputRequest) -> bool {
        // Gate on connection state at enqueue time, not just consumption
        // time: per the ADR, the UI already gates the "Type ..." action
        // menu rows on `Connected` (bead `ai-bitwarden-hw-key-gty.7`), but
        // re-checking here closes the race where the host disconnects
        // between that menu rendering and the row actually being
        // activated — rejecting immediately is strictly better than
        // silently queuing a request that would otherwise sit until
        // whatever host connects *next* (possibly not the one the user
        // intended to type into).
        if !(self.on && ble_connected()) {
            log::warn!("BleHidKeyboard::type_text: rejecting {request:?}, no host connected");
            return false;
        }

        let mut queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= QUEUE_CAPACITY {
            log::warn!("BleHidKeyboard::type_text: rejecting {request:?}, outbound queue full ({QUEUE_CAPACITY})");
            return false;
        }
        queue.push_back(request);
        true
    }

    fn link_state(&self) -> HidLinkState {
        if !self.on {
            HidLinkState::Unavailable
        } else if ble_connected() {
            HidLinkState::Connected
        } else {
            HidLinkState::Disconnected
        }
    }

    fn set_bluetooth(&mut self, on: bool) -> bool {
        if on == self.on {
            return true;
        }
        if !on {
            return self.stop();
        }
        if !self.allowed {
            log::warn!("bluetooth on: this boot sits out BLE");
            return false;
        }
        // SAFETY: reads a heap statistic.
        let free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) };
        if free < RADIO_MIN_FREE_INTERNAL {
            log::error!("bluetooth on: only {free} bytes of internal RAM free, on at the next boot");
            return false;
        }
        match self.start() {
            Ok(()) => {
                log::info!("bluetooth on");
                super::mem_report::stage("bluetooth on");
                true
            }
            Err(e) => {
                log::error!("bluetooth on failed: {e:?}");
                // `stop` leaves `on` false either way.
                self.stop();
                false
            }
        }
    }
}

/// The typing-worker thread body (spawned by the first radio start):
/// drains `queue`, resolves each request into its ordered
/// [`OutputStep`]s (a plain `TypeText` is one `Type` step; a `Sequence`,
/// e.g. Autofill's bead `ai-bitwarden-hw-key-gty.13`
/// `[Type(username), Key(Tab), Type(password)]`, is several), runs each
/// step's text through `hid_keymap::text_to_reports`, and writes the
/// resulting key-down/key-up report sequence to both HID input-report
/// characteristics with [`INTER_REPORT_DELAY`] pacing between reports and
/// [`INTER_STEP_DELAY`] pacing between steps.
///
/// Runs on its own dedicated thread rather than inline in the render loop
/// — same rationale as `main.rs`'s `serial_sync_rx_loop`: a full type
/// sequence takes tens to hundreds of milliseconds (report count times
/// [`INTER_REPORT_DELAY`], plus [`INTER_STEP_DELAY`] between steps), which
/// would stall every other frame's input polling and rendering if it ran
/// on the main task instead.
///
/// The queue and the radio are locked only around the actual
/// pop/write calls, never across `hid_keymap::text_to_reports` or the
/// inter-report/inter-step sleeps — keeping lock scope minimal so
/// `type_text` (called from the render-loop thread) is never kept waiting
/// on this thread's sleep.
fn typing_worker_loop(shared: &Shared) -> ! {
    super::mem_report::register_thread("ble-hid-typing");
    loop {
        let (next, generation) = {
            let mut guard = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.pop_front(), shared.generation.load(Ordering::SeqCst))
        };

        let Some(request) = next else {
            std::thread::sleep(QUEUE_POLL_INTERVAL);
            continue;
        };

        // The host may have disconnected between `type_text`'s enqueue-
        // time check and this drain (e.g. a queued-but-not-yet-typed
        // request from just before a disconnect) -- drop rather than type
        // into whatever host connects next.
        let ready = shared.radio.lock().unwrap_or_else(PoisonError::into_inner).is_some() && ble_connected();
        if !ready {
            log::warn!("ble-hid-typing: dropping queued {request:?}, no host connected");
            continue;
        }

        let steps: Vec<OutputStep> = match request.body {
            OutputRequestBody::TypeText(text) => vec![OutputStep::Type(text)],
            OutputRequestBody::Sequence(steps) => steps,
        };
        // `steps` (and each `OutputStep::Type`'s `String`) go out of scope
        // at the end of this iteration and are never touched again after
        // being turned into HID scancodes below -- the same "read at emit
        // time, drop promptly" plaintext-lifetime rule the single-
        // `TypeText` predecessor of this loop already followed.

        'steps: for (index, step) in steps.into_iter().enumerate() {
            // A control key (`Key(Tab)`/`Key(Enter)`) is itself just
            // another `hid_keymap::text_to_reports` input -- that table
            // already maps `'\t'`/`'\n'` to the Tab/Enter usage IDs (see
            // `HidKey::as_char`), so no separate keycode path is needed
            // here.
            let text = match step {
                OutputStep::Type(text) => text,
                OutputStep::Key(key) => key.as_char().to_string(),
            };

            if index > 0 {
                // Lets a real host register the previous step (in
                // particular, a Tab moving it to a new form field) before
                // this step's keystrokes start arriving -- see
                // `INTER_STEP_DELAY`'s doc comment.
                std::thread::sleep(INTER_STEP_DELAY);
            }

            let result = hid_keymap::text_to_reports(&text);
            if !result.dropped.is_empty() {
                log::warn!("ble-hid-typing: dropped {} unmappable character(s) (not in the US-ASCII keymap)", result.dropped.len());
            }

            for report in result.reports {
                {
                    let radio = shared.radio.lock().unwrap_or_else(PoisonError::into_inner);
                    let Some(radio) = radio.as_ref().filter(|_| shared.generation.load(Ordering::SeqCst) == generation) else {
                        break 'steps;
                    };
                    send_report(&radio.input_report, &radio.boot_input, &report);
                }
                std::thread::sleep(INTER_REPORT_DELAY);
            }
        }
    }
}

/// Writes one HID report to both the report-mode and boot-mode input
/// characteristics (see [`BleHidKeyboard::start`]'s comments on why
/// writing to both is safe) and notifies whichever connections are
/// subscribed.
fn send_report(input_report: &Arc<NimbleMutex<BLECharacteristic>>, boot_input: &Arc<NimbleMutex<BLECharacteristic>>, report: &HidReport) {
    let bytes = report.to_bytes();
    input_report.lock().set_value(&bytes).notify();
    boot_input.lock().set_value(&bytes).notify();
}
