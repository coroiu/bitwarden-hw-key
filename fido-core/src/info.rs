//! `authenticatorGetInfo`.
//!
//! D2: a CTAP 2.0 profile with built-in user verification (the on-device PIN)
//! and no `clientPin`. `options.uv` reports whether a PIN is currently set.

use ciborium::Value;

use crate::cbor::{self, EncodeError, Map};

/// Identifies this authenticator model. Fixed forever: relying parties may
/// store it with each credential. (`4fba3e7d-23ee-477f-b63e-3ebdd4bf1128`)
pub const AAGUID: [u8; 16] = [
    0x4f, 0xba, 0x3e, 0x7d, 0x23, 0xee, 0x47, 0x7f, 0xb6, 0x3e, 0x3e, 0xbd, 0xd4, 0xbf, 0x11, 0x28,
];

/// Largest CTAP message accepted on either transport.
pub const MAX_MSG_SIZE: u16 = 1200;

/// COSE algorithm identifier for ES256, the only one supported.
pub const COSE_ALG_ES256: i32 = -7;

/// The canonical CBOR body of the `getInfo` response (without status byte).
///
/// # Errors
///
/// Returns an [`EncodeError`] if serialization fails.
pub fn get_info(pin_set: bool) -> Result<Vec<u8>, EncodeError> {
    let options = Map::new()
        .entry("rk", true)
        .entry("up", true)
        .entry("uv", pin_set)
        .entry("plat", false);
    let es256 = Map::new()
        .entry("alg", COSE_ALG_ES256)
        .entry("type", "public-key");

    cbor::encode(
        Map::new()
            .entry(0x01, Value::Array(vec!["FIDO_2_0".into()]))
            .entry(0x03, Value::Bytes(AAGUID.to_vec()))
            .entry(0x04, options)
            .entry(0x05, MAX_MSG_SIZE)
            .entry(0x09, Value::Array(vec!["usb".into(), "nfc".into()]))
            .entry(0x0A, Value::Array(vec![es256.into()])),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-assembled from the CBOR specification, not from the encoder.
    fn expected(uv: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\xA6");
        bytes.extend_from_slice(b"\x01\x81\x68FIDO_2_0");
        bytes.extend_from_slice(b"\x03\x50");
        bytes.extend_from_slice(&AAGUID);
        bytes.extend_from_slice(b"\x04\xA4\x62rk\xF5\x62up\xF5\x62uv");
        bytes.push(uv);
        bytes.extend_from_slice(b"\x64plat\xF4");
        bytes.extend_from_slice(b"\x05\x19\x04\xB0");
        bytes.extend_from_slice(b"\x09\x82\x63usb\x63nfc");
        bytes.extend_from_slice(b"\x0A\x81\xA2\x63alg\x26\x64type\x6Apublic-key");
        bytes
    }

    #[test]
    fn get_info_is_byte_exact_with_pin_set() {
        assert_eq!(get_info(true).unwrap(), expected(0xF5));
    }

    #[test]
    fn get_info_reports_uv_false_without_pin() {
        assert_eq!(get_info(false).unwrap(), expected(0xF4));
    }
}
