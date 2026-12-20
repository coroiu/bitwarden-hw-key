//! Frame codec for the PN532 host interface (UM0701-02 §6.2.1): normal and
//! extended information frames and the ACK frame, and the reading of the
//! status byte of a target-mode receive.

/// The ACK frame, in both directions. Sent by the host it aborts the command
/// the PN532 is working on.
pub const ACK: [u8; 6] = [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00];

/// Largest `TFI + data` length of an extended frame the PN532 accepts.
pub const MAX_PAYLOAD: usize = 265;

/// Bytes a frame adds around its payload, extended form.
pub const OVERHEAD: usize = 10;

const HOST_TO_PN532: u8 = 0xD4;
const PN532_TO_HOST: u8 = 0xD5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// No start code, or the buffer ends before the frame does.
    Truncated,
    /// Length or data checksum mismatch.
    Checksum,
    /// The PN532's application-level error frame.
    Application,
    /// Not a PN532-to-host frame.
    Direction,
    /// Command and data do not fit in one frame.
    TooLong,
}

/// Builds the frame for `command` (command code followed by its parameters).
///
/// # Errors
///
/// [`FrameError::TooLong`] if it exceeds [`MAX_PAYLOAD`].
pub fn encode(command: &[u8]) -> Result<Vec<u8>, FrameError> {
    let len = command.len() + 1;
    if len > MAX_PAYLOAD {
        return Err(FrameError::TooLong);
    }
    let mut frame = Vec::with_capacity(len + OVERHEAD);
    frame.extend_from_slice(&[0x00, 0x00, 0xFF]);
    let [high, low] = u16::try_from(len).map_err(|_| FrameError::TooLong)?.to_be_bytes();
    if high == 0 {
        frame.extend_from_slice(&[low, low.wrapping_neg()]);
    } else {
        let checksum = high.wrapping_add(low).wrapping_neg();
        frame.extend_from_slice(&[0xFF, 0xFF, high, low, checksum]);
    }
    frame.push(HOST_TO_PN532);
    frame.extend_from_slice(command);
    frame.push(sum(command).wrapping_add(HOST_TO_PN532).wrapping_neg());
    frame.push(0x00);
    Ok(frame)
}

/// Parses a response frame at the start of `buf` (trailing bytes are ignored)
/// and returns the response code followed by its data.
///
/// # Errors
///
/// See [`FrameError`].
pub fn decode(buf: &[u8]) -> Result<&[u8], FrameError> {
    let rest = buf.strip_prefix(&[0x00, 0x00, 0xFF]).ok_or(FrameError::Truncated)?;
    let (len, body) = match rest {
        [0xFF, 0xFF, high, low, checksum, body @ ..] => {
            if high.wrapping_add(*low).wrapping_add(*checksum) != 0 {
                return Err(FrameError::Checksum);
            }
            (usize::from(u16::from_be_bytes([*high, *low])), body)
        }
        [len, checksum, body @ ..] => {
            if len.wrapping_add(*checksum) != 0 {
                return Err(FrameError::Checksum);
            }
            (usize::from(*len), body)
        }
        _ => return Err(FrameError::Truncated),
    };
    // `len` covers TFI and data; the data checksum follows.
    let checked = body.get(..=len).ok_or(FrameError::Truncated)?;
    if len == 0 || sum(checked) != 0 {
        return Err(FrameError::Checksum);
    }
    match checked[0] {
        PN532_TO_HOST if len >= 2 => Ok(&checked[1..len]),
        0x7F => Err(FrameError::Application),
        _ => Err(FrameError::Direction),
    }
}

/// RF errors in a row after which the activation is given up, so that a PN532
/// which only ever reports them cannot keep the caller spinning.
const MAX_CORRUPTED: u8 = 8;

/// What the status byte of `TgGetInitiatorCommand` means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// The frame arrived.
    Frame,
    /// It arrived damaged and is to be dropped. The activation stands: the
    /// reader asks again with `R(NAK)`.
    Corrupted,
    /// The activation is over.
    Released,
}

/// Reads the status bytes of one activation.
#[derive(Debug, Default)]
pub struct TargetStatus {
    corrupted: u8,
}

impl TargetStatus {
    pub fn read(&mut self, status: u8) -> Received {
        match status {
            0x00 => {
                self.corrupted = 0;
                Received::Frame
            }
            // CRC, parity and framing errors (UM0701-02 §7.1).
            0x02 | 0x03 | 0x05 if self.corrupted < MAX_CORRUPTED => {
                self.corrupted += 1;
                Received::Corrupted
            }
            _ => Received::Released,
        }
    }
}

fn sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |acc, byte| acc.wrapping_add(*byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_get_firmware_version() {
        // UM0701-02 example frame.
        assert_eq!(encode(&[0x02]).unwrap(), [0x00, 0x00, 0xFF, 0x02, 0xFE, 0xD4, 0x02, 0x2A, 0x00]);
    }

    #[test]
    fn decodes_firmware_version_and_ignores_trailing_bytes() {
        let buf = [0x00, 0x00, 0xFF, 0x06, 0xFA, 0xD5, 0x03, 0x32, 0x01, 0x06, 0x07, 0xE8, 0x00, 0xAA];
        assert_eq!(decode(&buf).unwrap(), [0x03, 0x32, 0x01, 0x06, 0x07]);
    }

    #[test]
    fn extended_frames_round_trip() {
        let mut command = vec![0x8E];
        command.extend((0u16..261).map(|i| i.to_le_bytes()[0]));
        let mut frame = encode(&command).unwrap();
        assert_eq!(&frame[..8], [0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x01, 0x07, 0xF8]);
        // Turn it into a response: flip the TFI and fix the data checksum.
        frame[8] = 0xD5;
        let dcs = frame.len() - 2;
        frame[dcs] = frame[dcs].wrapping_sub(1);
        assert_eq!(decode(&frame).unwrap(), command);
    }

    #[test]
    fn rf_errors_keep_the_activation() {
        let mut status = TargetStatus::default();
        assert_eq!(status.read(0x00), Received::Frame);
        for code in [0x02, 0x03, 0x05] {
            assert_eq!(status.read(code), Received::Corrupted);
        }
        // Timeout, released by the initiator, wrong context.
        for code in [0x01, 0x29, 0x25] {
            assert_eq!(status.read(code), Received::Released);
        }
    }

    #[test]
    fn gives_up_on_rf_errors_without_end() {
        let mut status = TargetStatus::default();
        for _ in 0..MAX_CORRUPTED {
            assert_eq!(status.read(0x02), Received::Corrupted);
        }
        assert_eq!(status.read(0x02), Received::Released);
        // A good frame starts the count again.
        assert_eq!(status.read(0x00), Received::Frame);
        assert_eq!(status.read(0x02), Received::Corrupted);
    }

    #[test]
    fn rejects_bad_frames() {
        assert_eq!(decode(&[0x00, 0x00, 0xFF, 0x01, 0xFF, 0x7F, 0x81, 0x00]), Err(FrameError::Application));
        assert_eq!(decode(&[0x00, 0x00, 0xFF, 0x02, 0xFE, 0xD5, 0x03, 0x00, 0x00]), Err(FrameError::Checksum));
        assert_eq!(decode(&[0x00, 0x00, 0xFF, 0x06, 0xFA, 0xD5]), Err(FrameError::Truncated));
        assert_eq!(decode(&ACK), Err(FrameError::Checksum));
        assert_eq!(encode(&[0; MAX_PAYLOAD]), Err(FrameError::TooLong));
    }
}
