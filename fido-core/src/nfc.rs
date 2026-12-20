//! The NFC binding of CTAP: ISO 7816-4 APDUs, as a pure state machine.
//!
//! The transport hands every command APDU the reader sends to [`Nfc::apdu`],
//! sends the returned response APDU back, and reports a lost field with
//! [`Nfc::field_off`]. Nothing here blocks or does I/O. As with
//! [`crate::ctaphid`], the [`Authenticator`] is borrowed per call.
//!
//! Both APDU encodings are spoken, as CTAP requires: Android selects with an
//! extended length APDU first and falls back to U2F if that is refused. A
//! command in extended length is answered whole, up to its `Le`. With short
//! APDUs, a long request arrives by command chaining (`CLA` bit `0x10`) and a
//! long response leaves in frames announced by `61xx` and fetched with
//! `GET RESPONSE`.
//!
//! Consent follows [`crate::authenticator::NfcConsent`]. Under `TwoTap` every
//! request is answered at once. Under `HeldTap` a request that needs the user
//! is answered `9100`, and the reader polls with `NFCCTAP_GETRESPONSE`. A
//! reader that did not say it can poll gets the two-tap behavior instead.

use rand_core::CryptoRngCore;

use crate::authenticator::{Authenticator, Decision, Outcome, Transport};
use crate::info::MAX_MSG_SIZE;
use crate::status::Status;
use crate::store::FidoStore;

/// The FIDO application identifier.
pub const AID: [u8; 8] = [0xA0, 0x00, 0x00, 0x06, 0x47, 0x2F, 0x00, 0x01];

/// Response data per short frame unless [`Nfc::set_max_frame`] says otherwise.
pub const DEFAULT_MAX_FRAME: usize = 240;

/// The most data a short response APDU carries.
const SHORT_MAX: usize = 256;

/// The most data an extended response APDU carries.
const EXTENDED_MAX: usize = 65_536;

/// Answered to a successful `SELECT`.
const VERSION: &[u8] = b"FIDO_2_0";

const CLA_ISO: u8 = 0x00;
const CLA_CTAP: u8 = 0x80;
/// Set on every part of a chained command but the last.
const CLA_CHAIN: u8 = 0x10;

const INS_SELECT: u8 = 0xA4;
const INS_GET_RESPONSE: u8 = 0xC0;
const INS_CTAP_MSG: u8 = 0x10;
const INS_CTAP_GET_RESPONSE: u8 = 0x11;

const P1_SELECT_BY_NAME: u8 = 0x04;
/// On `NFCCTAP_MSG`: the reader polls with `NFCCTAP_GETRESPONSE`.
const P1_CAN_POLL: u8 = 0x80;
/// On `NFCCTAP_GETRESPONSE`: the reader withdraws the request.
const P1_CANCEL: u8 = 0x11;

const STATUS_UPNEEDED: u8 = 2;

const SW_OK: u16 = 0x9000;
const SW_KEEPALIVE: u16 = 0x9100;
const SW_MORE: u16 = 0x6100;
const SW_WRONG_LENGTH: u16 = 0x6700;
const SW_CHAINING_UNSUPPORTED: u16 = 0x6884;
const SW_CONDITIONS_NOT_SATISFIED: u16 = 0x6985;
const SW_FILE_NOT_FOUND: u16 = 0x6A82;
const SW_WRONG_P1P2: u16 = 0x6A86;
const SW_UNKNOWN_INS: u16 = 0x6D00;
const SW_UNKNOWN_CLA: u16 = 0x6E00;

/// A parsed command APDU.
struct Command<'a> {
    cla: u8,
    ins: u8,
    p1: u8,
    p2: u8,
    data: &'a [u8],
    /// The most response data the reader takes, if it said.
    le: Option<usize>,
    /// The lengths were in extended form.
    extended: bool,
}

impl<'a> Command<'a> {
    fn parse(apdu: &'a [u8]) -> Option<Self> {
        let [cla, ins, p1, p2, body @ ..] = apdu else {
            return None;
        };
        let expected = |le: u8| if le == 0 { SHORT_MAX } else { usize::from(le) };
        let extended = matches!(body, [0, _, _, ..]);
        let (data, le) = match body {
            [] => (body, None),
            [le] => (&body[..0], Some(expected(*le))),
            [0, rest @ ..] => Self::extended_body(rest)?,
            [lc, rest @ ..] => {
                let lc = usize::from(*lc);
                match rest.len().checked_sub(lc)? {
                    0 => (rest, None),
                    1 => (&rest[..lc], Some(expected(rest[lc]))),
                    _ => return None,
                }
            }
        };
        Some(Self {
            cla: *cla,
            ins: *ins,
            p1: *p1,
            p2: *p2,
            data,
            le,
            extended,
        })
    }

    /// The data and `Le` of an extended APDU, from after the leading zero.
    fn extended_body(body: &[u8]) -> Option<(&[u8], Option<usize>)> {
        let expected = |high: u8, low: u8| match u16::from_be_bytes([high, low]) {
            0 => EXTENDED_MAX,
            le => usize::from(le),
        };
        match body {
            &[high, low] => Some((&body[..0], Some(expected(high, low)))),
            [high, low, rest @ ..] => {
                let lc = usize::from(u16::from_be_bytes([*high, *low]));
                if lc == 0 {
                    return None;
                }
                let data = rest.get(..lc)?;
                match rest[lc..] {
                    [] => Some((data, None)),
                    [high, low] => Some((data, Some(expected(high, low)))),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The most response data one frame may carry, `short_frame` bounding the
    /// short ones.
    fn frame_limit(&self, short_frame: usize) -> usize {
        if self.extended {
            self.le.unwrap_or(EXTENDED_MAX)
        } else {
            self.le.unwrap_or(SHORT_MAX).min(short_frame)
        }
    }
}

/// The parts of a chained command received so far.
struct Chain {
    p1: u8,
    p2: u8,
    data: Vec<u8>,
}

/// Response data the reader has not fetched yet.
struct Remainder {
    data: Vec<u8>,
    sent: usize,
}

/// The state of one NFC activation.
pub struct Nfc {
    max_frame: usize,
    selected: bool,
    chain: Option<Chain>,
    remainder: Option<Remainder>,
    /// The prompt a held tap is polling for.
    waiting: Option<u32>,
}

impl Default for Nfc {
    fn default() -> Self {
        Self {
            max_frame: DEFAULT_MAX_FRAME,
            selected: false,
            chain: None,
            remainder: None,
            waiting: None,
        }
    }
}

fn status_word(sw: u16) -> Vec<u8> {
    sw.to_be_bytes().to_vec()
}

fn frame(data: &[u8], sw: u16) -> Vec<u8> {
    [data, &sw.to_be_bytes()].concat()
}

impl Nfc {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Limits the response data per short frame, clamped to what a short APDU can
    /// carry (1 to 256 bytes).
    pub fn set_max_frame(&mut self, bytes: usize) {
        self.max_frame = bytes.clamp(1, SHORT_MAX);
    }

    /// Handles one command APDU and returns the response APDU.
    pub fn apdu<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        command: &[u8],
        now_ms: u64,
    ) -> Vec<u8> {
        // The response of a timed out prompt is collected by the next poll.
        let _ = auth.tick(now_ms);

        let Some(command) = Command::parse(command) else {
            self.chain = None;
            self.remainder = None;
            return status_word(SW_WRONG_LENGTH);
        };
        // Any other command abandons what is left of a response or a chain.
        let remainder = self.remainder.take();
        let chain = self.chain.take();

        let chained = command.cla & CLA_CHAIN != 0;
        let cla = command.cla & !CLA_CHAIN;
        if cla != CLA_ISO && cla != CLA_CTAP {
            return status_word(SW_UNKNOWN_CLA);
        }
        let known = matches!(
            (cla, command.ins),
            (CLA_ISO, INS_SELECT)
                | (_, INS_GET_RESPONSE)
                | (CLA_CTAP, INS_CTAP_MSG | INS_CTAP_GET_RESPONSE)
        );
        if !known {
            return status_word(SW_UNKNOWN_INS);
        }
        if chained && command.ins != INS_CTAP_MSG {
            return status_word(SW_CHAINING_UNSUPPORTED);
        }
        match command.ins {
            INS_SELECT => self.select(auth, &command, now_ms),
            _ if !self.selected => status_word(SW_CONDITIONS_NOT_SATISFIED),
            INS_GET_RESPONSE => self.get_response(remainder, command.frame_limit(self.max_frame)),
            INS_CTAP_MSG => self.message(auth, &command, chain, chained, now_ms),
            _ => self.poll(auth, &command, now_ms),
        }
    }

    /// The tag left the reader's field. An approval already given for the next
    /// tap stays; a request the reader was holding for is withdrawn, so that
    /// nothing is created or signed with nobody left to receive it.
    pub fn field_off<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        now_ms: u64,
    ) {
        self.abandon(auth, now_ms);
        self.selected = false;
        self.chain = None;
        self.remainder = None;
    }

    /// Cancels the held request, if any.
    fn abandon<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        now_ms: u64,
    ) {
        if let Some(prompt_id) = self.waiting.take() {
            // It can only fail if the prompt is already gone.
            let _ = auth.resolve(prompt_id, Decision::Cancel, now_ms);
            let _ = auth.take_response(prompt_id);
        }
    }

    fn select<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        command: &Command,
        now_ms: u64,
    ) -> Vec<u8> {
        if command.p1 != P1_SELECT_BY_NAME {
            return status_word(SW_WRONG_P1P2);
        }
        // A failed selection leaves the current one, as ISO 7816-4 has it.
        if command.data != AID {
            return status_word(SW_FILE_NOT_FOUND);
        }
        self.abandon(auth, now_ms);
        self.selected = true;
        frame(VERSION, SW_OK)
    }

    fn message<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        command: &Command,
        chain: Option<Chain>,
        chained: bool,
        now_ms: u64,
    ) -> Vec<u8> {
        let mut data = match chain {
            Some(chain) if (chain.p1, chain.p2) == (command.p1, command.p2) => chain.data,
            _ => Vec::new(),
        };
        if data.len() + command.data.len() > usize::from(MAX_MSG_SIZE) {
            return status_word(SW_WRONG_LENGTH);
        }
        data.extend_from_slice(command.data);
        if chained {
            self.chain = Some(Chain {
                p1: command.p1,
                p2: command.p2,
                data,
            });
            return status_word(SW_OK);
        }

        // A new request means the reader gave up on the held one.
        self.abandon(auth, now_ms);
        let outcome = if command.p1 & P1_CAN_POLL == 0 {
            auth.begin_nfc_without_polling(&data, now_ms)
        } else {
            auth.begin(&data, Transport::Nfc, now_ms)
        };
        match outcome {
            Outcome::Done(response) => self.respond(response, command.frame_limit(self.max_frame)),
            Outcome::Pending(prompt) => {
                self.waiting = Some(prompt.id);
                frame(&[STATUS_UPNEEDED], SW_KEEPALIVE)
            }
        }
    }

    /// `NFCCTAP_GETRESPONSE`.
    fn poll<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        command: &Command,
        now_ms: u64,
    ) -> Vec<u8> {
        let Some(prompt_id) = self.waiting else {
            return status_word(SW_CONDITIONS_NOT_SATISFIED);
        };
        if command.p1 == P1_CANCEL {
            // It can only fail if the prompt is already gone, whose response
            // is collected below.
            let _ = auth.resolve(prompt_id, Decision::Cancel, now_ms);
        }
        let response = match auth.take_response(prompt_id) {
            Some(response) => response,
            None if auth.pending().is_some_and(|p| p.id == prompt_id) => {
                return frame(&[STATUS_UPNEEDED], SW_KEEPALIVE);
            }
            // Another transport's prompt replaced the response before it was
            // taken. The reader must still get an answer.
            None => vec![Status::Other.code()],
        };
        self.waiting = None;
        self.respond(response, command.frame_limit(self.max_frame))
    }

    fn get_response(&mut self, remainder: Option<Remainder>, limit: usize) -> Vec<u8> {
        match remainder {
            Some(remainder) => self.next_frame(remainder, limit),
            None => status_word(SW_CONDITIONS_NOT_SATISFIED),
        }
    }

    fn respond(&mut self, data: Vec<u8>, limit: usize) -> Vec<u8> {
        self.next_frame(Remainder { data, sent: 0 }, limit)
    }

    /// The next frame of a response, keeping what does not fit.
    fn next_frame(&mut self, mut remainder: Remainder, limit: usize) -> Vec<u8> {
        let start = remainder.sent;
        let end = remainder.data.len().min(start + limit);
        let left = remainder.data.len() - end;
        if left == 0 {
            return frame(&remainder.data[start..end], SW_OK);
        }
        // `6100` announces 256 bytes or more.
        let announced = u8::try_from(left).unwrap_or(0);
        let response = frame(&remainder.data[start..end], SW_MORE | u16::from(announced));
        remainder.sent = end;
        self.remainder = Some(remainder);
        response
    }
}

#[cfg(test)]
mod tests;
