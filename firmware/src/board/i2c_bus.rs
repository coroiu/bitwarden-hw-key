//! I2C0 (SDA 8, SCL 18), shared by the PN532 (0x24), the BQ27220 fuel gauge
//! (0x55) and the BQ25896 charger (0x6B).
//!
//! The NFC thread has priority: it locks the bus per transaction and never
//! more, and the battery thread stays off the bus for a whole NFC session
//! (see [`NfcSession`]) and while NFC mode waits for a tap.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use esp_idf_hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_hal::units::Hertz;
use esp_idf_svc::sys::EspError;

use super::board_config::I2cPeripherals;

pub type SharedBus = Arc<Mutex<I2cDriver<'static>>>;

static NFC_SESSION: AtomicBool = AtomicBool::new(false);

/// Held by the NFC thread while a reader is being served.
#[cfg(feature = "nfc")]
pub struct NfcSession(());

#[cfg(feature = "nfc")]
impl NfcSession {
    pub fn begin() -> Self {
        NFC_SESSION.store(true, Ordering::Release);
        Self(())
    }
}

#[cfg(feature = "nfc")]
impl Drop for NfcSession {
    fn drop(&mut self) {
        NFC_SESSION.store(false, Ordering::Release);
    }
}

pub fn nfc_session_active() -> bool {
    NFC_SESSION.load(Ordering::Acquire)
}

/// # Errors
///
/// `EspError` if the bus cannot be configured.
pub fn open(p: I2cPeripherals) -> Result<SharedBus, EspError> {
    let config = I2cConfig::new()
        .baudrate(Hertz(400_000))
        .sda_enable_pullup(true)
        .scl_enable_pullup(true);
    Ok(Arc::new(Mutex::new(I2cDriver::new(p.i2c, p.sda, p.scl, &config)?)))
}
