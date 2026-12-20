//! The card (PICC) side of ISO/IEC 14443-4 block transmission, as a pure state
//! machine: RATS, chaining in both directions, retransmission and DESELECT.
//!
//! Blocks are passed without their CRC, which the RF front end adds and
//! removes. No CID, no NAD and only 106 kbit/s are offered.

pub mod describe;

/// The answer to RATS: TL, T0 (TA, TB, TC follow; FSC 64), TA (106 kbit/s
/// only), TB (FWI 14, about 4.9 s; SFGI 0), TC (no CID, no NAD).
pub const ATS: [u8; 5] = [0x05, 0x75, 0x00, 0xE0, 0x00];

/// The largest command APDU accepted from a chain of I-blocks: an extended
/// length one carrying a whole CTAP message (`maxMsgSize` 1200), with its
/// header, `Lc` and `Le`.
pub const MAX_APDU: usize = 1200 + 9;

const RATS: u8 = 0xE0;
/// PPSS, ignoring the CID nibble.
const PPSS: u8 = 0xD0;
const I_BLOCK: u8 = 0x02;
const R_ACK: u8 = 0xA2;
const S_DESELECT: u8 = 0xC2;
const BLOCK_NUMBER: u8 = 0x01;
const NAK: u8 = 0x10;
const CHAINING: u8 = 0x10;
/// PCB and CRC, which a block carries besides its information field.
const BLOCK_OVERHEAD: usize = 3;

/// What a received block asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Transmit this block, then keep receiving.
    Send(Vec<u8>),
    /// A complete command APDU: answer it with [`Target::respond`].
    Apdu(Vec<u8>),
    /// Transmit this block; the reader is done with the card.
    Deselect(Vec<u8>),
    /// Nothing to send.
    Ignore,
    /// The command is longer than [`MAX_APDU`]; give the activation up.
    Overflow,
}

/// One activation, from RATS until release.
#[derive(Debug)]
pub struct Target {
    /// Most information bytes of a block the reader can receive.
    max_information: usize,
    block_number: u8,
    /// For retransmission.
    last_block: Vec<u8>,
    /// A chained command received so far.
    inbound: Vec<u8>,
    /// Response bytes still to be chained out.
    outbound: Vec<u8>,
    /// No block has arrived since RATS, so PPS is still allowed.
    fresh: bool,
}

impl Target {
    /// Starts an activation if `frame` is a RATS. [`ATS`] must be sent in
    /// answer.
    #[must_use]
    pub fn activate(frame: &[u8]) -> Option<Self> {
        let &[RATS, parameter, ..] = frame else {
            return None;
        };
        // FSDI, the reader's largest frame; reserved values mean the largest.
        let frame_size = match parameter >> 4 {
            0 => 16,
            1 => 24,
            2 => 32,
            3 => 40,
            4 => 48,
            5 => 64,
            6 => 96,
            7 => 128,
            _ => 256,
        };
        Some(Self {
            max_information: frame_size - BLOCK_OVERHEAD,
            block_number: 1,
            last_block: Vec::new(),
            inbound: Vec::new(),
            outbound: Vec::new(),
            fresh: true,
        })
    }

    /// Handles one block from the reader.
    pub fn receive(&mut self, block: &[u8]) -> Event {
        let Some((&pcb, information)) = block.split_first() else {
            return Event::Ignore;
        };
        let fresh = std::mem::replace(&mut self.fresh, false);
        if fresh && pcb & 0xF0 == PPSS {
            return Event::Send(vec![pcb]);
        }
        if pcb & !(CHAINING | BLOCK_NUMBER) == I_BLOCK {
            self.information(pcb, information)
        } else if pcb & !(NAK | BLOCK_NUMBER) == R_ACK {
            self.receive_ready(pcb)
        } else if pcb == S_DESELECT {
            Event::Deselect(vec![S_DESELECT])
        } else {
            Event::Ignore
        }
    }

    /// The first block of the response to the last [`Event::Apdu`]. The rest
    /// follows as the reader acknowledges.
    pub fn respond(&mut self, response: &[u8]) -> Vec<u8> {
        self.outbound = response.to_vec();
        self.next_block()
    }

    fn information(&mut self, pcb: u8, information: &[u8]) -> Event {
        self.block_number ^= 1;
        self.outbound.clear();
        let chaining = pcb & CHAINING != 0;
        // An empty block with nothing chained is a presence check.
        if !chaining && information.is_empty() && self.inbound.is_empty() {
            return Event::Send(self.remember(vec![I_BLOCK | self.block_number]));
        }
        if self.inbound.len() + information.len() > MAX_APDU {
            self.inbound.clear();
            return Event::Overflow;
        }
        self.inbound.extend_from_slice(information);
        if chaining {
            Event::Send(self.remember(vec![R_ACK | self.block_number]))
        } else {
            Event::Apdu(std::mem::take(&mut self.inbound))
        }
    }

    fn receive_ready(&mut self, pcb: u8) -> Event {
        if pcb & BLOCK_NUMBER == self.block_number {
            // The reader missed our last block.
            if self.last_block.is_empty() {
                Event::Ignore
            } else {
                Event::Send(self.last_block.clone())
            }
        } else if pcb & NAK != 0 {
            // The reader's last block never arrived: ask for it again.
            Event::Send(vec![R_ACK | self.block_number])
        } else if self.outbound.is_empty() {
            Event::Ignore
        } else {
            self.block_number ^= 1;
            Event::Send(self.next_block())
        }
    }

    fn next_block(&mut self) -> Vec<u8> {
        let length = self.outbound.len().min(self.max_information);
        let chaining = if length < self.outbound.len() {
            CHAINING
        } else {
            0
        };
        let mut block = vec![I_BLOCK | chaining | self.block_number];
        block.extend(self.outbound.drain(..length));
        self.remember(block)
    }

    fn remember(&mut self, block: Vec<u8>) -> Vec<u8> {
        self.last_block.clone_from(&block);
        block
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader with FSD 256, as Android sends.
    fn target() -> Target {
        Target::activate(&[0xE0, 0x80]).unwrap()
    }

    fn send(block: &[u8]) -> Event {
        Event::Send(block.to_vec())
    }

    #[test]
    fn only_rats_activates() {
        assert!(Target::activate(&[0xE0, 0x80]).is_some());
        assert!(Target::activate(&[0xE0]).is_none());
        assert!(Target::activate(&[0xD4, 0x00]).is_none());
        assert!(Target::activate(&[]).is_none());
    }

    #[test]
    fn exchanges_apdus_with_alternating_block_numbers() {
        let mut card = target();
        assert_eq!(card.receive(&[0x02, 1, 2]), Event::Apdu(vec![1, 2]));
        assert_eq!(card.respond(&[0x90, 0x00]), [0x02, 0x90, 0x00]);
        assert_eq!(card.receive(&[0x03, 3]), Event::Apdu(vec![3]));
        assert_eq!(card.respond(&[0x6A, 0x82]), [0x03, 0x6A, 0x82]);
    }

    #[test]
    fn joins_a_chained_command() {
        let mut card = target();
        assert_eq!(card.receive(&[0x12, 1, 2]), send(&[0xA2]));
        assert_eq!(card.receive(&[0x13, 3]), send(&[0xA3]));
        assert_eq!(card.receive(&[0x02, 4]), Event::Apdu(vec![1, 2, 3, 4]));
        assert_eq!(card.respond(&[0x90, 0x00]), [0x02, 0x90, 0x00]);
    }

    #[test]
    fn chains_a_response_to_the_readers_frame_size() {
        // FSD 16: 13 information bytes per block.
        let mut card = Target::activate(&[0xE0, 0x00]).unwrap();
        assert_eq!(card.receive(&[0x02, 0]), Event::Apdu(vec![0]));
        let response: Vec<u8> = (0..30).collect();
        let first = card.respond(&response);
        assert_eq!(first[0], 0x12);
        assert_eq!(first[1..], response[..13]);
        let Event::Send(second) = card.receive(&[0xA3]) else {
            panic!("no second block");
        };
        assert_eq!(second[0], 0x13);
        assert_eq!(second[1..], response[13..26]);
        // Missed by the reader, so asked for again.
        assert_eq!(card.receive(&[0xB3]), send(&second));
        let Event::Send(third) = card.receive(&[0xA2]) else {
            panic!("no third block");
        };
        assert_eq!(third[0], 0x02);
        assert_eq!(third[1..], response[26..]);
        // Nothing is left to acknowledge.
        assert_eq!(card.receive(&[0xA3]), Event::Ignore);
    }

    #[test]
    fn a_full_frame_needs_no_chaining() {
        let mut card = target();
        card.receive(&[0x02, 0]);
        assert_eq!(card.respond(&[7; 253]).len(), 254);
        card.receive(&[0x03, 0]);
        assert_eq!(card.respond(&[7; 254])[0], 0x13);
    }

    #[test]
    fn repeats_the_last_block_on_r_blocks_with_its_number() {
        let mut card = target();
        card.receive(&[0x02, 1]);
        let response = card.respond(&[0x90, 0x00]);
        assert_eq!(card.receive(&[0xB2]), Event::Send(response.clone()));
        assert_eq!(card.receive(&[0xA2]), Event::Send(response));
    }

    #[test]
    fn asks_again_for_a_command_it_never_got() {
        let mut card = target();
        // Before any I-block: the reader's first one was lost.
        assert_eq!(card.receive(&[0xB2]), send(&[0xA3]));
        card.receive(&[0x02, 1]);
        card.respond(&[0x90, 0x00]);
        // The reader's second I-block (number 1) was lost.
        assert_eq!(card.receive(&[0xB3]), send(&[0xA2]));
        assert_eq!(card.receive(&[0x03, 2]), Event::Apdu(vec![2]));
    }

    #[test]
    fn answers_presence_checks_without_surfacing_them() {
        let mut card = target();
        assert_eq!(card.receive(&[0x02]), send(&[0x02]));
        assert_eq!(card.receive(&[0x03]), send(&[0x03]));
    }

    #[test]
    fn deselects() {
        let mut card = target();
        assert_eq!(card.receive(&[0xC2]), Event::Deselect(vec![0xC2]));
    }

    #[test]
    fn echoes_pps_only_right_after_rats() {
        let mut card = target();
        assert_eq!(card.receive(&[0xD0, 0x11, 0x00]), send(&[0xD0]));
        assert_eq!(card.receive(&[0xD0, 0x11, 0x00]), Event::Ignore);
    }

    #[test]
    fn ignores_blocks_with_cid_or_nad_and_unknown_ones() {
        let mut card = target();
        for block in [&[0x0A, 0, 1][..], &[0x06, 0, 1], &[0xF2, 1], &[0x00], &[]] {
            assert_eq!(card.receive(block), Event::Ignore);
        }
        // None of them moved the block number.
        card.receive(&[0x02, 1]);
        assert_eq!(card.respond(&[0x90])[0], 0x02);
    }

    #[test]
    fn gives_up_on_an_endless_chain() {
        let mut card = target();
        let mut block = vec![0x12];
        block.extend_from_slice(&[0; 61]);
        for _ in 0..MAX_APDU / 61 {
            assert!(matches!(card.receive(&block), Event::Send(_)));
        }
        assert_eq!(card.receive(&block), Event::Overflow);
    }
}
