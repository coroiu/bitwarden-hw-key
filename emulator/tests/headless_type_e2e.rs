//! Headless end-to-end proof of M2 typing (bead `ai-bitwarden-hw-key-gty.6`)
//! -- the typing analog of `headless_http_drive.rs`'s screenshot proof for
//! sync/rendering and `typed_http_capture.rs`'s direct-sink proof for the
//! `GET /api/typed` observability seam. Where `typed_http_capture.rs`
//! calls `keyboard.type_text(...)` directly to prove the sink/endpoint
//! exist, this test proves the *whole path a real user session takes*
//! actually reaches that sink: a companion pushes a real credential over
//! `POST /api/sync` (CBOR), an agent drives the exact same `NavIntent`
//! sequence a rotary-encoder user would (Home -> Vault -> credential
//! detail -> a field's action menu -> "Type X") purely over HTTP, and the
//! resulting captured text is read back byte-exact and in order via
//! `GET /api/typed` -- no window, no hardware, nothing mocked at the HTTP
//! or `Platform` boundary.
//!
//! Runs a real `emulator::desktop::SyncServer` (the same `tiny_http`
//! server `main.rs` starts in both run modes) end to end over a real TCP
//! socket, driving a real `bhk_core::run::run` over a real `bhk_core::App`
//! through a real `emulator::platform::HttpInput` /
//! `emulator::platform::SharedHeadlessSurface` /
//! `emulator::platform::SharedCapturingKeyboard` triple and a real
//! `emulator::desktop::PushSyncSource` -- exactly the ingredients
//! `main.rs`'s headless mode assembles.
//!
//! # The verified `NavIntent` sequence
//!
//! With exactly one seeded credential (so "the selected row" and "the
//! selected item" are never ambiguous), starting from the app's `Home`
//! root screen:
//!
//! 1. `Activate` -- Home's default-focused row 0 ("Vault") pushes the
//!    credential list.
//! 2. `Activate` -- the list's default-focused row 0 (our one credential)
//!    pushes its detail view. `CredentialDetailView` defaults to focusing
//!    row 0, the item-level Autofill action (bead
//!    `ai-bitwarden-hw-key-gty.13`) -- see `credential_detail_view.rs`'s
//!    `detail_rows`, which always orders Autofill before every field.
//! 3. `Next` -- moves the detail view's internal focus off Autofill, onto
//!    USERNAME (see `available_fields`, which always orders USERNAME
//!    before PASSWORD).
//! 4. `Activate` -- opens the USERNAME field's action menu (its one row,
//!    "Type username", default-focused; see `field_action_menu_screen`).
//! 5. `Activate` -- runs "Type username": emits an `OutputRequest::TypeText`
//!    carrying the credential's username, which `run`'s `Action::Emit`
//!    drain forwards to `platform.keyboard().type_text()`.
//! 6. `Back` -- cancels back out of the (not-yet-auto-dismissing per bead
//!    `ai-bitwarden-hw-key-gty.7`) USERNAME menu to the detail view, focus
//!    still on USERNAME.
//! 7. `Next` -- moves the detail view's internal field focus from
//!    USERNAME to PASSWORD.
//! 8. `Activate` -- opens the PASSWORD field's action menu; per
//!    `field_action_menu_screen`, row 0 ("Reveal", the safe row) is
//!    default-focused, *not* "Type password".
//! 9. `Next` -- moves the PASSWORD menu's own selection from "Reveal"
//!    (row 0) to "Type password" (row 1).
//! 10. `Activate` -- runs "Type password": emits the credential's password.
//!
//! A sibling test below,
//! `autofill_types_username_tab_password_as_one_atomic_sequence_over_http`
//! (bead `ai-bitwarden-hw-key-gty.13`), instead stops at step 2 and
//! immediately `Activate`s the default-focused Autofill row, asserting the
//! single atomic `Sequence[Type(username), Key(Tab), Type(password)]` this
//! produces.
//!
//! This exact sequence is cross-checked against
//! `credential_detail_view.rs`'s `field_action_menu_tests` module (which
//! drives the same screens through a bare `Navigator`, without the HTTP/
//! `App`/run-loop layers this test adds) -- see in particular
//! `activating_the_username_field_opens_a_single_row_menu_that_types_the_username`
//! and `type_password_row_emits_the_live_password_value_read_at_activation_time`.
//! No `GET /api/screenshot` polling was needed to discover this sequence;
//! it was read directly off that module's existing `Navigator`-level
//! proof and confirmed by this test actually passing end to end.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bhk_core::{run, App, SyncSource};
use emulator::desktop::{DesktopStorage, PushSyncSource, SyncServer};
use emulator::platform::{FileStorage, HostPlatform, HttpInput, RecordingPowerControl, SharedCapturingKeyboard, SharedHeadlessSurface, TypedStep};
use push_protocol::{Credential, SyncRequest};
use uuid::Uuid;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 170;

/// Distinctive enough that a wrong-field mix-up (e.g. typing the password
/// where the username was expected) would be an obvious, unambiguous
/// assertion failure rather than a coincidental match.
const KNOWN_USERNAME: &str = "e2e-typist@example.com";
const KNOWN_PASSWORD: &str = "Correct-Horse-Battery-Staple-E2E";

/// Sends a minimal HTTP/1.1 request over a raw socket and returns
/// `(status_code, body)`. Identical helper (and rationale: no HTTP client
/// crate exists in this workspace) to `headless_http_drive.rs`'s and
/// `typed_http_capture.rs`'s copies of the same function.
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

fn post(addr: SocketAddr, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    http_request(addr, "POST", path, body)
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

/// Injects a `NavIntent` over `POST /api/input`, using the exact bare-
/// string wire form `bhk_core::input::NavIntent`'s derived `Deserialize`
/// expects for its unit variants (see `http_server.rs::handle_input`'s doc
/// comment) -- this test only ever needs `Activate`/`Next`/`Back`, never
/// the one tuple variant (`NextN`).
fn inject(addr: SocketAddr, intent: &str) {
    let body = format!("\"{intent}\"");
    let (status, response_body) = post(addr, "/api/input", body.as_bytes());
    assert_eq!(status, 200, "POST /api/input {intent:?} did not succeed: {}", String::from_utf8_lossy(&response_body));
}

/// Drives exactly one iteration of the real render loop -- enough for a
/// single `HttpInput::poll()` to drain whatever `inject` just queued,
/// `App::handle_input` to dispatch it, and (if it produced an
/// `Action::Emit`) `run`'s output drain to forward it to
/// `platform.keyboard().type_text()`. Mirrors `headless_http_drive.rs`'s
/// per-injection `run(...)` call.
fn drive_one_frame(platform: &mut HostPlatform<SharedHeadlessSurface, HttpInput>, app: &mut App, sync: &mut PushSyncSource) {
    let mut iterations = 0;
    // `idle_timeout: None`: this test is purely about NavIntent delivery
    // and output capture, not the idle/wake seam (already covered by
    // `idle_wake_headless_e2e.rs`).
    run(platform, app, sync, Duration::from_millis(0), None, None, || {
        iterations += 1;
        iterations <= 1
    });
}

/// Reads back the captured typed steps via `GET /api/typed`, in order.
fn typed(addr: SocketAddr) -> Vec<TypedStep> {
    let (status, body) = get(addr, "/api/typed");
    assert_eq!(status, 200, "GET /api/typed did not succeed: {}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).expect("body is a JSON array of typed steps")
}

fn known_credential() -> Credential {
    Credential {
        id: Uuid::new_v4(),
        name: "E2E Type Target".to_string(),
        username: KNOWN_USERNAME.to_string(),
        password: KNOWN_PASSWORD.to_string(),
        // Deliberately no uri/notes: `available_fields` then yields
        // exactly [Username, Password] (see `credential_detail_view.rs`),
        // so "the field after Username" is unambiguously Password with no
        // Website/Notes rows in between to miscount.
        uri: None,
        notes: None,
        passkeys: Vec::new(),
    }
}

#[test]
fn typing_a_synced_credentials_username_and_password_through_the_full_nav_path_is_captured_over_http() {
    // --- Assemble exactly what `main.rs`'s headless mode assembles, on
    // an ephemeral port. ---
    let storage_backend = Arc::new(Mutex::new(DesktopStorage::new().expect("open credential storage")));
    let mut server = SyncServer::new("127.0.0.1:0", storage_backend).expect("start SyncServer on an ephemeral port");
    let addr = server.local_addr();
    let credentials_ref = server.get_credentials_ref();
    let input_queue = server.get_input_queue_ref();

    let surface = SharedHeadlessSurface::new();
    server.set_screenshot_surface(surface.handle());

    let keyboard = SharedCapturingKeyboard::new();
    server.set_typed_keyboard(keyboard.handle());

    spawn_server(server);

    // --- Seed the known credential exactly as a real companion app would:
    // a real CBOR-encoded `SyncRequest` over a real `POST /api/sync`, not
    // a shortcut that pokes the shared `Vec` directly. ---
    let sync_request = SyncRequest { credentials: vec![known_credential()] };
    let mut cbor_body = Vec::new();
    ciborium::into_writer(&sync_request, &mut cbor_body).expect("CBOR-encode the seed SyncRequest");
    let (status, body) = post(addr, "/api/sync", &cbor_body);
    assert_eq!(status, 200, "POST /api/sync did not succeed: {}", String::from_utf8_lossy(&body));

    let mut sync_source = PushSyncSource::new(credentials_ref);
    let initial_items = sync_source.sync().expect("PushSyncSource::sync is Infallible");
    assert_eq!(initial_items.len(), 1, "the seeded credential must already be visible to the app's sync source");

    let kv_storage_path = std::env::temp_dir().join(format!("bhk-headless-type-e2e-test-{}.json", Uuid::new_v4()));
    let kv_storage = FileStorage::new(kv_storage_path).expect("open a temp kv store");
    let vault_storage_path = std::env::temp_dir().join(format!("bhk-headless-type-e2e-test-vault-{}.json", Uuid::new_v4()));
    let vault_storage = FileStorage::new(vault_storage_path).expect("open a temp vault store");
    let mut platform = HostPlatform::new(surface, HttpInput::new(input_queue), kv_storage, vault_storage, keyboard, RecordingPowerControl::new());
    let mut app = App::new(WIDTH, HEIGHT, initial_items);

    // Frame 0: initial render of the Home root screen (no input yet).
    drive_one_frame(&mut platform, &mut app, &mut sync_source);
    assert!(typed(addr).is_empty(), "nothing should be typed before any input is injected");

    // 1) Home -> Vault
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 2) Vault -> credential detail (Autofill focused by default, bead
    // ai-bitwarden-hw-key-gty.13)
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 3) Move focus off Autofill, onto USERNAME.
    inject(addr, "Next");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 4) USERNAME field -> its action menu ("Type username", its only row,
    // default-focused)
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 5) Run "Type username" -- emits the known username.
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    assert_eq!(
        typed(addr),
        vec![TypedStep::Type { text: KNOWN_USERNAME.to_string(), transport: "ble".to_string() }],
        "the USERNAME field's 'Type username' row must emit exactly the synced username"
    );

    // 6) Cancel back out of the USERNAME menu to the detail view.
    inject(addr, "Back");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 7) Move field focus from USERNAME to PASSWORD.
    inject(addr, "Next");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 8) PASSWORD field -> its action menu ("Reveal" row 0 default-focused,
    // "Type password" row 1).
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 9) Move the menu's own selection onto "Type password".
    inject(addr, "Next");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 10) Run "Type password" -- emits the known password.
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    assert_eq!(
        typed(addr),
        vec![TypedStep::Type { text: KNOWN_USERNAME.to_string(), transport: "ble".to_string() }, TypedStep::Type { text: KNOWN_PASSWORD.to_string(), transport: "ble".to_string() }],
        "both the username and password must have been captured, in emission order, byte-exact"
    );
}

/// The Autofill counterpart to the per-field test above (bead
/// `ai-bitwarden-hw-key-gty.13`): from the same detail-view entry point,
/// stops at step 2 (Autofill focused by default) and immediately
/// `Activate`s it, asserting the single atomic
/// `Sequence[Type(username), Key(Tab), Type(password)]` this produces --
/// not three separate menu trips.
#[test]
fn autofill_types_username_tab_password_as_one_atomic_sequence_over_http() {
    let storage_backend = Arc::new(Mutex::new(DesktopStorage::new().expect("open credential storage")));
    let mut server = SyncServer::new("127.0.0.1:0", storage_backend).expect("start SyncServer on an ephemeral port");
    let addr = server.local_addr();
    let credentials_ref = server.get_credentials_ref();
    let input_queue = server.get_input_queue_ref();

    let surface = SharedHeadlessSurface::new();
    server.set_screenshot_surface(surface.handle());

    let keyboard = SharedCapturingKeyboard::new();
    server.set_typed_keyboard(keyboard.handle());

    spawn_server(server);

    let sync_request = SyncRequest { credentials: vec![known_credential()] };
    let mut cbor_body = Vec::new();
    ciborium::into_writer(&sync_request, &mut cbor_body).expect("CBOR-encode the seed SyncRequest");
    let (status, body) = post(addr, "/api/sync", &cbor_body);
    assert_eq!(status, 200, "POST /api/sync did not succeed: {}", String::from_utf8_lossy(&body));

    let mut sync_source = PushSyncSource::new(credentials_ref);
    let initial_items = sync_source.sync().expect("PushSyncSource::sync is Infallible");
    assert_eq!(initial_items.len(), 1, "the seeded credential must already be visible to the app's sync source");

    let kv_storage_path = std::env::temp_dir().join(format!("bhk-headless-autofill-e2e-test-{}.json", Uuid::new_v4()));
    let kv_storage = FileStorage::new(kv_storage_path).expect("open a temp kv store");
    let vault_storage_path = std::env::temp_dir().join(format!("bhk-headless-autofill-e2e-test-vault-{}.json", Uuid::new_v4()));
    let vault_storage = FileStorage::new(vault_storage_path).expect("open a temp vault store");
    let mut platform = HostPlatform::new(surface, HttpInput::new(input_queue), kv_storage, vault_storage, keyboard, RecordingPowerControl::new());
    let mut app = App::new(WIDTH, HEIGHT, initial_items);

    // Frame 0: initial render of the Home root screen (no input yet).
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 1) Home -> Vault
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 2) Vault -> credential detail (Autofill focused by default)
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    // 3) Run Autofill -- one atomic Sequence, no menu trip.
    inject(addr, "Activate");
    drive_one_frame(&mut platform, &mut app, &mut sync_source);

    assert_eq!(
        typed(addr),
        vec![
            TypedStep::Type { text: KNOWN_USERNAME.to_string(), transport: "ble".to_string() },
            TypedStep::Key { key: "Tab".to_string(), transport: "ble".to_string() },
            TypedStep::Type { text: KNOWN_PASSWORD.to_string(), transport: "ble".to_string() },
        ],
        "Autofill must emit exactly one Sequence[Type(username), Key(Tab), Type(password)] over the real HTTP/App/run-loop path"
    );
}
