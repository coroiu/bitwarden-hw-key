//! The emulator's security key (bead `ai-bitwarden-hw-key-qqo.22`): one
//! `fido_core` authenticator, shared by the app and by two transports.
//!
//! - `CTAPHID` over TCP ([`spawn_ctaphid`]): raw 64-byte HID reports in both
//!   directions, one client at a time. Connecting is plugging in USB.
//! - NFC over HTTP ([`FidoEndpoints`]): a field switch and one APDU per
//!   request.
//!
//! Every `fido_core` call gets [`bhk_core::fido::now_ms`], the clock the UI
//! uses for deadlines.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bhk_core::fido::{answer_pending, now_ms, FidoLink, NfcNotice, PromptAnswer, Source};
use fido_core::authenticator::Authenticator;
use fido_core::ctaphid::{Ctaphid, Report, REPORT_LEN};
use fido_core::nfc::Nfc;
use fido_core::store::FidoStore;
use rand_core::OsRng;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::loopback;
use crate::platform::{FileStorage, FileStorageError};

/// How often the `CTAPHID` thread advances timeouts and keepalives.
const HID_TICK: Duration = Duration::from_millis(10);

/// Where the authenticator persists: a file of its own (the desktop binary
/// uses `./data/fido.json`), or memory, for tests that never reopen it.
pub enum FidoStorage {
    File(FileStorage),
    Memory(HashMap<String, Vec<u8>>),
}

impl FidoStore for FidoStorage {
    type Error = FileStorageError;

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        match self {
            Self::File(file) => bhk_core::platform::Storage::get(file, key),
            Self::Memory(map) => map.get(key).cloned(),
        }
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
        match self {
            Self::File(file) => bhk_core::platform::Storage::set(file, key, value),
            Self::Memory(map) => {
                map.insert(key.to_owned(), value);
                Ok(())
            }
        }
    }

    fn remove(&mut self, key: &str) -> Result<(), Self::Error> {
        match self {
            Self::File(file) => bhk_core::platform::Storage::remove(file, key),
            Self::Memory(map) => {
                map.remove(key);
                Ok(())
            }
        }
    }
}

pub type EmulatorFido = fido_core::Shared<FidoStorage, OsRng>;

fn shared(storage: FidoStorage) -> EmulatorFido {
    Arc::new(Mutex::new(Authenticator::new(storage, OsRng, now_ms())))
}

/// The authenticator persisted at `path`.
///
/// # Errors
///
/// See [`FileStorage::new`].
pub fn open(path: impl Into<PathBuf>) -> Result<EmulatorFido, FileStorageError> {
    Ok(shared(FidoStorage::File(FileStorage::new(path)?)))
}

/// An authenticator that forgets everything on exit.
#[must_use]
pub fn in_memory() -> EmulatorFido {
    shared(FidoStorage::Memory(HashMap::new()))
}

fn lock(fido: &EmulatorFido) -> MutexGuard<'_, Authenticator<FidoStorage, OsRng>> {
    fido.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves `CTAPHID` on the loopback address `addr` from a background thread and returns the bound
/// address.
///
/// # Errors
///
/// If the address is not loopback or cannot be bound.
pub fn spawn_ctaphid(addr: impl ToSocketAddrs, fido: EmulatorFido) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(&loopback::resolve(addr)?[..])?;
    let local = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    if let Err(e) = serve_hid(stream, &fido) {
                        eprintln!("CTAPHID client error: {e}");
                    }
                }
                Err(e) => eprintln!("CTAPHID accept error: {e}"),
            }
        }
    });
    Ok(local)
}

/// One client, from connect to disconnect. It is dropped unless it opens like
/// a `CTAPHID` host, so that e.g. an HTTP request sent here by a web page is
/// never read as reports.
fn serve_hid(mut stream: TcpStream, fido: &EmulatorFido) -> io::Result<()> {
    stream.set_read_timeout(Some(HID_TICK))?;
    // A client that stops reading must not hold up the next one for ever.
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.set_nodelay(true)?;

    let Some(first) = read_opening(&mut stream)? else {
        return Ok(());
    };

    let mut hid = Ctaphid::new();
    {
        let mut authenticator = lock(fido);
        authenticator.set_usb_mounted(true);
        hid.feed(&mut authenticator, &first, now_ms());
    }
    let result = exchange_reports(&mut stream, &mut hid, fido);
    let mut authenticator = lock(fido);
    hid.disconnect(&mut authenticator, now_ms());
    authenticator.set_usb_mounted(false);
    result
}

/// The first report, if it is an `INIT` on the broadcast channel. `None` for
/// anything else, or a client that leaves before sending one.
fn read_opening(stream: &mut TcpStream) -> io::Result<Option<Report>> {
    /// The broadcast channel, then `CTAPHID_INIT` with the packet-type bit.
    const OPENING: [u8; 5] = [0xFF, 0xFF, 0xFF, 0xFF, 0x86];
    let mut report = [0; REPORT_LEN];
    let mut filled = 0;
    while filled < REPORT_LEN {
        match stream.read(&mut report[filled..]) {
            Ok(0) => return Ok(None),
            Ok(read) => filled += read,
            Err(e) if is_retry(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(report.starts_with(&OPENING).then_some(report))
}

fn is_retry(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

fn exchange_reports(stream: &mut TcpStream, hid: &mut Ctaphid, fido: &EmulatorFido) -> io::Result<()> {
    let mut report = [0; REPORT_LEN];
    let mut filled = 0;
    loop {
        match stream.read(&mut report[filled..]) {
            Ok(0) => return Ok(()),
            Ok(read) => filled += read,
            Err(e) if is_retry(&e) => {}
            Err(e) => return Err(e),
        }
        {
            let mut authenticator = lock(fido);
            if filled == REPORT_LEN {
                hid.feed(&mut authenticator, &report, now_ms());
                filled = 0;
            }
            hid.tick(&mut authenticator, now_ms());
        }
        // Written without the lock, which the render loop also needs.
        while let Some(input) = hid.poll() {
            stream.write_all(&input)?;
        }
    }
}

/// An HTTP status and a message.
pub type Rejection = (u16, String);

fn reject(status: u16, message: impl Into<String>) -> Rejection {
    (status, message.into())
}

/// The body of `POST /api/nfc/mode`.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ModeBody {
    Start { pin: String },
    End { end: bool },
}

/// The body of `POST /api/fido/decision`.
#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "lowercase", deny_unknown_fields)]
enum DecisionBody {
    Approve {
        /// Index into the picker's accounts; absent keeps its default.
        account: Option<usize>,
        pin: Option<String>,
    },
    Deny,
}

#[derive(Default)]
struct NfcPort {
    field: bool,
    nfc: Nfc,
}

/// What the HTTP server does with the security key.
pub struct FidoEndpoints {
    fido: EmulatorFido,
    nfc: Mutex<NfcPort>,
    test_approve: bool,
}

impl FidoEndpoints {
    /// `test_approve` enables `POST /api/fido/decision`.
    #[must_use]
    pub fn new(fido: EmulatorFido, test_approve: bool) -> Self {
        Self { fido, nfc: Mutex::new(NfcPort::default()), test_approve }
    }

    fn port(&self) -> MutexGuard<'_, NfcPort> {
        self.nfc.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `POST /api/nfc/field`: the body is `on` or `off`.
    ///
    /// # Errors
    ///
    /// 400 on any other body.
    pub fn set_field(&self, body: &[u8]) -> Result<Value, Rejection> {
        let on = match std::str::from_utf8(body).map(|s| s.trim().trim_matches('"')) {
            Ok("on") => true,
            Ok("off") => false,
            _ => return Err(reject(400, "expected on or off")),
        };
        let mut port = self.port();
        if port.field && !on {
            port.nfc.field_off();
        }
        port.field = on;
        Ok(json!({ "field": on }))
    }

    /// `POST /api/nfc/apdu`: one command APDU in, the response APDU out.
    ///
    /// # Errors
    ///
    /// 409 if there is no field or NFC is switched off on the device.
    pub fn apdu(&self, command: &[u8]) -> Result<Vec<u8>, Rejection> {
        let mut port = self.port();
        if !port.field {
            return Err(reject(409, "no NFC field: POST /api/nfc/field on first"));
        }
        let mut authenticator = lock(&self.fido);
        if !authenticator.nfc_enabled() {
            return Err(reject(409, "NFC is switched off on the device"));
        }
        Ok(port.nfc.apdu(&mut authenticator, command, now_ms()))
    }

    /// `POST /api/nfc/mode`: `{"pin": "..."}` starts NFC mode through the same
    /// [`FidoLink::start_nfc_mode`] the device's PIN screen uses, `{"end":
    /// true}` ends it. The PIN entry itself is driven with `POST /api/nfc/key`
    /// and `POST /api/input`.
    ///
    /// # Errors
    ///
    /// 403 without `--fido-test-approve`, 400 on a bad body, 409 if NFC mode
    /// will not start (no PIN, wrong PIN, NFC off).
    pub fn nfc_mode(&self, body: &[u8]) -> Result<Value, Rejection> {
        if !self.test_approve {
            return Err(reject(403, "start the emulator with --fido-test-approve"));
        }
        let body: ModeBody = serde_json::from_slice(body).map_err(|e| reject(400, e.to_string()))?;
        let mut fido = Arc::clone(&self.fido);
        match body {
            ModeBody::Start { pin } => fido.start_nfc_mode(&pin).map_err(|e| reject(409, e.to_string()))?,
            ModeBody::End { end } => {
                if end {
                    fido.end_nfc_mode();
                }
            }
        }
        Ok(json!({ "nfc_mode": fido.status().nfc_mode }))
    }

    /// `POST /api/fido/decision`: answers the pending prompt through the same
    /// [`FidoLink::resolve`] the device's own screens use.
    ///
    /// # Errors
    ///
    /// 403 without `--fido-test-approve`, 400 on a bad body, 409 if there is
    /// no prompt or it refuses the answer.
    pub fn decide(&self, body: &[u8]) -> Result<Value, Rejection> {
        if !self.test_approve {
            return Err(reject(403, "start the emulator with --fido-test-approve"));
        }
        let decision: DecisionBody = serde_json::from_slice(body).map_err(|e| reject(400, e.to_string()))?;
        let answer = match decision {
            DecisionBody::Approve { account, pin } => PromptAnswer::Approve { account, pin },
            DecisionBody::Deny => PromptAnswer::Deny,
        };
        let mut fido = Arc::clone(&self.fido);
        answer_pending(&mut fido, answer).map_err(|e| reject(409, e.to_string()))?;
        Ok(json!({ "status": "success" }))
    }

    /// `GET /api/fido/state`. No key material.
    #[must_use]
    pub fn state(&self) -> Value {
        let field = self.port().field;
        let mut fido = Arc::clone(&self.fido);
        let pending = fido.pending_prompt().map(|pending| {
            let prompt = pending.prompt;
            let accounts: Vec<Value> = prompt
                .accounts
                .iter()
                .map(|a| {
                    json!({
                        "user_name": a.user_name,
                        "user_display_name": a.user_display_name,
                        "source": source_name(&a.source),
                    })
                })
                .collect();
            json!({
                "kind": format!("{:?}", prompt.kind),
                "transport": format!("{:?}", prompt.transport),
                "rp_id": prompt.rp_id,
                "user_name": prompt.user_name,
                "accounts": accounts,
                "needs_pin": prompt.needs_pin,
            })
        });
        let status = fido.status();
        let last = lock(&self.fido).last_nfc_notice().map(notice_json);
        let credentials = fido.list_credentials();
        let device = credentials.iter().filter(|c| c.source == Source::Device).count();
        json!({
            "pending": pending,
            "device_credentials": device,
            "vault_credentials": credentials.len() - device,
            "pin_set": status.pin_set,
            "pin_unlocked": status.pin_unlocked,
            "nfc_enabled": status.nfc_enabled,
            "nfc_mode": status.nfc_mode,
            "nfc_mode_remaining_ms": u64::try_from(status.nfc_mode_remaining.as_millis()).unwrap_or(u64::MAX),
            "nfc_last": last,
            "nfc_field": field,
            "usb_mounted": status.usb_mounted,
            "test_approve": self.test_approve,
        })
    }
}

/// What NFC last did, for the state endpoint.
fn notice_json(notice: &NfcNotice) -> Value {
    match notice {
        NfcNotice::NeedsNfcMode { rp_id } => json!({ "kind": "needs_nfc_mode", "rp_id": rp_id }),
        NfcNotice::Done { operation, outcome, rp_id, account, client_chooses } => json!({
            "kind": "done",
            "operation": format!("{operation:?}"),
            "outcome": format!("{outcome:?}"),
            "rp_id": rp_id,
            "account": account,
            "client_chooses": client_chooses,
        }),
    }
}

fn source_name(source: &Source) -> &'static str {
    match source {
        Source::Device => "device",
        Source::Vault { .. } => "vault",
    }
}
