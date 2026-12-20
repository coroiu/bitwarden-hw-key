//! PN532 on I2C0, used as an NFC target: reset, commands and IRQ-driven waits.
//! ISO-DEP is not the PN532's job here (see the `iso-dep` crate), so it hands
//! over raw ISO14443-4 blocks.
//!
//! Frames carry card data, so no error or log line includes their bytes.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use esp_idf_hal::delay::{Ets, FreeRtos, TickType};
use esp_idf_hal::gpio::{AnyIOPin, AnyOutputPin, Input, InterruptType, Output, PinDriver, Pull};
use esp_idf_hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_hal::task::notification::Notification;
use esp_idf_hal::task::wait_notification;
use esp_idf_hal::units::Hertz;
use esp_idf_svc::sys::EspError;

use super::board_config::NfcPeripherals;

/// The I2C0 bus, which the BQ27220 and BQ25896 share.
pub type SharedBus = Arc<Mutex<I2cDriver<'static>>>;

const ADDRESS: u8 = 0x24;
const I2C_TIMEOUT_MS: u64 = 100;
const READY: u8 = 0x01;

/// `WriteRegister` for `CIU_Mode` (0x6301): the value the PN532 itself uses
/// (0x3B) plus `ModeDetOff` (bit 2).
const MODE_DETECTOR_OFF: [u8; 4] = [0x08, 0x63, 0x01, 0x3F];

/// Longest response read: an extended frame plus the ready byte.
const READ_BUF: usize = 1 + pn532_frame::MAX_PAYLOAD + pn532_frame::OVERHEAD;

/// How often a long wait looks up: for the cancel condition, and in case an
/// IRQ edge was not seen.
const WAIT_SLICE: Duration = Duration::from_millis(500);

/// For commands the PN532 answers by itself.
const LOCAL: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub enum Error {
    /// No response in time; the command was aborted.
    Timeout,
    /// The caller's condition ended the wait; the command was aborted.
    Cancelled,
    Bus(EspError),
    /// The PN532 answered something unexpected.
    Protocol(&'static str),
    Frame(pn532_frame::FrameError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Bus(e) => write!(f, "I2C: {e}"),
            Self::Protocol(what) => f.write_str(what),
            Self::Frame(e) => write!(f, "frame: {e:?}"),
        }
    }
}

pub struct Pn532 {
    bus: SharedBus,
    reset: PinDriver<'static, AnyOutputPin, Output>,
    irq: PinDriver<'static, AnyIOPin, Input>,
    /// The IRQ interrupt notifies the thread that called [`Self::listen`].
    listening: bool,
    /// Responses found ready while IRQ was high: should stay near zero.
    pub missed_irq: u32,
}

impl Pn532 {
    /// # Errors
    ///
    /// `EspError` if the bus or a pin cannot be configured.
    pub fn new(p: NfcPeripherals) -> Result<Self, EspError> {
        let config = I2cConfig::new()
            .baudrate(Hertz(400_000))
            .sda_enable_pullup(true)
            .scl_enable_pullup(true);
        let bus = I2cDriver::new(p.i2c, p.sda, p.scl, &config)?;
        let mut irq = PinDriver::input(AnyIOPin::from(p.irq))?;
        irq.set_pull(Pull::Up)?;
        // Level, so that enabling it after IRQ already fell still fires.
        irq.set_interrupt_type(InterruptType::LowLevel)?;
        Ok(Self {
            bus: Arc::new(Mutex::new(bus)),
            reset: PinDriver::output(AnyOutputPin::from(p.reset))?,
            irq,
            listening: false,
            missed_irq: 0,
        })
    }

    /// Routes the IRQ pin to the calling thread, the only one that may use
    /// this driver afterwards.
    ///
    /// # Errors
    ///
    /// `EspError` if the interrupt cannot be installed.
    pub fn listen(&mut self) -> Result<(), EspError> {
        let notification = Notification::new();
        let notifier = notification.notifier();
        // SAFETY: the ISR only notifies a task, which is ISR-safe: no
        // allocation, locking or libc. The notified task is the one owning
        // this driver, and it never exits, so the task handle stays valid.
        unsafe {
            self.irq.subscribe(move || {
                notifier.notify_and_yield(NonZeroU32::MIN);
            })?;
        }
        self.listening = true;
        Ok(())
    }

    /// Holds the PN532 in reset, which also turns its RF off.
    pub fn power_down(&mut self) {
        let _ = self.reset.set_low();
    }

    /// Hard reset and configuration. Returns `[IC, Ver, Rev, Support]`.
    ///
    /// # Errors
    ///
    /// [`Error`] if the PN532 does not answer.
    pub fn init(&mut self) -> Result<Vec<u8>, Error> {
        let _ = self.reset.set_low();
        FreeRtos::delay_ms(100);
        let _ = self.reset.set_high();
        FreeRtos::delay_ms(100);
        // The first command after a reset may only wake the chip.
        let mut version = self.command(&[0x02], 8, Some(LOCAL), &|| true);
        for _ in 0..2 {
            if version.is_ok() {
                break;
            }
            version = self.command(&[0x02], 8, Some(LOCAL), &|| true);
        }
        let version = version?;
        self.configure()?;
        Ok(version)
    }

    /// `SAMConfiguration` (normal mode, drive IRQ) and `SetParameters`
    /// (automatic `ATR_RES`, no ISO14443-4 PICC emulation).
    ///
    /// # Errors
    ///
    /// [`Error`] if the PN532 does not answer.
    pub fn configure(&mut self) -> Result<(), Error> {
        self.command(&[0x14, 0x01, 0x14, 0x01], 2, Some(LOCAL), &|| true)?;
        self.command(&[0x12, 0x04], 2, Some(LOCAL), &|| true)?;
        Ok(())
    }

    /// `TgInitAsTarget`, passive only: waits, as long as `keep_waiting`
    /// holds, for a reader's first frame. Returns the mode byte followed by
    /// that frame.
    ///
    /// The short read covers a RATS, which must be answered within about
    /// 5 ms; a longer first frame fails to decode.
    ///
    /// The PN532 also answers `FeliCa` polls as a target, which no
    /// `TgInitAsTarget` parameter switches off, and a phone that once found
    /// it that way keeps polling it instead of activating the ISO14443-4
    /// card. With the CIU's mode detector off the receiver stays at 106 kbit/s
    /// type A and hears no `FeliCa` poll. Written each time, as the PN532
    /// restores the register.
    ///
    /// # Errors
    ///
    /// [`Error`].
    pub fn target_init(&mut self, keep_waiting: &dyn Fn() -> bool) -> Result<Vec<u8>, Error> {
        self.command(&MODE_DETECTOR_OFF, 0, Some(LOCAL), &|| true)?;
        let mut command = vec![0x8C, 0x01];
        command.extend_from_slice(&[0x04, 0x00, 0x12, 0x34, 0x56, 0x20]); // SENS_RES, NFCID1t, SEL_RES
        command.extend_from_slice(&[0; 18]); // FeliCa parameters
        command.extend_from_slice(&[0; 10]); // NFCID3t
        command.extend_from_slice(&[0, 0]); // no general or historical bytes
        self.command(&command, 4, None, keep_waiting)
    }

    /// `TgGetInitiatorCommand`: a status byte, then the reader's next block.
    ///
    /// # Errors
    ///
    /// [`Error`].
    pub fn receive(&mut self, timeout: Duration) -> Result<Vec<u8>, Error> {
        // Room for a block of the 64 bytes the ATS allows, with margin;
        // reading a whole extended frame would cost about 6 ms.
        self.command(&[0x88], 96, Some(timeout), &|| true)
    }

    /// `TgResponseToInitiator`; the PN532 adds the CRC. Returns its status
    /// byte, zero on success.
    ///
    /// # Errors
    ///
    /// [`Error`].
    pub fn send(&mut self, block: &[u8]) -> Result<u8, Error> {
        let mut command = Vec::with_capacity(1 + block.len());
        command.push(0x90);
        command.extend_from_slice(block);
        let data = self.command(&command, 2, Some(Duration::from_secs(2)), &|| true)?;
        data.first()
            .copied()
            .ok_or(Error::Protocol("empty response"))
    }

    /// Retried: the PN532 NAKs its address for a moment after some responses.
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut attempt = 0;
        loop {
            let result = self
                .bus
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write(ADDRESS, bytes, TickType::new_millis(I2C_TIMEOUT_MS).ticks());
            match result {
                Ok(()) => return Ok(()),
                Err(e) if attempt >= 20 => return Err(Error::Bus(e)),
                Err(_) => {
                    attempt += 1;
                    Ets::delay_ms(1);
                }
            }
        }
    }

    fn read(&self, buf: &mut [u8]) -> Result<(), Error> {
        self.bus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read(ADDRESS, buf, TickType::new_millis(I2C_TIMEOUT_MS).ticks())
            .map_err(Error::Bus)
    }

    /// Sleeps until IRQ falls, then confirms with the ready byte.
    fn wait_ready(
        &mut self,
        timeout: Option<Duration>,
        keep_waiting: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let start = Instant::now();
        let mut low_but_not_ready = 0_u32;
        loop {
            if !self.irq.is_low() {
                let left = timeout.map_or(WAIT_SLICE, |limit| {
                    limit.saturating_sub(start.elapsed()).min(WAIT_SLICE)
                });
                let ticks = TickType::new_millis(u64::try_from(left.as_millis()).unwrap_or(0))
                    .ticks()
                    .max(1);
                if self.listening {
                    self.irq.enable_interrupt().map_err(Error::Bus)?;
                    wait_notification(ticks);
                    self.irq.disable_interrupt().map_err(Error::Bus)?;
                }
            }
            let irq_low = self.irq.is_low();
            let mut status = [0];
            // The PN532 may NAK while it is busy.
            if self.read(&mut status).is_ok() && status[0] == READY {
                if !irq_low {
                    self.missed_irq += 1;
                }
                return Ok(());
            }
            if !keep_waiting() {
                return Err(Error::Cancelled);
            }
            if timeout.is_some_and(|limit| start.elapsed() >= limit) {
                return Err(Error::Timeout);
            }
            // Never spin, should IRQ stay low with nothing to read.
            if irq_low || !self.listening {
                low_but_not_ready += 1;
                if low_but_not_ready < 50 {
                    Ets::delay_us(100);
                } else {
                    FreeRtos::delay_ms(10);
                }
            }
        }
    }

    /// Sends `command`, waits for the ACK and the response, and returns the
    /// response data (without the response code). `reply_len` bounds how much
    /// of the response is read.
    fn command(
        &mut self,
        command: &[u8],
        reply_len: usize,
        timeout: Option<Duration>,
        keep_waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, Error> {
        let frame = pn532_frame::encode(command).map_err(Error::Frame)?;
        self.write(&frame)?;
        self.wait_ready(Some(Duration::from_millis(100)), &|| true)?;
        let mut ack = [0; 1 + pn532_frame::ACK.len()];
        self.read(&mut ack)?;
        if ack[1..] != pn532_frame::ACK {
            return Err(Error::Protocol("bad ACK"));
        }
        if let Err(e) = self.wait_ready(timeout, keep_waiting) {
            // Abort, so the next command is not ignored.
            let _ = self.write(&pn532_frame::ACK);
            return Err(e);
        }
        let mut buf = [0; READ_BUF];
        let len = (1 + reply_len + pn532_frame::OVERHEAD).min(READ_BUF);
        self.read(&mut buf[..len])?;
        let reply = pn532_frame::decode(&buf[1..len]).map_err(Error::Frame)?;
        match reply.split_first() {
            Some((&code, data)) if code == command[0] + 1 => Ok(data.to_vec()),
            _ => Err(Error::Protocol("unexpected response code")),
        }
    }
}
