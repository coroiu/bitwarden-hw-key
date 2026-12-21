//! The BLE HID keyboard: `NimBLE` setup, the radio switch and [`BleSink`], the
//! BLE half of the typing worker (see [`super::typing`]).
//!
//! Advertises the device as a BLE HID keyboard via
//! [`esp32_nimble::BLEHIDDevice`] (HID service `0x1812`, Battery `0x180F`,
//! and Device Info `0x180A`, per the standard BLE HID-over-GATT profile).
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
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bhk_core::platform::HidLinkState;
use esp_idf_svc::sys;
use esp32_nimble::{
    enums::{AuthReq, SecurityIOCap},
    hid::*,
    utilities::mutex::Mutex as NimbleMutex,
    BLEAdvertisementData, BLECharacteristic, BLEDevice, BLEError, BLEHIDDevice,
};
use hid_keymap::typist::SendError;
use hid_keymap::HidReport;
use kbd_router::ReportSink;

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
    /// `None` while the radio is down. Held while a report is sent, so the
    /// stack is never torn down under a notify.
    radio: Mutex<Option<Radio>>,
    /// Counts connects, disconnects and teardowns: a request never carries
    /// over to another host session. An `Arc` of its own for the `NimBLE`
    /// callbacks.
    generation: Arc<AtomicU32>,
}

impl Shared {
    fn radio(&self) -> std::sync::MutexGuard<'_, Option<Radio>> {
        self.radio.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The BLE keyboard as the router and the typing worker see it.
#[derive(Clone)]
pub struct BleSink {
    shared: Arc<Shared>,
}

impl ReportSink for BleSink {
    fn generation(&self) -> u32 {
        self.shared.generation.load(Ordering::SeqCst)
    }

    fn alive(&self, generation: u32) -> bool {
        self.generation() == generation && kbd_router::BleSink::state(self) == HidLinkState::Connected
    }

    fn send(&self, report: &HidReport) -> Result<(), SendError> {
        let radio = self.shared.radio();
        let radio = radio.as_ref().filter(|_| ble_connected()).ok_or(SendError)?;
        send_report(&radio.input_report, &radio.boot_input, report);
        Ok(())
    }
}

impl kbd_router::BleSink for BleSink {
    /// `ble_connected` is only asked while the radio is up and locked, so the
    /// stack can never be re-initialized from here.
    fn state(&self) -> HidLinkState {
        if self.shared.radio().is_none() {
            HidLinkState::Unavailable
        } else if ble_connected() {
            HidLinkState::Connected
        } else {
            HidLinkState::Disconnected
        }
    }
}

/// The BLE radio and its HID service.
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
}

impl BleHidKeyboard {
    /// Brings the radio up if `allowed` and `on`; see
    /// [`Self::set_bluetooth`] for later changes.
    ///
    /// # Errors
    ///
    /// Returns [`BLEError`] if any `NimBLE` GATT/advertising call fails
    /// (e.g. `BLEAdvertisementData` construction or `start()`).
    pub fn new(allowed: bool, on: bool) -> Result<Self, BLEError> {
        let mut keyboard = Self { shared: Arc::default(), allowed, on: false };
        if allowed && on {
            keyboard.start()?;
        }
        Ok(keyboard)
    }

    /// Initializes `NimBLE` security + the HID-over-GATT service set, starts
    /// advertising.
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
        let generation = Arc::clone(&self.shared.generation);
        server.on_connect(move |_, _| {
            generation.fetch_add(1, Ordering::SeqCst);
        });
        let generation = Arc::clone(&self.shared.generation);
        server.on_disconnect(move |_, _| {
            generation.fetch_add(1, Ordering::SeqCst);
        });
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

        *self.shared.radio() = Some(Radio { input_report, boot_input });
        self.on = true;
        Ok(())
    }

    /// The sink the router types through.
    #[must_use]
    pub fn sink(&self) -> BleSink {
        BleSink { shared: Arc::clone(&self.shared) }
    }

    /// Drops any connection, stops advertising and deinitializes the host and
    /// the controller. `false` if the stack would not stop.
    fn stop(&mut self) -> bool {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        *self.shared.radio() = None;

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

    /// See [`bhk_core::platform::KeyboardOutput::set_bluetooth`].
    pub fn set_bluetooth(&mut self, on: bool) -> bool {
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

/// `true` if a BLE central is currently connected. Only call with the stack
/// running: `take` initializes it on first use.
fn ble_connected() -> bool {
    BLEDevice::take().get_server().connected_count() > 0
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
