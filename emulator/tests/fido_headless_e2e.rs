//! The security key, end to end through the real `desktop` binary (bead
//! `ai-bitwarden-hw-key-qqo.22`): `makeCredential` over `CTAPHID`/TCP and over
//! NFC two-tap, watched through `/api/screenshot` and answered through
//! `/api/fido/decision`.
//!
//! The binary runs in a temporary directory, so its `./data` is throwaway, and
//! on free ports.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fido_core::nfc::AID;
use fido_core::test_client::{hid_messages, hid_packets, verify_attestation, HidMessage, MakeCredentialRequest};
use push_protocol::{Credential, Passkey, SyncRequest};
use serde_json::Value;

const CMD_INIT: u8 = 0x06;
const CMD_CBOR: u8 = 0x10;
const CMD_KEEPALIVE: u8 = 0x3B;
const BROADCAST_CID: u32 = 0xFFFF_FFFF;
const TIMEOUT: Duration = Duration::from_secs(10);

struct Emulator {
    child: Child,
    dir: PathBuf,
    http: SocketAddr,
    ctaphid: SocketAddr,
}

impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Emulator {
    fn start(extra: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!("bhk-fido-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create a temp dir");
        let mut child = Command::new(env!("CARGO_BIN_EXE_desktop"))
            .args(["--headless", "--http-addr", "127.0.0.1:0", "--ctaphid-addr", "127.0.0.1:0"])
            .args(extra)
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the desktop binary");

        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (sender, lines) = std::sync::mpsc::channel();
        // Keeps draining, so the emulator never blocks on a full pipe.
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        let (mut http, mut ctaphid) = (None, None);
        while http.is_none() || ctaphid.is_none() {
            let line = lines.recv_timeout(TIMEOUT).expect("the emulator prints its addresses");
            if let Some(addr) = line.strip_prefix("HTTP server running on http://") {
                http = Some(addr.parse().expect("an address"));
            }
            if let Some(addr) = line.strip_prefix("CTAPHID listening on ") {
                ctaphid = Some(addr.parse().expect("an address"));
            }
        }
        Self { child, dir, http: http.unwrap(), ctaphid: ctaphid.unwrap() }
    }

    fn request(&self, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(self.http).expect("connect to the emulator");
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        stream.write_all(&request).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("a response");
        let status = std::str::from_utf8(&raw[9..12]).unwrap().parse().expect("a status code");
        let body_at = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("headers end") + 4;
        (status, raw[body_at..].to_vec())
    }

    fn ok(&self, method: &str, path: &str, body: &[u8]) -> Vec<u8> {
        let (status, response) = self.request(method, path, body);
        assert_eq!(status, 200, "{method} {path}: {}", String::from_utf8_lossy(&response));
        response
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&self.ok("GET", "/api/fido/state", b"")).expect("JSON")
    }

    /// The first screenshot the predicate accepts.
    fn screenshot_where(&self, accept: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let start = Instant::now();
        loop {
            let (status, png) = self.request("GET", "/api/screenshot", b"");
            if status == 200 && accept(&png) {
                return png;
            }
            assert!(start.elapsed() < TIMEOUT, "the screen never became what was expected");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn approve(&self) {
        self.ok("POST", "/api/fido/decision", br#"{"decision":"approve"}"#);
    }

    fn apdu(&self, command: &[u8]) -> Vec<u8> {
        self.ok("POST", "/api/nfc/apdu", command)
    }

    /// One tap: field on, `SELECT`, the chained request and every response
    /// frame. Returns the response data and the final status word.
    fn tap(&self, ctap: &[u8]) -> (Vec<u8>, [u8; 2]) {
        self.ok("POST", "/api/nfc/field", b"on");
        let select = [&[0x00, 0xA4, 0x04, 0x00, 8][..], &AID, &[0]].concat();
        assert_eq!(self.apdu(&select), b"FIDO_2_0\x90\x00");

        let mut chunks = ctap.chunks(100).peekable();
        let mut response = Vec::new();
        while let Some(chunk) = chunks.next() {
            let cla = if chunks.peek().is_some() { 0x90 } else { 0x80 };
            let header = [cla, 0x10, 0x00, 0x00, u8::try_from(chunk.len()).unwrap()];
            response = self.apdu(&[&header[..], chunk, &[0]].concat());
        }
        let mut data = Vec::new();
        loop {
            let status = [response[response.len() - 2], response[response.len() - 1]];
            data.extend_from_slice(&response[..response.len() - 2]);
            if status[0] != 0x61 {
                return (data, status);
            }
            response = self.apdu(&[0x00, 0xC0, 0x00, 0x00, 0x00]);
        }
    }
}

/// Sends one message and reads the next one that is not a keepalive.
fn hid_send(stream: &mut TcpStream, cid: u32, command: u8, payload: &[u8]) {
    for packet in hid_packets(cid, command, payload) {
        stream.write_all(&packet).expect("send a report");
    }
}

fn hid_receive(stream: &mut TcpStream) -> HidMessage {
    loop {
        let mut reports = vec![[0; 64]];
        stream.read_exact(&mut reports[0]).expect("a report");
        let len = usize::from(u16::from_be_bytes([reports[0][5], reports[0][6]]));
        for _ in 0..len.saturating_sub(57).div_ceil(59) {
            let mut report = [0; 64];
            stream.read_exact(&mut report).expect("a continuation");
            reports.push(report);
        }
        let message = hid_messages(&reports).remove(0);
        if message.command != CMD_KEEPALIVE {
            return message;
        }
    }
}

fn vault_credential() -> Credential {
    Credential {
        id: uuid::Uuid::new_v4(),
        name: "Vault site".to_string(),
        username: "user@example.com".to_string(),
        password: "hunter2".to_string(),
        uri: None,
        notes: None,
        passkeys: vec![Passkey {
            credential_id: vec![7; 16],
            rp_id: "vault.example".to_string(),
            user_handle: vec![1],
            user_name: None,
            user_display_name: None,
            rp_name: None,
            private_key: vec![3; 32],
            discoverable: true,
            counter: 0,
            creation_date: None,
        }],
    }
}

#[test]
fn make_credential_over_usb_and_nfc_is_prompted_approved_and_attested() {
    let emulator = Emulator::start(&["--fido-test-approve"]);
    let home = emulator.screenshot_where(|_| true);
    assert_eq!(emulator.state()["pending"], Value::Null);

    // USB
    let mut stream = TcpStream::connect(emulator.ctaphid).expect("connect CTAPHID");
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    hid_send(&mut stream, BROADCAST_CID, CMD_INIT, &[7; 8]);
    let cid = u32::from_be_bytes(hid_receive(&mut stream).payload[8..12].try_into().unwrap());

    let request = MakeCredentialRequest::new("usb.example", &[1]);
    hid_send(&mut stream, cid, CMD_CBOR, &request.to_bytes());
    emulator.screenshot_where(|png| png != home);
    let state = emulator.state();
    assert_eq!(state["pending"]["kind"], "Register");
    assert_eq!(state["pending"]["rp_id"], "usb.example");
    assert_eq!(state["usb_mounted"], true);

    emulator.approve();
    let response = hid_receive(&mut stream);
    assert_eq!((response.cid, response.command), (cid, CMD_CBOR));
    let _ = verify_attestation(&response.payload, &request);
    emulator.screenshot_where(|png| png == home);
    assert_eq!(emulator.state()["device_credentials"], 1);

    // NFC: the first tap is refused and only raises the prompt.
    let request = MakeCredentialRequest::new("nfc.example", &[2]);
    let (data, status) = emulator.tap(&request.to_bytes());
    assert_eq!((data, status), (vec![0x27], [0x90, 0x00]));
    emulator.ok("POST", "/api/nfc/field", b"off");
    emulator.screenshot_where(|png| png != home);
    assert_eq!(emulator.state()["pending"]["arm_only"], true);

    emulator.approve();
    assert_eq!(emulator.state()["nfc_armed"], true);
    let (data, status) = emulator.tap(&request.to_bytes());
    assert_eq!(status, [0x90, 0x00]);
    let _ = verify_attestation(&data, &request);
    assert_eq!(emulator.state()["device_credentials"], 2);
    assert!(emulator.dir.join("data/fido.json").exists());

    // A synced vault passkey reaches the same authenticator.
    let mut sync = Vec::new();
    ciborium::into_writer(&SyncRequest { credentials: vec![vault_credential()] }, &mut sync).unwrap();
    emulator.ok("POST", "/api/sync", &sync);
    let start = Instant::now();
    while emulator.state()["vault_credentials"] != 1 {
        assert!(start.elapsed() < TIMEOUT, "the vault passkey never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn without_the_flag_decisions_are_refused_and_a_disconnect_withdraws_the_prompt() {
    let emulator = Emulator::start(&[]);
    let home = emulator.screenshot_where(|_| true);

    let mut stream = TcpStream::connect(emulator.ctaphid).expect("connect CTAPHID");
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    hid_send(&mut stream, BROADCAST_CID, CMD_INIT, &[7; 8]);
    let cid = u32::from_be_bytes(hid_receive(&mut stream).payload[8..12].try_into().unwrap());
    hid_send(&mut stream, cid, CMD_CBOR, &MakeCredentialRequest::new("usb.example", &[1]).to_bytes());
    emulator.screenshot_where(|png| png != home);

    let (status, _) = emulator.request("POST", "/api/fido/decision", br#"{"decision":"approve"}"#);
    assert_eq!(status, 403);
    assert_eq!(emulator.state()["pending"]["rp_id"], "usb.example");
    let (status, _) = emulator.request("POST", "/api/nfc/apdu", &[0x00, 0xA4, 0x04, 0x00]);
    assert_eq!(status, 409, "no field");

    drop(stream);
    emulator.screenshot_where(|png| png == home);
    assert_eq!(emulator.state()["pending"], Value::Null);
}
