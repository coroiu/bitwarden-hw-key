//! M3-08 spike (bead ai-bitwarden-hw-key-qqo.8, feature `nfc-spike`): the
//! PN532 as an ISO14443-4A card. ISO-DEP is done here, not by the PN532: its
//! own emulation advertises FWI 9 (154 ms) and never asks for more time. Answers the FIDO SELECT and a canned getInfo,
//! logs every APDU, and delays the FIDO responses in growing 100 ms steps to
//! find how long the reader waits for one.
//!
//! Throwaway: M3-40 replaces it with `board::nfc_pn532`.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use esp_idf_hal::delay::{Ets, FreeRtos, TickType};
use esp_idf_hal::gpio::{AnyIOPin, AnyOutputPin, Input, Output, PinDriver, Pull};
use esp_idf_hal::cpu::Core;
use esp_idf_hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_hal::units::Hertz;

use crate::board::board_config::NfcPeripherals;

const ADDRESS: u8 = 0x24;
const I2C_TIMEOUT_MS: u64 = 100;
const READY: u8 = 0x01;
const NOT_READY: &str = "not ready in time";

/// Longest response read: an extended `TgGetData` frame plus the ready byte.
const READ_BUF: usize = 1 + pn532_frame::MAX_PAYLOAD + pn532_frame::OVERHEAD;

const DELAY_STEP_MS: u64 = 300;
const DELAY_MAX_MS: u64 = 3000;

/// How long to wait for a reader before probing as one ourselves.
const TARGET_WAIT: Duration = Duration::from_secs(30);

/// RATS answer: TL, T0 (TA, TB, TC follow; FSC 64), TA (106 kbit/s only),
/// TB (FWI 14, about 4.9 s; SFGI 0), TC (no CID, no NAD).
const ATS: [u8; 5] = [0x05, 0x75, 0x00, 0xE0, 0x00];

const FIDO_AID: [u8; 8] = [0xA0, 0x00, 0x00, 0x06, 0x47, 0x2F, 0x00, 0x01];

/// CTAP2 status OK plus `fido_core::info::get_info(true)`.
const GET_INFO: &[u8] = b"\x00\xA6\x01\x81\x68FIDO_2_0\
\x03\x50\x4f\xba\x3e\x7d\x23\xee\x47\x7f\xb6\x3e\x3e\xbd\xd4\xbf\x11\x28\
\x04\xA4\x62rk\xF5\x62up\xF5\x62uv\xF5\x64plat\xF4\
\x05\x19\x04\xB0\x09\x82\x63usb\x63nfc\x0A\x81\xA2\x63alg\x26\x64type\x6Apublic-key";

pub struct Nfc {
    pn532: Pn532,
    /// What the probe with GPIO15 low saw.
    unpowered_probe: String,
}

struct Pn532 {
    /// Behind a mutex from the start: BQ27220 and BQ25896 share the bus.
    bus: Arc<Mutex<I2cDriver<'static>>>,
    reset: PinDriver<'static, AnyOutputPin, Output>,
    irq: PinDriver<'static, AnyIOPin, Input>,
    /// How often IRQ was low / high when the status byte said "ready".
    irq_low: u32,
    irq_high: u32,
    /// Writes that had to be repeated.
    write_retries: u32,
}

/// Sets up the bus and probes the PN532 while GPIO15 (peripheral power) is
/// driven low. The pin is released again on return.
pub fn prepare(p: NfcPeripherals, power: &mut AnyOutputPin) -> Nfc {
    let config = I2cConfig::new()
        .baudrate(Hertz(400_000))
        .sda_enable_pullup(true)
        .scl_enable_pullup(true);
    let bus = I2cDriver::new(p.i2c, p.sda, p.scl, &config).expect("nfc: I2C0 init failed");
    let mut irq = PinDriver::input(AnyIOPin::from(p.irq)).expect("nfc: IRQ pin");
    irq.set_pull(Pull::Up).expect("nfc: IRQ pull-up");
    let mut pn532 = Pn532 {
        bus: Arc::new(Mutex::new(bus)),
        reset: PinDriver::output(AnyOutputPin::from(p.reset)).expect("nfc: reset pin"),
        irq,
        irq_low: 0,
        irq_high: 0,
        write_retries: 0,
    };

    let mut gpio15 = PinDriver::output(power).expect("nfc: GPIO15");
    gpio15.set_low().expect("nfc: GPIO15 low");
    FreeRtos::delay_ms(1000);
    pn532.reset();
    let unpowered_probe = format!("{:x?}", pn532.firmware_version());
    drop(gpio15);

    Nfc { pn532, unpowered_probe }
}

/// Runs the card loop on its own thread. Call once GPIO15 is high.
pub fn spawn(nfc: Nfc) {
    log_heap("before the NFC thread");
    // Above everything else on the core NimBLE does not use: activation has
    // a 5 ms deadline.
    ThreadSpawnConfiguration { priority: 20, pin_to_core: Some(Core::Core1), ..Default::default() }
        .set()
        .expect("nfc: thread configuration");
    std::thread::Builder::new()
        .name("nfc-spike".into())
        .stack_size(8 * 1024)
        .spawn(move || Card::new(nfc).run())
        .expect("nfc: failed to spawn the thread");
    ThreadSpawnConfiguration::default().set().expect("nfc: thread configuration");
}

/// `bytes` without its zero tail, at most 64 of them: enough to see what a
/// frame that does not decode looks like.
fn trim(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
    &bytes[..end.min(64)]
}

fn log_heap(when: &str) {
    // SAFETY: plain heap queries, no preconditions.
    let (free, largest) = unsafe {
        use esp_idf_svc::sys::{heap_caps_get_free_size, heap_caps_get_largest_free_block, MALLOC_CAP_INTERNAL};
        (heap_caps_get_free_size(MALLOC_CAP_INTERNAL), heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL))
    };
    log::info!("nfc: internal heap {when}: free={free} largest={largest}");
}

impl Pn532 {
    fn reset(&mut self) {
        let _ = self.reset.set_low();
        FreeRtos::delay_ms(100);
        let _ = self.reset.set_high();
        FreeRtos::delay_ms(100);
    }

    /// Retried: the PN532 NAKs its address for a moment after some responses.
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut attempt = 0;
        loop {
            let result = {
                let mut bus = self.bus.lock().unwrap_or_else(PoisonError::into_inner);
                bus.write(ADDRESS, bytes, TickType::new_millis(I2C_TIMEOUT_MS).ticks())
            };
            match result {
                Ok(()) => {
                    self.write_retries += attempt;
                    return Ok(());
                }
                Err(e) if attempt >= 20 => return Err(format!("I2C write: {e}")),
                Err(_) => {
                    attempt += 1;
                    Ets::delay_ms(1);
                }
            }
        }
    }

    fn read(&self, buf: &mut [u8]) -> Result<(), String> {
        let mut bus = self.bus.lock().unwrap_or_else(PoisonError::into_inner);
        bus.read(ADDRESS, buf, TickType::new_millis(I2C_TIMEOUT_MS).ticks())
            .map_err(|e| format!("I2C read: {e}"))
    }

    /// Polls the ready byte. `None` waits forever.
    fn wait_ready(&mut self, timeout: Option<Duration>) -> Result<(), String> {
        let start = Instant::now();
        let mut yielded = start;
        loop {
            let mut status = [0];
            let irq_low = self.irq.is_low();
            // The PN532 may NAK while it is busy.
            if self.read(&mut status).is_ok() && status[0] == READY {
                if irq_low {
                    self.irq_low += 1;
                } else {
                    self.irq_high += 1;
                }
                return Ok(());
            }
            let waited = start.elapsed();
            if timeout.is_some_and(|limit| waited > limit) {
                return Err(NOT_READY.into());
            }
            // Busy polling: RATS wants its answer within 5 ms and a tick is
            // 10 ms. One tick off now and then feeds the idle task.
            if yielded.elapsed() < Duration::from_millis(500) {
                Ets::delay_us(100);
            } else {
                FreeRtos::delay_ms(10);
                yielded = Instant::now();
            }
        }
    }

    /// Sends `command`, waits for the ACK and the response, and returns the
    /// response data (without the response code).
    fn command(&mut self, command: &[u8], reply_len: usize, timeout: Option<Duration>) -> Result<Vec<u8>, String> {
        let frame = pn532_frame::encode(command).map_err(|e| format!("encode: {e:?}"))?;
        let start = Instant::now();
        self.write(&frame)?;
        let written = start.elapsed();
        self.wait_ready(Some(Duration::from_millis(100)))?;
        let mut ack = [0; 1 + pn532_frame::ACK.len()];
        self.read(&mut ack)?;
        if ack[1..] != pn532_frame::ACK {
            return Err(format!("bad ACK {ack:02x?}"));
        }
        let acked = start.elapsed();
        if let Err(e) = self.wait_ready(timeout) {
            // Abort, so the next command is not ignored.
            let _ = self.write(&pn532_frame::ACK);
            return Err(e);
        }
        if command.first() == Some(&0x90) && command.get(1) == Some(&ATS[0]) {
            log::info!("nfc: ATS us: written={} acked={} sent={}", written.as_micros(), acked.as_micros(), start.elapsed().as_micros());
        }
        let mut buf = vec![0; READ_BUF];
        let len = (1 + reply_len + pn532_frame::OVERHEAD).min(READ_BUF);
        self.read(&mut buf[..len])?;
        let reply = pn532_frame::decode(&buf[1..len])
            .map_err(|e| format!("decode {:02x}: {e:?}; {len} bytes read: {:02x?}", command[0], trim(&buf[..len])))?;
        match reply.split_first() {
            Some((&code, data)) if code == command[0] + 1 => Ok(data.to_vec()),
            _ => Err(format!("unexpected response {reply:02x?}")),
        }
    }

    /// `[IC, Ver, Rev, Support]`; retried because the first command after a
    /// reset may only wake the chip.
    fn firmware_version(&mut self) -> Result<Vec<u8>, String> {
        let mut last = Err(String::new());
        for _ in 0..3 {
            last = self.command(&[0x02], 8, Some(Duration::from_millis(200)));
            if last.is_ok() {
                break;
            }
        }
        last
    }

    fn init(&mut self) -> Result<Vec<u8>, String> {
        self.reset();
        let version = self.firmware_version()?;
        let short = Some(Duration::from_millis(200));
        // SAMConfiguration: normal mode, 1 s virtual-card timeout, drive IRQ.
        self.command(&[0x14, 0x01, 0x14, 0x01], 2, short)?;
        // SetParameters: automatic ATR_RES, no ISO14443-4 PICC emulation.
        self.command(&[0x12, 0x04], 2, short)?;
        Ok(version)
    }

    /// Reader check from a clean reset, the way `LilyGo`'s `test_pn532` does
    /// it (`SAMConfiguration`, then `InListPassiveTarget`; no `SetParameters`):
    /// lists an ISO14443A card held to the antenna.
    fn card_check(&mut self) -> String {
        let short = Some(Duration::from_millis(500));
        self.reset();
        let ready = self
            .firmware_version()
            .and_then(|_| self.command(&[0x14, 0x01, 0x14, 0x01], 2, short));
        if let Err(e) = ready {
            return format!("setup failed: {e}");
        }
        let found = self.command(&[0x4A, 0x01, 0x00], 64, Some(Duration::from_secs(3)));
        // NbTg, Tg, SENS_RES, SEL_RES: the card's id stays out of the log.
        let found = found.map(|data| data[..data.len().min(5)].to_vec());
        // Err is 0x2D after an over-current switched the field off.
        let general = self.command(&[0x04], 16, short);
        format!("{found:02x?}, GetGeneralStatus: {general:02x?}")
    }

    /// `Diagnose` self antenna test (UM0701-02 §7.2.1) over a range of
    /// thresholds, with the field on. Each entry is
    /// `threshold:result/Andet_Control`: result 0 means an antenna current
    /// inside the thresholds, bit 7 of the register "below the low one", bit 6
    /// "above the high one".
    fn antenna_test(&mut self) -> String {
        let short = Some(Duration::from_millis(500));
        let _ = self.command(&[0x32, 0x01, 0x01], 2, short);
        let mut report = String::new();
        // Low threshold swept with the high one at its maximum, then the high
        // one swept with the low one at its minimum. Bit 0 enables detection.
        let low = (0..4u8).map(|low| (low << 4) | (7 << 1) | 1);
        let high = (0..7u8).map(|high| (high << 1) | 1);
        for threshold in low.chain(high) {
            let result = self.command(&[0x00, 0x07, threshold], 4, short);
            let register = self.command(&[0x06, 0x61, 0x0C], 4, short);
            match (result, register) {
                (Ok(result), Ok(register)) => {
                    let _ = write!(report, " {threshold:02x}:{result:02x?}/{register:02x?}");
                }
                (result, register) => {
                    let _ = write!(report, " {threshold:02x}: {result:02x?} {register:02x?}");
                }
            }
        }
        let _ = self.command(&[0x32, 0x01, 0x00], 2, short);
        report
    }

    /// `TgInitAsTarget`, passive only. Returns on the first frame, the RATS. Waits [`TARGET_WAIT`] for a reader.
    fn target_init(&mut self) -> Result<Vec<u8>, String> {
        let mut command = vec![0x8C, 0x01];
        command.extend_from_slice(&[0x04, 0x00, 0x12, 0x34, 0x56, 0x20]); // SENS_RES, NFCID1t, SEL_RES
        command.extend_from_slice(&[0; 18]); // FeliCa parameters
        command.extend_from_slice(&[0; 10]); // NFCID3t
        command.extend_from_slice(&[0, 0]); // no general or historical bytes
        self.command(&command, 4, Some(TARGET_WAIT))
    }
}

/// Delay ramp: every FIDO response is held for `delay_ms`; a further command
/// from the reader proves the previous one arrived in time.
#[derive(Default)]
struct Ramp {
    delay_ms: u64,
    fails_here: u32,
    last_ok_ms: Option<u64>,
    done: bool,
}

struct Card {
    nfc: Nfc,
    ramp: Ramp,
    start: Instant,
    activations: u32,
    /// ISO-DEP block number of the reader's last I-block, and our last block.
    block_number: u8,
    last_block: Vec<u8>,
    /// Lines held back until the response is on its way.
    lines: Vec<String>,
}

/// One activation: from `TgInitAsTarget` returning until release.
#[derive(Default)]
struct Session {
    /// FIDO command awaiting proof that its response arrived.
    unconfirmed: Option<&'static str>,
    /// Command chaining buffer (CLA bit 0x10).
    chain: Vec<u8>,
    saw_get_info: bool,
    confirmed_after_get_info: bool,
}

impl Card {
    fn new(nfc: Nfc) -> Self {
        Self { nfc, ramp: Ramp::default(), start: Instant::now(), activations: 0, block_number: 0, last_block: Vec::new(), lines: Vec::new() }
    }

    fn note(&mut self, line: &str) {
        self.lines.push(format!("t={}ms {line}", self.start.elapsed().as_millis()));
    }

    fn note_bytes(&mut self, label: &str, bytes: &[u8]) {
        self.note(&format!("{label} len={}", bytes.len()));
        for (i, chunk) in bytes.chunks(32).enumerate() {
            let hex = chunk.iter().fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            });
            self.lines.push(format!("  {:04x} {hex}", i * 32));
        }
    }

    fn flush(&mut self) {
        for line in self.lines.drain(..) {
            log::info!("nfc: {line}");
        }
    }

    fn run(mut self) -> ! {
        log_heap("in the NFC thread");
        let mut version = loop {
            match self.nfc.pn532.init() {
                Ok(version) => break version,
                Err(e) => {
                    log::error!("nfc: init failed: {e} (GPIO15-low probe: {})", self.nfc.unpowered_probe);
                    FreeRtos::delay_ms(2000);
                }
            }
        };

        log::info!("nfc: antenna self test:{}", self.nfc.pn532.antenna_test());
        log::info!("nfc: card check, InListPassiveTarget: {}", self.nfc.pn532.card_check());
        if let Err(e) = self.nfc.pn532.init() {
            log::error!("nfc: re-init failed: {e}");
        }

        loop {
            log::info!(
                "nfc: waiting for a reader; stack headroom={}; PN532 IC=0x{:02x} fw={}.{} support=0x{:02x}; GPIO15-low probe: {}; IRQ at ready low={} high={}; delay={}ms",
                // SAFETY: null means the calling task.
                unsafe { esp_idf_svc::sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) },
                version[0],
                version[1],
                version[2],
                version[3],
                self.nfc.unpowered_probe,
                self.nfc.pn532.irq_low,
                self.nfc.pn532.irq_high,
                self.ramp.delay_ms,
            );
            match self.nfc.pn532.target_init() {
                Ok(activation) => {
                    // Answer first, log afterwards.
                    let got_rats = Instant::now();
                    let answered = if activation.get(1) == Some(&0xE0) {
                        self.transmit(&ATS)
                    } else {
                        Err("first frame is not RATS".into())
                    };
                    self.activations += 1;
                    self.note(&format!("ATS sent {}us after the RATS was read", got_rats.elapsed().as_micros()));
                    self.note_bytes(&format!("ACTIVATED #{} mode+initiator", self.activations), &activation);
                    match answered {
                        Ok(()) => self.session(),
                        Err(e) => self.note(&format!("no session: {e}")),
                    }
                }
                Err(e) if e == NOT_READY => {
                    log::info!("nfc: no reader in {TARGET_WAIT:?}");
                    // Acting as a reader could disturb a phone that has
                    // already found us, so only until the first activation.
                    if self.activations > 0 {
                        continue;
                    }
                    let card = self.nfc.pn532.card_check();
                    log::info!("nfc: card check, InListPassiveTarget: {card}");
                    if let Err(e) = self.nfc.pn532.init() {
                        log::error!("nfc: re-init failed: {e}");
                    }
                }
                Err(e) => {
                    log::error!("nfc: TgInitAsTarget: {e}");
                    loop {
                        FreeRtos::delay_ms(500);
                        match self.nfc.pn532.init() {
                            Ok(v) => {
                                version = v;
                                break;
                            }
                            Err(e) => log::error!("nfc: re-init failed: {e}"),
                        }
                    }
                }
            }
            self.flush();
        }
    }

    fn session(&mut self) {
        let mut session = Session::default();
        let end = loop {
            self.flush();
            let (apdu, received) = match self.receive() {
                Ok(apdu) => apdu,
                Err(e) => break e,
            };
            if let Some(previous) = session.unconfirmed.take() {
                session.confirmed_after_get_info |= session.saw_get_info;
                self.note(&format!("CONFIRMED response to {previous} at delay={}ms", self.ramp.delay_ms));
            }
            self.note_bytes("C-APDU", &apdu);

            let (response, fido) = answer(&mut session, &apdu);
            let delay = if fido.is_some() { self.ramp.delay_ms } else { 0 };
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            let sent = self.send(&response);
            self.note_bytes(
                &format!("R-APDU delay={delay}ms get-data-to-set-data={}ms", received.elapsed().as_millis()),
                &response,
            );
            session.unconfirmed = fido;
            if let Err(e) = sent {
                break e;
            }
        };
        self.note(&format!("session end: {end}; write retries so far {}", self.nfc.pn532.write_retries));
        self.judge(&session);
    }

    /// Updates the ramp once a session is over.
    fn judge(&mut self, session: &Session) {
        if self.ramp.done {
            return;
        }
        let delay = self.ramp.delay_ms;
        if let Some(command) = session.unconfirmed {
            self.ramp.fails_here += 1;
            self.note(&format!("TRIAL delay={delay}ms DROP after {command} (fail {} at this delay)", self.ramp.fails_here));
            if self.ramp.fails_here >= 3 {
                self.ramp.done = true;
                self.ramp.delay_ms = 0;
                self.note(&format!("TIMING RESULT last_ok={:?}ms first_fail={delay}ms", self.ramp.last_ok_ms));
            }
        } else if session.confirmed_after_get_info {
            self.note(&format!("TRIAL delay={delay}ms OK"));
            self.ramp.fails_here = 0;
            self.ramp.last_ok_ms = Some(delay);
            if delay >= DELAY_MAX_MS {
                self.ramp.done = true;
                self.ramp.delay_ms = 0;
                self.note(&format!("TIMING RESULT last_ok={delay}ms first_fail=none"));
            } else {
                self.ramp.delay_ms += DELAY_STEP_MS;
            }
        }
    }

    /// The next command APDU (joining chained I-blocks) and when its last
    /// block arrived.
    fn receive(&mut self) -> Result<(Vec<u8>, Instant), String> {
        let mut apdu = Vec::new();
        loop {
            let data = self
                .nfc
                .pn532
                .command(&[0x88], pn532_frame::MAX_PAYLOAD, Some(Duration::from_secs(8)))?;
            let received = Instant::now();
            let Some((&status, block)) = data.split_first() else {
                return Err("empty TgGetInitiatorCommand".into());
            };
            if status != 0 {
                return Err(format!("TgGetInitiatorCommand status 0x{status:02x}"));
            }
            match block.split_first() {
                // I-block: acknowledge while chaining.
                Some((&pcb, information)) if pcb & 0xE2 == 0x02 => {
                    self.block_number = pcb & 0x01;
                    apdu.extend_from_slice(information);
                    if pcb & 0x10 == 0 {
                        return Ok((apdu, received));
                    }
                    self.transmit_block(vec![0xA2 | self.block_number])?;
                }
                // R-block: the reader wants our last block again.
                Some((&pcb, _)) if pcb & 0xE6 == 0xA2 => {
                    self.note(&format!("R-block 0x{pcb:02x}, repeating"));
                    let block = self.last_block.clone();
                    self.transmit_block(block)?;
                }
                // S(DESELECT)
                Some((0xC2, _)) => {
                    self.transmit_block(vec![0xC2])?;
                    return Err("deselected".into());
                }
                _ => self.note(&format!("ignored block {block:02x?}")),
            }
        }
    }

    /// One unchained I-block; every response here fits one frame.
    fn send(&mut self, response: &[u8]) -> Result<(), String> {
        let mut block = vec![0x02 | self.block_number];
        block.extend_from_slice(response);
        self.transmit_block(block)
    }

    fn transmit_block(&mut self, block: Vec<u8>) -> Result<(), String> {
        let sent = self.transmit(&block);
        self.last_block = block;
        sent
    }

    /// `TgResponseToInitiator`; the PN532 adds the CRC.
    fn transmit(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut command = vec![0x90];
        command.extend_from_slice(bytes);
        let data = self.nfc.pn532.command(&command, 2, Some(Duration::from_secs(2)))?;
        match data.first() {
            Some(0) => Ok(()),
            other => Err(format!("TgResponseToInitiator status {other:02x?}")),
        }
    }
}

/// The data field of a short or extended command APDU.
fn apdu_data(apdu: &[u8]) -> &[u8] {
    match apdu.get(4..) {
        Some([0, high, low, rest @ ..]) if !rest.is_empty() => {
            let len = usize::from(u16::from_be_bytes([*high, *low]));
            &rest[..len.min(rest.len())]
        }
        Some([len, rest @ ..]) => &rest[..usize::from(*len).min(rest.len())],
        _ => &[],
    }
}

fn status(data: &[u8], sw: u16) -> Vec<u8> {
    let mut response = data.to_vec();
    response.extend_from_slice(&sw.to_be_bytes());
    response
}

/// The response APDU, plus the command's name if the response is a FIDO one.
fn answer(session: &mut Session, apdu: &[u8]) -> (Vec<u8>, Option<&'static str>) {
    let &[cla, ins, p1, ..] = apdu else {
        return (status(&[], 0x6700), None);
    };
    match (cla & !0x10, ins) {
        (0x00, 0xA4) if p1 == 0x04 && apdu_data(apdu) == FIDO_AID => (status(b"FIDO_2_0", 0x9000), Some("SELECT")),
        (0x00, 0xA4) => (status(&[], 0x6A82), None),
        (0x80, 0x10) => {
            session.chain.extend_from_slice(apdu_data(apdu));
            if cla & 0x10 != 0 {
                return (status(&[], 0x9000), None);
            }
            let message = std::mem::take(&mut session.chain);
            match message.first() {
                Some(0x04) => {
                    session.saw_get_info = true;
                    (status(GET_INFO, 0x9000), Some("getInfo"))
                }
                // makeCredential / getAssertion: CTAP2_ERR_OPERATION_DENIED, the
                // two-tap "not approved" candidate.
                Some(0x01 | 0x02) => (status(&[0x27], 0x9000), None),
                _ => (status(&[0x01], 0x9000), None),
            }
        }
        _ => (status(&[], 0x6D00), None),
    }
}
