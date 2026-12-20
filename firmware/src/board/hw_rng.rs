//! The ESP32-S3 hardware RNG behind `rand_core`, for the security key.
//!
//! `esp_fill_random` is a true random source only while the radio runs (or
//! the bootloader's entropy source is on). BLE is up whenever a FIDO
//! transport is: the one boot without BLE, after a crash loop, starts neither
//! USB FIDO nor NFC, so no key is ever generated from it.

use rand_core::{CryptoRng, RngCore};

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
