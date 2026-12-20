//! The NFC thread (feature `nfc`): waits for a reader, speaks ISO-DEP with it
//! and hands each APDU to `fido-core`'s NFC binding.
//!
//! Only APDU headers, lengths and status codes are logged.
//!
//! The PN532 is re-configured after every release and hard reset, with
//! backoff, after any PN532 error. While NFC is switched off it is held in
//! reset, so there is no RF at all.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bhk_core::fido::now_ms;
use esp_idf_hal::cpu::Core;
use esp_idf_hal::delay::FreeRtos;
use esp_idf_hal::task::thread::ThreadSpawnConfiguration;
use fido_core::authenticator::Authenticator;
use fido_core::nfc::Nfc;
use fido_core::store::FidoStore;
use iso_dep::describe::Describer;
use iso_dep::{Event, Target, ATS};
use pn532_frame::{Received, TargetStatus};
use rand_core::{CryptoRng, CryptoRngCore, RngCore};

use crate::board::board_config::NfcPeripherals;
use crate::board::nfc_pn532::{Error, Pn532};

/// A reader keeps talking (presence checks at least) while the card is there.
const SESSION_IDLE: Duration = Duration::from_secs(5);
const BACKOFF_MIN_MS: u32 = 250;
const BACKOFF_MAX_MS: u32 = 8_000;
/// makeCredential used all but 2736 bytes of 12 KiB, and signing on approval
/// goes deeper. Internal RAM, as this thread writes credentials to flash.
const STACK_BYTES: usize = 24 * 1024;

/// Volatile storage for [`standalone_authenticator`].
#[derive(Default)]
pub struct RamStore(BTreeMap<String, Vec<u8>>);

impl FidoStore for RamStore {
    type Error = Infallible;

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.get(key).cloned()
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Infallible> {
        self.0.insert(key.to_owned(), value);
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), Infallible> {
        self.0.remove(key);
        Ok(())
    }
}

/// The hardware RNG, a true one while the radio (BLE) runs.
pub struct HardwareRng;

impl RngCore for HardwareRng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        // SAFETY: `dest` is a valid, writable buffer of the given length.
        unsafe { esp_idf_svc::sys::esp_fill_random(dest.as_mut_ptr().cast(), dest.len()) }
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for HardwareRng {}

/// An authenticator of the NFC thread's own, holding nothing across reboots.
/// The UI does not see it, so nothing that needs the user can be approved.
/// M3-41 passes the device's shared one instead.
pub fn standalone_authenticator() -> fido_core::Shared<RamStore, HardwareRng> {
    Arc::new(Mutex::new(Authenticator::new(
        RamStore::default(),
        HardwareRng,
        now_ms(),
    )))
}

/// Starts the NFC thread. Call with peripheral power (GPIO15) on, and after
/// the other threads exist. Failures are logged and leave the device without
/// NFC.
pub fn spawn<S, R>(peripherals: NfcPeripherals, authenticator: fido_core::Shared<S, R>)
where
    S: FidoStore + Send + 'static,
    R: CryptoRngCore + Send + 'static,
{
    let pn532 = match Pn532::new(peripherals) {
        Ok(pn532) => pn532,
        Err(e) => {
            log::error!("nfc: I2C or pin setup failed: {e}");
            return;
        }
    };
    log_heap("before the NFC thread");
    // Above everything else on the core NimBLE does not use: RATS wants its
    // answer within about 5 ms.
    let configured = ThreadSpawnConfiguration {
        priority: 20,
        pin_to_core: Some(Core::Core1),
        ..Default::default()
    }
    .set();
    if let Err(e) = configured {
        log::error!("nfc: thread configuration failed: {e}");
    }
    let spawned = std::thread::Builder::new()
        .name("nfc".into())
        .stack_size(STACK_BYTES)
        .spawn(move || Task::new(pn532, authenticator).run());
    if let Err(e) = spawned {
        log::error!("nfc: failed to spawn the thread: {e}");
    }
    if let Err(e) = ThreadSpawnConfiguration::default().set() {
        log::error!("nfc: thread configuration failed: {e}");
    }
}

fn log_heap(when: &str) {
    // SAFETY: plain heap queries, no preconditions.
    let (free, largest) = unsafe {
        use esp_idf_svc::sys::{
            heap_caps_get_free_size, heap_caps_get_largest_free_block, MALLOC_CAP_INTERNAL,
        };
        (
            heap_caps_get_free_size(MALLOC_CAP_INTERNAL),
            heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL),
        )
    };
    log::info!("nfc: internal heap {when}: free={free} largest={largest}");
}

fn stack_headroom() -> u32 {
    // SAFETY: null means the calling task.
    unsafe { esp_idf_svc::sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) }
}

struct Task<S, R> {
    pn532: Pn532,
    authenticator: fido_core::Shared<S, R>,
    nfc: Nfc,
    backoff_ms: u32,
}

impl<S: FidoStore, R: CryptoRngCore> Task<S, R> {
    fn new(pn532: Pn532, authenticator: fido_core::Shared<S, R>) -> Self {
        Self {
            pn532,
            authenticator,
            nfc: Nfc::new(),
            backoff_ms: BACKOFF_MIN_MS,
        }
    }

    fn run(mut self) -> ! {
        log_heap("in the NFC thread");
        crate::board::mem_report::register_thread("nfc");
        if let Err(e) = self.pn532.listen() {
            // Waits then fall back to polling the ready byte.
            log::error!("nfc: IRQ setup failed: {e}");
        }
        // Otherwise a re-configuration is enough.
        let mut needs_reset = true;
        let mut off = false;
        loop {
            if !enabled(&self.authenticator) {
                if !off {
                    self.pn532.power_down();
                    log::info!("nfc: off");
                    off = true;
                }
                needs_reset = true;
                FreeRtos::delay_ms(500);
                continue;
            }
            off = false;

            let ready = if needs_reset {
                self.pn532.init().map(|version| {
                    log::info!(
                        "nfc: PN532 ready, IC/ver/rev/support={version:02x?}, stack headroom={}",
                        stack_headroom()
                    );
                })
            } else {
                self.pn532.configure()
            };
            if let Err(e) = ready {
                self.back_off("setup", &e);
                needs_reset = true;
                continue;
            }
            needs_reset = false;

            let authenticator = Arc::clone(&self.authenticator);
            match self.pn532.target_init(&|| enabled(&authenticator)) {
                Ok(first) => {
                    // The first byte is the PN532's mode, then the frame.
                    let Some(target) = first.get(1..).and_then(Target::activate) else {
                        log::info!("nfc: activation without RATS");
                        continue;
                    };
                    if let Err(e) = self.session(target) {
                        self.back_off("session", &e);
                        needs_reset = true;
                    }
                }
                Err(Error::Cancelled) => {}
                // A first frame too long to be a RATS.
                Err(Error::Frame(pn532_frame::FrameError::Truncated)) => {
                    log::info!("nfc: activation with a long first frame");
                }
                Err(e) => {
                    self.back_off("TgInitAsTarget", &e);
                    needs_reset = true;
                }
            }
        }
    }

    fn back_off(&mut self, what: &str, error: &Error) {
        log::warn!("nfc: {what}: {error}; reset in {} ms", self.backoff_ms);
        FreeRtos::delay_ms(self.backoff_ms);
        self.backoff_ms = (self.backoff_ms * 2).min(BACKOFF_MAX_MS);
    }

    /// One activation. `Err` is a PN532 failure; a reader going away is not.
    fn session(&mut self, mut target: Target) -> Result<(), Error> {
        let started = Instant::now();
        // Nothing may come between the RATS and its answer, logging included.
        let status = self.pn532.send(&ATS)?;
        let ats_us = started.elapsed().as_micros();
        if status != 0 {
            log::info!("nfc: ATS not sent, status 0x{status:02x} after {ats_us} us");
            return Ok(());
        }
        self.backoff_ms = BACKOFF_MIN_MS;
        log::info!("nfc: activated, ATS sent {ats_us} us after the RATS was read");

        let result = self.exchange(&mut target);
        self.nfc.field_off(&mut lock(&self.authenticator), now_ms());
        let end = match result {
            Ok(end) => end,
            // The field went away without a release.
            Err(Error::Timeout) => "reader silent",
            Err(e) => return Err(e),
        };
        log::info!(
            "nfc: released ({end}) after {} ms, stack headroom={}, IRQ missed={}",
            started.elapsed().as_millis(),
            stack_headroom(),
            self.pn532.missed_irq,
        );
        Ok(())
    }

    /// Blocks until the activation is over and says why.
    fn exchange(&mut self, target: &mut Target) -> Result<&'static str, Error> {
        let mut describer = Describer::default();
        let mut receptions = TargetStatus::default();
        while enabled(&self.authenticator) {
            let data = self.pn532.receive(SESSION_IDLE)?;
            let Some((&status, block)) = data.split_first() else {
                return Err(Error::Protocol("empty TgGetInitiatorCommand"));
            };
            let received = receptions.read(status);
            if received != Received::Frame {
                log::info!("nfc: TgGetInitiatorCommand status 0x{status:02x}");
                if received == Received::Corrupted {
                    continue;
                }
                return Ok("released");
            }
            let mut last = None;
            let (reply, apdu) = match target.receive(block) {
                Event::Send(reply) => (reply, None),
                Event::Deselect(reply) => {
                    last = Some("deselected");
                    (reply, None)
                }
                Event::Apdu(command) => {
                    let received = Instant::now();
                    let response =
                        self.nfc
                            .apdu(&mut lock(&self.authenticator), &command, now_ms());
                    (
                        target.respond(&response),
                        Some((command, response, received)),
                    )
                }
                Event::Ignore => continue,
                Event::Overflow => return Ok("command too long"),
            };
            let status = self.pn532.send(&reply)?;
            // Logged once the response is on its way.
            if let Some((command, response, received)) = apdu {
                log::info!(
                    "nfc: {} in {} ms",
                    describer.exchange(&command, &response),
                    received.elapsed().as_millis()
                );
            }
            if status != 0 {
                log::info!("nfc: TgResponseToInitiator status 0x{status:02x}");
                return Ok("response not sent");
            }
            if let Some(end) = last {
                return Ok(end);
            }
        }
        Ok("NFC switched off")
    }
}

fn lock<S, R>(
    authenticator: &fido_core::Shared<S, R>,
) -> std::sync::MutexGuard<'_, Authenticator<S, R>> {
    authenticator.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The NFC switch in Settings.
fn enabled<S: FidoStore, R: CryptoRngCore>(authenticator: &fido_core::Shared<S, R>) -> bool {
    lock(authenticator).nfc_enabled()
}
