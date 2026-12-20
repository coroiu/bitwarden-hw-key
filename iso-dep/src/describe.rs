//! One log line per APDU exchange of the FIDO binding, built only from
//! headers, lengths and status codes: request and response bodies carry user
//! names, credential IDs and signatures and never appear.

use std::fmt::Write as _;

const INS_SELECT: u8 = 0xA4;
const INS_CTAP_MSG: u8 = 0x10;
const INS_CTAP_GET_RESPONSE: u8 = 0x11;
const CLA_CHAIN: u8 = 0x10;

/// Remembers command chaining, so that only the first part of a chain is read
/// for its CTAP command byte.
#[derive(Debug, Default)]
pub struct Describer {
    chaining: bool,
}

impl Describer {
    #[must_use]
    pub fn exchange(&mut self, command: &[u8], response: &[u8]) -> String {
        let (data, sw) = response.split_at(response.len().saturating_sub(2));
        let mut line = String::new();
        let mut ctap = false;
        if let [class, instruction, p1, p2, body @ ..] = command {
            let _ = write!(
                line,
                "C-APDU {class:02x} {instruction:02x} {p1:02x} {p2:02x} len={}",
                command.len()
            );
            match *instruction {
                INS_SELECT => line.push_str(" SELECT"),
                INS_CTAP_MSG => {
                    ctap = true;
                    line.push_str(" NFCCTAP_MSG");
                    // body is Lc then data; an extended Lc is 00 and two
                    // bytes.
                    let data = match body {
                        [0, _, _, data @ ..] | [_, data @ ..] => data,
                        [] => body,
                    };
                    if let (false, Some(command)) = (self.chaining, data.first()) {
                        let _ = write!(line, " ctap=0x{command:02x}");
                    }
                }
                INS_CTAP_GET_RESPONSE => {
                    ctap = true;
                    line.push_str(" NFCCTAP_GETRESPONSE");
                }
                _ => {}
            }
            self.chaining = *instruction == INS_CTAP_MSG && class & CLA_CHAIN != 0;
        } else {
            let _ = write!(line, "C-APDU short len={}", command.len());
            self.chaining = false;
        }
        let _ = write!(line, " -> R-APDU len={}", response.len());
        if let (true, Some(status)) = (ctap, data.first()) {
            let _ = write!(line, " status=0x{status:02x}");
        }
        line.push_str(" sw=");
        for byte in sw {
            let _ = write!(line, "{byte:02x}");
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_info() {
        let line =
            Describer::default().exchange(&[0x80, 0x10, 0, 0, 1, 0x04, 0], &[0, 0xA6, 0x90, 0]);
        assert_eq!(
            line,
            "C-APDU 80 10 00 00 len=7 NFCCTAP_MSG ctap=0x04 -> R-APDU len=4 status=0x00 sw=9000"
        );
    }

    #[test]
    fn names_an_extended_get_info() {
        let line =
            Describer::default().exchange(&[0x80, 0x10, 0, 0, 0, 0, 1, 0x04, 0, 0], &[0x90, 0]);
        assert!(line.contains("len=10 NFCCTAP_MSG ctap=0x04 "), "{line}");
    }

    #[test]
    fn never_prints_body_bytes() {
        let mut describer = Describer::default();
        let first = describer.exchange(&[0x90, 0x10, 0, 0, 3, 0x01, 0xAB, 0xCD], &[0x90, 0]);
        assert!(first.contains("ctap=0x01"));
        // The rest of the chain starts with a payload byte.
        let rest = describer.exchange(&[0x80, 0x10, 0, 0, 2, 0xEE, 0xEF], &[0x27, 0x90, 0]);
        assert!(!rest.contains("ctap=") && !rest.contains("ee"), "{rest}");
        let fetched = describer.exchange(&[0x00, 0xC0, 0, 0, 0], &[0xAB, 0xCD, 0x90, 0]);
        assert!(
            !fetched.contains("ab") && !fetched.contains("status="),
            "{fetched}"
        );
    }
}
