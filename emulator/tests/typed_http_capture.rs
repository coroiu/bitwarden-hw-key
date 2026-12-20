//! Proves the M2 output-seam observability deliverable this bead (`gty.5`)
//! exists for: text a `KeyboardOutput::type_text` call captures is visible
//! over HTTP via `GET /api/typed`, in order and byte-exact -- the typing
//! analog of `emulator/tests/headless_http_drive.rs`'s screenshot proof for
//! sync/rendering.
//!
//! Runs a real `emulator::desktop::SyncServer` (the same `tiny_http`
//! server `main.rs` starts in both run modes) end to end over a real TCP
//! socket, with a real `emulator::platform::SharedCapturingKeyboard` as the
//! `KeyboardOutput` -- nothing here is mocked at the HTTP layer.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bhk_core::platform::{HidLinkState, KeyboardOutput, OutputRequest, OutputRequestBody};
use emulator::desktop::{DesktopStorage, SyncServer};
use emulator::platform::{SharedCapturingKeyboard, TypedStep};

/// Sends a minimal HTTP/1.1 request over a raw socket and returns
/// `(status_code, body)`. Mirrors `headless_http_drive.rs`'s helper of the
/// same shape (no HTTP client crate exists in this workspace).
fn http_request(addr: SocketAddr, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect to the test SyncServer");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("set a read timeout");

    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    stream.write_all(&request).expect("write the request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the full response before the server closes the connection");

    let status_line_end = raw.iter().position(|&b| b == b'\r').expect("a status line ending in CRLF");
    let status_line = std::str::from_utf8(&raw[..status_line_end]).expect("status line is ASCII");
    let status: u16 = status_line.split_whitespace().nth(1).expect("status line has a code").parse().expect("status code is numeric");

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a well-formed HTTP response has a blank line after headers")
        + 4;

    (status, raw[header_end..].to_vec())
}

fn get(addr: SocketAddr, path: &str) -> (u16, Vec<u8>) {
    http_request(addr, "GET", path, b"")
}

fn spawn_server(server: SyncServer) {
    std::thread::spawn(move || loop {
        // The test process exiting (dropping the listener) is the only
        // expected way this ever stops; nothing to assert on in this
        // thread itself.
        if server.handle_request().is_err() {
            break;
        }
    });
}

#[test]
fn typed_text_captured_through_the_keyboard_sink_is_observable_over_http_in_order() {
    let storage_backend = Arc::new(Mutex::new(DesktopStorage::new().expect("open credential storage")));
    let mut server = SyncServer::new("127.0.0.1:0", storage_backend).expect("start SyncServer on an ephemeral port");
    let addr = server.local_addr();

    let mut keyboard = SharedCapturingKeyboard::new();
    server.set_typed_keyboard(keyboard.handle());
    spawn_server(server);

    // Before anything is typed, the endpoint returns an empty JSON array,
    // not a 404 -- a registered-but-empty sink and an unregistered sink are
    // different states (see the sibling 404 test below).
    let (status, body) = get(addr, "/api/typed");
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_slice::<Vec<TypedStep>>(&body).unwrap(), Vec::<TypedStep>::new());

    // Exercise the exact same call shape `bhk_core::run::run`'s
    // `Action::Emit` drain uses (`platform.keyboard().type_text(request)`)
    // -- see `core/src/run.rs`.
    assert!(keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("hunter2".to_string()) }));
    assert!(keyboard.type_text(OutputRequest { body: OutputRequestBody::TypeText("carol@example.com".to_string()) }));
    assert_eq!(keyboard.link_state(), HidLinkState::Connected);

    let (status, body) = get(addr, "/api/typed");
    assert_eq!(status, 200, "GET /api/typed did not succeed: {}", String::from_utf8_lossy(&body));
    let typed: Vec<TypedStep> = serde_json::from_slice(&body).expect("body is a JSON array of typed steps");
    assert_eq!(
        typed,
        vec![TypedStep::Type { text: "hunter2".to_string(), transport: "ble".to_string() }, TypedStep::Type { text: "carol@example.com".to_string(), transport: "ble".to_string() }],
        "captured text must be exact and ordered"
    );
}

#[test]
fn typed_is_a_404_when_no_keyboard_sink_is_registered() {
    // Guards against ever forgetting to wire `set_typed_keyboard` up (the
    // sibling regression `screenshot_is_a_404_when_no_headless_surface_is_registered`
    // in `headless_http_drive.rs` guards the same class of bug for
    // `/api/screenshot`).
    let storage_backend = Arc::new(Mutex::new(DesktopStorage::new().expect("open credential storage")));
    let server = SyncServer::new("127.0.0.1:0", storage_backend).expect("start SyncServer on an ephemeral port");
    let addr = server.local_addr();

    spawn_server(server);

    let (status, _body) = get(addr, "/api/typed");
    assert_eq!(status, 404);
}
