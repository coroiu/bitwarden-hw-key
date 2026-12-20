//! `CTAPHID`, the USB HID framing of CTAP, as a pure state machine.
//!
//! The transport feeds the host's 64-byte output reports to
//! [`Ctaphid::feed`], calls [`Ctaphid::tick`] regularly (every few tens of
//! milliseconds) and sends whatever [`Ctaphid::poll`] returns as input
//! reports. Nothing here blocks or does I/O.
//!
//! The [`Authenticator`] is borrowed per call, so the caller can keep it
//! behind a lock shared with the UI. A prompt answered through
//! [`Authenticator::resolve`] is picked up by the next `tick`.
//!
//! One transaction runs at a time: from the first packet of a request until
//! its response is queued, other channels are told `ERR_CHANNEL_BUSY`.
//!
//! `CTAPHID_MSG` (U2F) is not implemented, which `INIT` advertises with
//! `CAPABILITY_NMSG`. `CTAPHID_LOCK` is optional and not implemented either.

use std::collections::VecDeque;

use rand_core::CryptoRngCore;

use crate::authenticator::{Authenticator, Decision, Outcome, Transport};
use crate::info::MAX_MSG_SIZE;
use crate::status::Status;
use crate::store::FidoStore;

/// The size of every HID report, both directions.
pub const REPORT_LEN: usize = 64;

/// One HID report.
pub type Report = [u8; REPORT_LEN];

/// How often the host hears that the user has not answered yet.
pub const KEEPALIVE_INTERVAL_MS: u64 = 100;

/// The longest wait for the next packet of a request.
pub const PACKET_TIMEOUT_MS: u64 = 500;

const BROADCAST_CID: u32 = 0xFFFF_FFFF;

const CMD_PING: u8 = 0x01;
const CMD_INIT: u8 = 0x06;
const CMD_WINK: u8 = 0x08;
const CMD_CBOR: u8 = 0x10;
const CMD_CANCEL: u8 = 0x11;
const CMD_KEEPALIVE: u8 = 0x3B;
const CMD_ERROR: u8 = 0x3F;

/// Marks an initialization packet; a continuation has this bit clear.
const INIT_PACKET: u8 = 0x80;
const INIT_HEADER: usize = 7;
const CONT_HEADER: usize = 5;
const NONCE_LEN: usize = 8;

const PROTOCOL_VERSION: u8 = 2;
/// Major, minor and build, as reported by `INIT`.
const DEVICE_VERSION: [u8; 3] = [0, 1, 0];
const CAPABILITY_WINK: u8 = 0x01;
const CAPABILITY_CBOR: u8 = 0x04;
/// Set when `CTAPHID_MSG` is *not* implemented.
const CAPABILITY_NMSG: u8 = 0x08;

const STATUS_UPNEEDED: u8 = 2;

/// The `CTAPHID_ERROR` codes used here.
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
enum HidError {
    InvalidCommand = 0x01,
    InvalidLength = 0x03,
    InvalidSequence = 0x04,
    MessageTimeout = 0x05,
    ChannelBusy = 0x06,
    InvalidChannel = 0x0B,
}

/// A request still missing packets.
struct Assembly {
    cid: u32,
    command: u8,
    len: usize,
    data: Vec<u8>,
    next_seq: u8,
    last_packet_ms: u64,
}

/// A CBOR request waiting for the user.
#[derive(Clone, Copy)]
struct Waiting {
    cid: u32,
    prompt_id: u32,
    next_keepalive_ms: u64,
}

/// The `CTAPHID` state of one USB connection.
#[derive(Default)]
pub struct Ctaphid {
    /// Channels `1..=last_cid` have been handed out.
    last_cid: u32,
    assembly: Option<Assembly>,
    waiting: Option<Waiting>,
    out: VecDeque<Report>,
}

impl Ctaphid {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The next input report to send to the host.
    pub fn poll(&mut self) -> Option<Report> {
        self.out.pop_front()
    }

    /// The host went away: drops the running transaction and any reports not
    /// yet sent, and withdraws the prompt being waited for.
    pub fn disconnect<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        now_ms: u64,
    ) {
        if let Some(cid) = self.busy_cid() {
            self.abort(auth, cid, now_ms);
        }
        self.out.clear();
    }

    /// Handles one output report from the host.
    pub fn feed<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        report: &Report,
        now_ms: u64,
    ) {
        // First settle what happened since the last call, so that a late
        // packet or a `CANCEL` cannot overtake it.
        self.expire_assembly(now_ms);
        self.collect_response(auth);

        let cid = u32::from_be_bytes([report[0], report[1], report[2], report[3]]);
        if report[4] & INIT_PACKET == 0 {
            self.continuation(auth, cid, report, now_ms);
        } else {
            self.initialization(auth, cid, report, now_ms);
        }
    }

    /// Advances timeouts, keepalives and the pending prompt.
    pub fn tick<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        now_ms: u64,
    ) {
        self.expire_assembly(now_ms);
        // The response of a timed out prompt is collected just below.
        let _ = auth.tick(now_ms);
        self.collect_response(auth);

        if let Some(waiting) = &mut self.waiting {
            // A host that is not reading must not grow the queue.
            if now_ms >= waiting.next_keepalive_ms && self.out.is_empty() {
                waiting.next_keepalive_ms = now_ms.saturating_add(KEEPALIVE_INTERVAL_MS);
                let cid = waiting.cid;
                self.send(cid, CMD_KEEPALIVE, &[STATUS_UPNEEDED]);
            }
        }
    }

    fn expire_assembly(&mut self, now_ms: u64) {
        let expired = self
            .assembly
            .as_ref()
            .filter(|a| now_ms.saturating_sub(a.last_packet_ms) >= PACKET_TIMEOUT_MS);
        if let Some(cid) = expired.map(|a| a.cid) {
            self.assembly = None;
            self.error(cid, HidError::MessageTimeout);
        }
    }

    /// Queues the response of the prompt being waited for, once there is one.
    fn collect_response<S: FidoStore, R: CryptoRngCore>(&mut self, auth: &mut Authenticator<S, R>) {
        let Some(waiting) = self.waiting else {
            return;
        };
        let response = match auth.take_response(waiting.prompt_id) {
            Some(response) => response,
            None if auth.pending().is_some_and(|p| p.id == waiting.prompt_id) => return,
            // Another transport's prompt replaced the response before it was
            // taken. The host must still get an answer.
            None => vec![Status::Other.code()],
        };
        self.waiting = None;
        self.send(waiting.cid, CMD_CBOR, &response);
    }

    /// The channel of the running transaction.
    fn busy_cid(&self) -> Option<u32> {
        let assembling = self.assembly.as_ref().map(|a| a.cid);
        assembling.or(self.waiting.map(|w| w.cid))
    }

    fn initialization<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        cid: u32,
        report: &Report,
        now_ms: u64,
    ) {
        let command = report[4] & !INIT_PACKET;
        let len = usize::from(u16::from_be_bytes([report[5], report[6]]));
        let data = &report[INIT_HEADER..];

        let allocated = (1..=self.last_cid).contains(&cid);
        if !(allocated || cid == BROADCAST_CID && command == CMD_INIT) {
            return self.error(cid, HidError::InvalidChannel);
        }
        // `INIT` is served at any time: it opens a channel or resynchronizes
        // one.
        if command == CMD_INIT {
            if len != NONCE_LEN {
                return self.error(cid, HidError::InvalidLength);
            }
            return self.init(auth, cid, &data[..NONCE_LEN], now_ms);
        }
        if self.busy_cid().is_some_and(|busy| busy != cid) {
            // `CANCEL` is never replied to, so another channel's is dropped.
            if command == CMD_CANCEL {
                return;
            }
            return self.error(cid, HidError::ChannelBusy);
        }
        if command == CMD_CANCEL {
            return self.cancel(auth, cid, now_ms);
        }
        if self.waiting.is_some() {
            return self.error(cid, HidError::ChannelBusy);
        }
        if self.assembly.take().is_some() {
            // A new request where a continuation was due.
            return self.error(cid, HidError::InvalidSequence);
        }
        if len > usize::from(MAX_MSG_SIZE) {
            return self.error(cid, HidError::InvalidLength);
        }
        let assembly = Assembly {
            cid,
            command,
            len,
            data: data[..len.min(data.len())].to_vec(),
            next_seq: 0,
            last_packet_ms: now_ms,
        };
        self.advance(auth, assembly, now_ms);
    }

    fn continuation<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        cid: u32,
        report: &Report,
        now_ms: u64,
    ) {
        // Stray continuations, including other channels', are ignored.
        if !self.assembly.as_ref().is_some_and(|a| a.cid == cid) {
            return;
        }
        let Some(mut assembly) = self.assembly.take() else {
            return;
        };
        if report[4] != assembly.next_seq {
            return self.error(cid, HidError::InvalidSequence);
        }
        let data = &report[CONT_HEADER..];
        let missing = assembly.len - assembly.data.len();
        assembly
            .data
            .extend_from_slice(&data[..missing.min(data.len())]);
        assembly.next_seq += 1;
        assembly.last_packet_ms = now_ms;
        self.advance(auth, assembly, now_ms);
    }

    /// Runs the request if it is complete, else keeps waiting for the rest.
    fn advance<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        assembly: Assembly,
        now_ms: u64,
    ) {
        if assembly.data.len() < assembly.len {
            self.assembly = Some(assembly);
            return;
        }
        let Assembly {
            cid, command, data, ..
        } = assembly;
        match command {
            CMD_PING => self.send(cid, CMD_PING, &data),
            CMD_WINK if data.is_empty() => {
                auth.request_wink();
                self.send(cid, CMD_WINK, &[]);
            }
            CMD_CBOR if !data.is_empty() => match auth.begin(&data, Transport::Usb, now_ms) {
                Outcome::Done(response) => self.send(cid, CMD_CBOR, &response),
                Outcome::Pending(prompt) => {
                    self.waiting = Some(Waiting {
                        cid,
                        prompt_id: prompt.id,
                        next_keepalive_ms: now_ms,
                    });
                }
            },
            CMD_WINK | CMD_CBOR => self.error(cid, HidError::InvalidLength),
            _ => self.error(cid, HidError::InvalidCommand),
        }
    }

    fn init<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        cid: u32,
        nonce: &[u8],
        now_ms: u64,
    ) {
        let channel = if cid == BROADCAST_CID {
            self.allocate_cid()
        } else {
            self.abort(auth, cid, now_ms);
            cid
        };
        let capabilities = CAPABILITY_WINK | CAPABILITY_CBOR | CAPABILITY_NMSG;
        let response = [
            nonce,
            &channel.to_be_bytes(),
            &[PROTOCOL_VERSION],
            &DEVICE_VERSION,
            &[capabilities],
        ]
        .concat();
        self.send(cid, CMD_INIT, &response);
    }

    fn allocate_cid(&mut self) -> u32 {
        // Never 0 (reserved) or the broadcast channel.
        self.last_cid = if self.last_cid >= BROADCAST_CID - 1 {
            1
        } else {
            self.last_cid + 1
        };
        self.last_cid
    }

    /// Drops the transaction on `cid`, if any, without answering it.
    fn abort<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        cid: u32,
        now_ms: u64,
    ) {
        if self.assembly.as_ref().is_some_and(|a| a.cid == cid) {
            self.assembly = None;
        }
        if let Some(waiting) = self.waiting.filter(|w| w.cid == cid) {
            self.waiting = None;
            // It can only fail if the prompt is already gone.
            let _ = auth.resolve(waiting.prompt_id, Decision::Cancel, now_ms);
            let _ = auth.take_response(waiting.prompt_id);
        }
    }

    /// `CANCEL` has no response of its own: the cancelled request is answered
    /// with `CTAP2_ERR_KEEPALIVE_CANCEL`. With nothing to cancel it is ignored.
    fn cancel<S: FidoStore, R: CryptoRngCore>(
        &mut self,
        auth: &mut Authenticator<S, R>,
        cid: u32,
        now_ms: u64,
    ) {
        if let Some(waiting) = self.waiting.filter(|w| w.cid == cid) {
            // It can only fail if the prompt is already gone, which
            // `collect_response` handles.
            let _ = auth.resolve(waiting.prompt_id, Decision::Cancel, now_ms);
            self.collect_response(auth);
        }
    }

    fn error(&mut self, cid: u32, error: HidError) {
        self.send(cid, CMD_ERROR, &[error as u8]);
    }

    /// Queues a message as one initialization packet and the continuations it
    /// needs, zero padded.
    fn send(&mut self, cid: u32, command: u8, payload: &[u8]) {
        let len = u16::try_from(payload.len()).expect("responses are far below 64 KiB");
        let (first, rest) = payload.split_at(payload.len().min(REPORT_LEN - INIT_HEADER));

        let mut report = [0; REPORT_LEN];
        report[..4].copy_from_slice(&cid.to_be_bytes());
        report[4] = INIT_PACKET | command;
        report[5..INIT_HEADER].copy_from_slice(&len.to_be_bytes());
        report[INIT_HEADER..INIT_HEADER + first.len()].copy_from_slice(first);
        self.out.push_back(report);

        for (seq, chunk) in (0..).zip(rest.chunks(REPORT_LEN - CONT_HEADER)) {
            let mut report = [0; REPORT_LEN];
            report[..4].copy_from_slice(&cid.to_be_bytes());
            report[4] = seq;
            report[CONT_HEADER..CONT_HEADER + chunk.len()].copy_from_slice(chunk);
            self.out.push_back(report);
        }
    }
}

#[cfg(test)]
mod tests;
