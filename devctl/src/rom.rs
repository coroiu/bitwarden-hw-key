//! The two register commands of the ESP32-S3 ROM serial loader that `espflash`
//! has no command line for, enough to clear the force-download bit.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// `RTC_CNTL_OPTION1_REG`; bit 0 is `RTC_CNTL_FORCE_DOWNLOAD_BOOT`.
const OPTION1_REG: u32 = 0x6000_812C;

const SYNC: u8 = 0x08;
const WRITE_REG: u8 = 0x09;
const READ_REG: u8 = 0x0A;

const SLIP_END: u8 = 0xC0;
const SLIP_ESC: u8 = 0xDB;
const SLIP_ESC_END: u8 = 0xDC;
const SLIP_ESC_ESC: u8 = 0xDD;

const REPLY_TIMEOUT: Duration = Duration::from_millis(500);
const SYNC_ATTEMPTS: u32 = 10;

/// Clears the register and returns what it held before, or `None` if no
/// loader answers the sync.
pub fn clear_download_bit(port: &mut (impl Read + Write)) -> Result<Option<u32>, String> {
    if !sync(port) {
        return Ok(None);
    }
    let was = read_reg(port, OPTION1_REG)?;
    write_reg(port, OPTION1_REG, 0)?;
    match read_reg(port, OPTION1_REG)? & 1 {
        0 => Ok(Some(was)),
        _ => Err("the force-download bit is still set".to_string()),
    }
}

fn sync(port: &mut (impl Read + Write)) -> bool {
    let mut data = vec![0x07, 0x07, 0x12, 0x20];
    data.extend([0x55; 32]);
    (0..SYNC_ATTEMPTS).any(|_| command(port, SYNC, &data).is_ok())
}

fn read_reg(port: &mut (impl Read + Write), address: u32) -> Result<u32, String> {
    command(port, READ_REG, &address.to_le_bytes())
}

fn write_reg(port: &mut (impl Read + Write), address: u32, value: u32) -> Result<(), String> {
    // Address, value, mask, delay in microseconds.
    let data: Vec<u8> = [address, value, u32::MAX, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    command(port, WRITE_REG, &data).map(drop)
}

/// Sends one command and returns the reply's value field.
fn command(port: &mut (impl Read + Write), op: u8, data: &[u8]) -> Result<u32, String> {
    let length = u16::try_from(data.len()).map_err(|_| "command too long".to_string())?;
    let mut packet = vec![0x00, op];
    packet.extend(length.to_le_bytes());
    packet.extend(0u32.to_le_bytes()); // checksum, unused by these commands
    packet.extend(data);
    port.write_all(&slip_encode(&packet))
        .map_err(|e| format!("cannot write: {e}"))?;

    let deadline = Instant::now() + REPLY_TIMEOUT;
    let mut packet = Vec::new();
    let mut escaped = false;
    let mut byte = [0u8];
    while Instant::now() < deadline {
        match port.read(&mut byte) {
            Ok(1) => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(format!("cannot read: {e}")),
        }
        match byte[0] {
            SLIP_END => {
                // Replies to earlier SYNCs may still be queued: skip anything
                // that is not the reply to this command.
                if packet.len() >= 10 && packet[0] == 0x01 && packet[1] == op {
                    if packet[8] != 0 {
                        return Err(format!("command {op:#04x} failed with status {}", packet[9]));
                    }
                    return Ok(u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]));
                }
                packet.clear();
            }
            SLIP_ESC => escaped = true,
            b if escaped => {
                escaped = false;
                packet.push(if b == SLIP_ESC_END { SLIP_END } else { SLIP_ESC });
            }
            b => packet.push(b),
        }
    }
    Err(format!("no reply to command {op:#04x}"))
}

fn slip_encode(packet: &[u8]) -> Vec<u8> {
    let mut out = vec![SLIP_END];
    for &byte in packet {
        match byte {
            SLIP_END => out.extend([SLIP_ESC, SLIP_ESC_END]),
            SLIP_ESC => out.extend([SLIP_ESC, SLIP_ESC_ESC]),
            other => out.push(other),
        }
    }
    out.push(SLIP_END);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A loader with one register.
    struct Rom {
        register: u32,
        replies: VecDeque<u8>,
        stuck: bool,
    }

    impl Write for Rom {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            // None of the bytes these tests send need SLIP escapes.
            let packet = &bytes[1..bytes.len() - 1];
            let op = packet[1];
            if op == WRITE_REG && !self.stuck {
                self.register = u32::from_le_bytes(packet[12..16].try_into().unwrap());
            }
            let value = if op == READ_REG { self.register } else { 0 };
            let mut reply = vec![0x01, op, 4, 0];
            reply.extend(value.to_le_bytes());
            reply.extend([0, 0, 0, 0]);
            // Boot noise, then the reply.
            self.replies.extend(b"waiting for download\r\n");
            self.replies.extend(slip_encode(&reply));
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for Rom {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.replies.pop_front() {
                Some(byte) => {
                    buf[0] = byte;
                    Ok(1)
                }
                None => Err(std::io::ErrorKind::TimedOut.into()),
            }
        }
    }

    fn rom(stuck: bool) -> Rom {
        Rom {
            register: 1,
            replies: VecDeque::new(),
            stuck,
        }
    }

    #[test]
    fn the_bit_is_cleared_and_the_old_value_returned() {
        let mut rom = rom(false);
        assert_eq!(clear_download_bit(&mut rom), Ok(Some(1)));
        assert_eq!(rom.register, 0);
    }

    /// A port nothing answers on.
    struct Silent;

    impl Write for Silent {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for Silent {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            std::thread::sleep(Duration::from_millis(100));
            Err(std::io::ErrorKind::TimedOut.into())
        }
    }

    #[test]
    fn no_loader_is_not_an_error() {
        assert_eq!(clear_download_bit(&mut Silent), Ok(None));
    }

    #[test]
    fn a_bit_that_stays_set_is_an_error() {
        assert!(clear_download_bit(&mut rom(true)).is_err());
    }

    #[test]
    fn slip_escapes_the_delimiter_and_the_escape() {
        assert_eq!(slip_encode(&[0xC0, 0xDB]), [0xC0, 0xDB, 0xDC, 0xDB, 0xDD, 0xC0]);
    }
}
