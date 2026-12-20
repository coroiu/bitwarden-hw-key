//! A boot whose NVS partition cannot be opened: shows
//! [`bhk_core::storage_recovery`] and does what the user chose. Nothing here or
//! before it writes to flash unless the user confirmed the erase.

use std::time::Duration;

use bhk_core::platform::{DisplaySurface, InputSource};
use bhk_core::storage_recovery::{run_storage_recovery, RecoveryChoice};
use esp_idf_svc::sys::{self, esp, EspError};

use super::{DISPLAY_HEIGHT, DISPLAY_WIDTH};

const FRAME_BUDGET: Duration = Duration::from_millis(30);

/// Ends in a restart.
pub fn run<D, I>(mut display: D, mut input: I, error: EspError) -> !
where
    D: DisplaySurface,
    D::Error: core::fmt::Debug,
    I: InputSource,
{
    log::error!("nvs: cannot open the default partition: {error}; nothing erased, waiting for the user");
    let name = error.to_string();
    // The error's name, without the trailing numeric code.
    let name = name.split_once(' ').map_or(name.as_str(), |(name, _)| name);
    let size = (u32::from(DISPLAY_WIDTH), u32::from(DISPLAY_HEIGHT));
    if run_storage_recovery(&mut display, &mut input, name, size, FRAME_BUDGET) == RecoveryChoice::Erase {
        log::warn!("nvs: erasing the default partition at the user's request");
        // SAFETY: the partition is not initialized and nothing holds a handle.
        if let Err(e) = esp!(unsafe { sys::nvs_flash_erase() }) {
            log::error!("nvs: erase failed: {e}");
        }
    }
    // SAFETY: no preconditions; does not return.
    unsafe { sys::esp_restart() }
}
