use crate::desktop::{DesktopStorage, PushSyncSource};
use crate::platform::SimulatedBattery;
use crate::fido::{FidoEndpoints, Rejection};
use crate::loopback;
use crate::platform::{CapturingKeyboard, HeadlessSurface};
use bhk_core::input::NavIntent;
use push_protocol::{Credential, SyncRequest, SyncResponse};
use std::collections::VecDeque;
use std::error::Error;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method, Response, Server, StatusCode};

/// The security key endpoints, see `crate::fido::FidoEndpoints`.
const FIDO_ROUTES: [&str; 5] =
    ["/api/nfc/field", "/api/nfc/apdu", "/api/nfc/mode", "/api/fido/decision", "/api/fido/state"];

/// Refuses what a web page could send. Missing CORS headers would not do: a
/// "simple" cross-origin POST takes effect even though its response is hidden.
///
/// The security key endpoints serve no browser at all: any `Origin` is
/// refused, and so is a `Host` other than this machine (DNS rebinding). The
/// endpoints that change the vault or drive the UI also accept pages served
/// from this machine (the Web Vault dev server).
fn is_forbidden(request: &tiny_http::Request) -> bool {
    let values = |name: &'static str| {
        request.headers().iter().filter(move |h| h.field.equiv(name)).map(|h| h.value.as_str())
    };
    if FIDO_ROUTES.contains(&request.url()) {
        let mut hosts = values("Host").peekable();
        return values("Origin").next().is_some()
            || hosts.peek().is_none()
            || !hosts.all(loopback::is_loopback_host);
    }
    matches!(request.url(), "/api/sync" | "/api/clear" | "/api/input" | "/api/button" | "/api/nfc/key" | "/api/keyboard/links" | "/api/battery")
        && !values("Origin").all(loopback::is_loopback_origin)
}

#[derive(serde::Deserialize)]
struct BatterySetting {
    percent: u8,
    #[serde(default)]
    external_power: bool,
    #[serde(default)]
    charging: bool,
}

pub struct SyncServer {
    server: Server,
    credentials: Arc<Mutex<Vec<Credential>>>,
    storage: Arc<Mutex<DesktopStorage>>,
    should_shutdown: Arc<AtomicBool>,
    /// Fed by `POST /api/input` (W5), drained by a headless
    /// `emulator::platform::HttpInput` on every render-loop poll. See
    /// `.planning/decisions/2026-08-11-three-mode-testability.md`.
    input_queue: Arc<Mutex<VecDeque<NavIntent>>>,
    /// The select button's level, set by `POST /api/button`.
    button: Arc<AtomicBool>,
    /// The extra (NFC) button, set by `POST /api/nfc/key`, taken by the input.
    extra_key: Arc<AtomicBool>,
    /// The `HeadlessSurface` `GET /api/screenshot` reads from, if any.
    /// `None` in windowed mode (there is no `HeadlessSurface` to read);
    /// set via `set_screenshot_surface` before the server starts handling
    /// requests in headless mode. See `emulator::platform::headless_surface::SharedHeadlessSurface`.
    screenshot_surface: Option<Arc<Mutex<HeadlessSurface>>>,
    /// The `CapturingKeyboard` `GET /api/typed` reads from, if any. Set via
    /// `set_typed_keyboard` before the server starts handling requests —
    /// `main.rs` registers it in both run modes (unlike
    /// `screenshot_surface`, which only exists headless), since the
    /// `KeyboardOutput` capability is a `SharedCapturingKeyboard` in both.
    /// See `emulator::platform::keyboard::SharedCapturingKeyboard`.
    typed_keyboard: Option<Arc<Mutex<CapturingKeyboard>>>,
    /// Serves `/api/nfc/*` and `/api/fido/*`; 404 without it.
    fido: Option<FidoEndpoints>,
    /// Set by `POST /api/battery`; 404 without it.
    battery: Option<SimulatedBattery>,
}

impl SyncServer {
    pub fn new(addr: &str, storage: Arc<Mutex<DesktopStorage>>) -> Result<Self, Box<dyn Error>> {
        let server = Server::http(&loopback::resolve(addr)?[..]).map_err(|e| format!("Failed to start server: {}", e))?;

        // Load existing credentials from storage
        let loaded_creds = storage
            .lock()
            .unwrap()
            .load()
            .unwrap_or_else(|e| {
                eprintln!("Failed to load credentials: {}", e);
                Vec::new()
            });

        Ok(Self {
            server,
            credentials: Arc::new(Mutex::new(loaded_creds)),
            storage,
            should_shutdown: Arc::new(AtomicBool::new(false)),
            input_queue: Arc::new(Mutex::new(VecDeque::new())),
            button: Arc::default(),
            extra_key: Arc::default(),
            screenshot_surface: None,
            typed_keyboard: None,
            fido: None,
            battery: None,
        })
    }

    pub fn get_credentials_ref(&self) -> Arc<Mutex<Vec<Credential>>> {
        self.credentials.clone()
    }

    /// The app's view of the pushed credentials. Clearing it also deletes
    /// the saved copy `new` loads.
    #[must_use]
    pub fn sync_source(&self) -> PushSyncSource {
        PushSyncSource::with_store(self.credentials.clone(), self.storage.clone())
    }

    /// Overwrites the shared credential handle with `credentials`, but
    /// only if it's currently empty. Added for bead
    /// `ai-bitwarden-hw-key-dh9`: `main.rs` calls this right after
    /// construction, seeding from `bhk_core::vault_persistence`'s
    /// generic `Storage`-trait persistence -- but `new` above already
    /// loads the pre-existing `DesktopStorage`/`credentials.json` dev-aid
    /// persistence path, which predates `vault_persistence` and stays in
    /// place unchanged. This is a one-time migration-style fallback, not
    /// a merge of two sources of truth: `DesktopStorage`'s own load
    /// always wins when it has data (that's already-live data from the
    /// pre-existing path); this only fills in the first time
    /// `vault_persistence`'s key exists but `credentials.json` doesn't
    /// (or is empty). Every push after that keeps both persistence paths
    /// converged (both are updated on every successful sync -- see
    /// `handle_sync` below for the legacy path, `bhk_core::run::run`'s
    /// vault-persistence hook for the new one), so this fallback only
    /// ever matters once, at most.
    pub fn seed_if_empty(&self, credentials: Vec<Credential>) {
        let mut creds = self.credentials.lock().unwrap();
        if creds.is_empty() {
            *creds = credentials;
        }
    }

    pub fn get_shutdown_signal(&self) -> Arc<AtomicBool> {
        self.should_shutdown.clone()
    }

    /// Hands out the shared queue `POST /api/input` enqueues `NavIntent`s
    /// into. A headless `emulator::platform::HttpInput` holds the other
    /// end, draining it on every `InputSource::poll()` — that's what
    /// actually gets an injected intent to the running `App` (see
    /// `bhk_core::run::run`'s loop; no changes to that loop were needed).
    #[must_use]
    pub fn get_input_queue_ref(&self) -> Arc<Mutex<VecDeque<NavIntent>>> {
        self.input_queue.clone()
    }

    /// The press `POST /api/nfc/key` sets, for `HttpInput::with_extra_key`.
    pub fn get_extra_key_ref(&self) -> Arc<AtomicBool> {
        self.extra_key.clone()
    }

    /// The level `POST /api/button` sets, for `HttpInput::with_button`.
    pub fn get_button_ref(&self) -> Arc<AtomicBool> {
        self.button.clone()
    }

    /// Registers the `HeadlessSurface` handle `GET /api/screenshot` reads
    /// from. Only meaningful in headless mode; windowed mode never calls
    /// this, so `/api/screenshot` responds 404 there. Must be called
    /// before the server starts handling requests (i.e. before moving the
    /// `SyncServer` into its request-loop thread) — there is no
    /// synchronization protecting concurrent calls to this method itself.
    pub fn set_screenshot_surface(&mut self, surface: Arc<Mutex<HeadlessSurface>>) {
        self.screenshot_surface = Some(surface);
    }

    /// Registers the `CapturingKeyboard` handle `GET /api/typed` reads
    /// from — the M2 analog of `set_screenshot_surface` above. Unlike that
    /// method, this is meaningful in *both* run modes (there is no
    /// windowed-only keyboard sink; see `emulator::platform::HostPlatform`'s
    /// single `Keyboard` field), so `main.rs` calls this unconditionally.
    /// Same single-threaded-registration caveat as `set_screenshot_surface`:
    /// call before moving the `SyncServer` into its request-loop thread.
    pub fn set_typed_keyboard(&mut self, keyboard: Arc<Mutex<CapturingKeyboard>>) {
        self.typed_keyboard = Some(keyboard);
    }

    /// Registers the battery `POST /api/battery` changes.
    pub fn set_battery(&mut self, battery: SimulatedBattery) {
        self.battery = Some(battery);
    }

    /// Registers the security key endpoints. Call before moving the server
    /// into its request-loop thread.
    pub fn set_fido(&mut self, fido: FidoEndpoints) {
        self.fido = Some(fido);
    }

    /// The address the server actually bound to. Useful when binding to
    /// port 0 (an ephemeral port), e.g. in tests that don't want to
    /// hardcode/collide on 8080.
    ///
    /// # Panics
    ///
    /// Panics if the underlying listener isn't a TCP socket (`tiny_http`
    /// also supports Unix sockets, which this project never binds to —
    /// `new` is always called with an `ip:port` string).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.server.server_addr().to_ip().expect("SyncServer always binds a TCP address, never a Unix socket")
    }

    pub fn handle_request(&self) -> Result<(), Box<dyn Error>> {
        let request = self.server.recv()?;

        if is_forbidden(&request) {
            return request
                .respond(Response::from_string("Forbidden").with_status_code(StatusCode(403)))
                .map_err(Into::into);
        }

        match (request.method(), request.url()) {
            (&Method::Post, "/api/sync") => self.handle_sync(request),
            (&Method::Get, "/api/status") => self.handle_status(request),
            (&Method::Post, "/api/clear") => self.handle_clear(request),
            (&Method::Post, "/api/input") => self.handle_input(request),
            (&Method::Post, "/api/button") => self.handle_button(request),
            (&Method::Post, "/api/nfc/key") => self.handle_extra_key(request),
            (&Method::Get, "/api/screenshot") => self.handle_screenshot(request),
            (&Method::Get, "/api/typed") => self.handle_typed(request),
            (&Method::Post | &Method::Get, "/api/keyboard/links") => self.handle_keyboard_links(request),
            (&Method::Post, "/api/battery") => self.handle_battery(request),
            (&Method::Post, "/api/shutdown") => self.handle_shutdown(request),
            (_, url) if FIDO_ROUTES.contains(&url) => self.handle_fido(request),
            _ => request
                .respond(Response::from_string("Not Found").with_status_code(StatusCode(404)))
                .map_err(|e| e.into()),
        }
    }

    /// The security key endpoints (bead `ai-bitwarden-hw-key-qqo.22`).
    /// `is_forbidden` has already turned web pages away.
    fn handle_fido(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        /// Far above any short APDU or decision.
        const MAX_BODY: u64 = 1024;
        let Some(fido) = &self.fido else {
            return request
                .respond(Response::from_string("No security key registered").with_status_code(StatusCode(404)))
                .map_err(Into::into);
        };
        let mut body = Vec::new();
        request.as_reader().take(MAX_BODY).read_to_end(&mut body)?;

        let json = |value: serde_json::Value| (value.to_string().into_bytes(), "application/json");
        let reply: Result<(Vec<u8>, &str), Rejection> = match (request.method(), request.url()) {
            (&Method::Post, "/api/nfc/field") => fido.set_field(&body).map(json),
            (&Method::Post, "/api/nfc/apdu") => fido.apdu(&body).map(|r| (r, "application/octet-stream")),
            (&Method::Post, "/api/nfc/mode") => fido.nfc_mode(&body).map(json),
            (&Method::Post, "/api/fido/decision") => fido.decide(&body).map(json),
            (&Method::Get, "/api/fido/state") => Ok(json(fido.state())),
            _ => Err((405, "Method Not Allowed".to_string())),
        };
        match reply {
            Ok((data, content_type)) => {
                let header = format!("Content-Type: {content_type}").parse::<Header>().unwrap();
                request.respond(Response::from_data(data).with_header(header))
            }
            Err((status, message)) => request.respond(Response::from_string(message).with_status_code(StatusCode(status))),
        }
        .map_err(Into::into)
    }

    fn handle_sync(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        // Parse CBOR body
        let sync_req: SyncRequest = ciborium::from_reader(request.as_reader())?;

        let total_bytes = request.body_length().unwrap_or(0);

        // Store credentials in memory
        let mut creds = self.credentials.lock().unwrap();
        *creds = sync_req.credentials;
        let synced = creds.len();

        // Persist to storage
        self.storage
            .lock()
            .unwrap()
            .save(&creds)
            .map_err(|e| format!("Failed to save credentials: {}", e))?;

        drop(creds);

        // Respond with JSON
        let response = SyncResponse {
            status: "success".to_string(),
            synced,
            total_bytes,
        };
        let json = serde_json::to_string(&response)?;

        request
            .respond(
                Response::from_string(json)
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(|e| e.into())
    }

    fn handle_status(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let creds = self.credentials.lock().unwrap();
        let count = creds.len();
        drop(creds);

        let status = serde_json::json!({
            "status": "running",
            "credential_count": count,
        });

        request
            .respond(
                Response::from_string(status.to_string())
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(|e| e.into())
    }

    fn handle_clear(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        // Clear credentials in memory
        let mut creds = self.credentials.lock().unwrap();
        creds.clear();
        drop(creds);

        // Clear storage file
        self.storage
            .lock()
            .unwrap()
            .clear()
            .map_err(|e| format!("Failed to clear storage: {}", e))?;

        let response = serde_json::json!({
            "status": "success",
            "message": "Credentials cleared",
        });

        request
            .respond(
                Response::from_string(response.to_string())
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(|e| e.into())
    }

    /// `POST /api/battery`: `{"percent":10,"external_power":true,"charging":true}`
    /// sets the simulated battery.
    fn handle_battery(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let status = match &self.battery {
            Some(battery) => {
                let setting: BatterySetting = serde_json::from_reader(request.as_reader())?;
                battery.set(setting.percent, setting.external_power, setting.charging);
                200
            }
            None => 404,
        };
        request.respond(Response::empty(status)).map_err(Into::into)
    }

    /// `POST /api/nfc/key`: one press of the extra button (the T-Embed's side
    /// key): Back on every screen but the home menu, NFC mode there. Headless
    /// mode only takes effect, like `POST /api/input`.
    fn handle_extra_key(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        self.extra_key.store(true, Ordering::Relaxed);
        request.respond(Response::empty(200)).map_err(Into::into)
    }

    /// `POST /api/button`: body `"down"` or `"up"`, the select button's
    /// level, for hold-to-confirm screens. It sends no intent of its own; a
    /// press or long press is still `POST /api/input`.
    fn handle_button(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let level: String = serde_json::from_reader(request.as_reader())?;
        let status = match level.as_str() {
            "down" => {
                self.button.store(true, Ordering::Relaxed);
                200
            }
            "up" => {
                self.button.store(false, Ordering::Relaxed);
                200
            }
            _ => 400,
        };
        request.respond(Response::empty(status)).map_err(Into::into)
    }

    /// `POST /api/input`: enqueues a `NavIntent` for a headless
    /// `HttpInput` to drain on its next poll — the agent-drivable input
    /// half of the headless testability protocol (see
    /// `.planning/decisions/2026-08-11-three-mode-testability.md`). Body
    /// is the JSON form of `bhk_core::input::NavIntent`'s derived
    /// `Deserialize`: a bare string for the unit variants (e.g. `"Next"`,
    /// `"Prev"`, `"Activate"`, `"Back"`) or `{"NextN":5}` for the one
    /// tuple variant.
    fn handle_input(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let intent: NavIntent = serde_json::from_reader(request.as_reader())?;
        self.input_queue.lock().unwrap().push_back(intent);

        let response = serde_json::json!({
            "status": "success",
            "queued": format!("{intent:?}"),
        });

        request
            .respond(
                Response::from_string(response.to_string())
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(Into::into)
    }

    /// `GET /api/screenshot`: PNG-encodes the framebuffer most recently
    /// flushed to the registered `HeadlessSurface` (see
    /// `set_screenshot_surface`) — the observable half of the headless
    /// testability protocol, paired with `handle_input` above. Responds
    /// 404 if no surface is registered (not running headless) and 503 if
    /// a surface is registered but nothing has been rendered yet.
    fn handle_screenshot(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let Some(surface) = &self.screenshot_surface else {
            return request
                .respond(
                    Response::from_string("Screenshot unavailable: not running in headless mode")
                        .with_status_code(StatusCode(404)),
                )
                .map_err(Into::into);
        };

        match surface.lock().unwrap().encode_png() {
            Some(png_bytes) => request
                .respond(
                    Response::from_data(png_bytes)
                        .with_header("Content-Type: image/png".parse::<Header>().unwrap()),
                )
                .map_err(Into::into),
            None => request
                .respond(Response::from_string("No frame rendered yet").with_status_code(StatusCode(503)))
                .map_err(Into::into),
        }
    }

    /// `GET /api/typed`: returns, as a JSON array of
    /// `emulator::platform::TypedStep` (`{"kind":"Type","text":"..."}` /
    /// `{"kind":"Key","key":"Tab"}`), every step captured so far by the
    /// registered `CapturingKeyboard` (see `set_typed_keyboard`), in the
    /// order it was typed — the M2 analog of `GET /api/screenshot` for
    /// sync, and the headless assertion point beads
    /// `ai-bitwarden-hw-key-gty.6`/`gty.13`'s e2e tests check against (a
    /// plain per-field `TypeText` becomes one `Type` step; an Autofill
    /// `Sequence` becomes several, e.g. `Type`/`Key`/`Type`). Responds 404
    /// if no sink is registered (should not happen in practice — `main.rs`
    /// registers one in both run modes — but tests exercise the case where
    /// it wasn't wired up, exactly as `handle_screenshot` does for its own
    /// surface).
    ///
    /// Deliberately exact-bytes, not redacted: this is a test-only,
    /// in-memory, localhost-only capture buffer (see this module's own
    /// `emulator::platform::keyboard` doc comment on plaintext lifetime),
    /// not a general logging surface — redaction happens on the *console*
    /// echo, not here.
    fn handle_typed(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let Some(keyboard) = &self.typed_keyboard else {
            return request
                .respond(
                    Response::from_string("Typed capture unavailable: no keyboard sink registered")
                        .with_status_code(StatusCode(404)),
                )
                .map_err(Into::into);
        };

        let captured = keyboard.lock().unwrap().captured().to_vec();
        let json = serde_json::to_string(&captured)?;

        request
            .respond(
                Response::from_string(json)
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(Into::into)
    }

    /// `POST /api/keyboard/links`: sets the simulated USB/BLE links (test
    /// mode), body `{"usb_mounted":bool,"usb_suspended":bool,"ble":
    /// "connected"|"disconnected"|"pairing"|"unavailable",
    /// "drop_after_reports":n}` (all optional). `GET` reads them back plus
    /// the aborted-request count.
    fn handle_keyboard_links(&self, mut request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        let Some(keyboard) = &self.typed_keyboard else {
            return request
                .respond(Response::from_string("no keyboard sink registered").with_status_code(StatusCode(404)))
                .map_err(Into::into);
        };
        if request.method() == &Method::Post {
            let links: crate::platform::KeyboardLinks = match serde_json::from_reader(request.as_reader()) {
                Ok(links) => links,
                Err(_) => return request.respond(Response::empty(400)).map_err(Into::into),
            };
            keyboard.lock().unwrap().set_links(links);
        }
        let guard = keyboard.lock().unwrap();
        let body = serde_json::json!({ "links": guard.links(), "aborted": guard.aborted() });
        drop(guard);
        request
            .respond(
                Response::from_string(body.to_string())
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap()),
            )
            .map_err(Into::into)
    }

    fn handle_shutdown(&self, request: tiny_http::Request) -> Result<(), Box<dyn Error>> {
        // Signal shutdown
        self.should_shutdown.store(true, Ordering::Relaxed);

        let response = serde_json::json!({
            "status": "success",
            "message": "Shutting down emulator",
        });

        request
            .respond(
                Response::from_string(response.to_string())
                    .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                    .with_header(
                        "Access-Control-Allow-Origin: http://localhost:4200"
                            .parse::<Header>()
                            .unwrap(),
                    ),
            )
            .map_err(|e| e.into())
    }

    pub fn get_credentials(&self) -> Vec<Credential> {
        self.credentials.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(name: &str) -> Credential {
        Credential {
            id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            username: "user@example.com".to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }
    }

    /// Both `seed_if_empty` behaviors in a single, sequential test rather
    /// than two independent `#[test]` functions: `DesktopStorage::new()`
    /// always resolves to the fixed, shared `./data/credentials.json`
    /// (the same file `emulator/tests/*.rs`'s integration tests already
    /// use), and `cargo test` runs `#[test]` functions within one binary
    /// concurrently by default -- two tests each clearing/seeding that
    /// one shared file would be racy. One sequential test with an
    /// explicit clear at the end avoids that entirely.
    #[test]
    fn seed_if_empty_fills_in_only_when_legacy_storage_had_nothing() {
        let storage = Arc::new(Mutex::new(DesktopStorage::new().expect("open credential storage")));
        // Clean slate: a prior manual `cargo run --bin desktop` session
        // may have left real credentials in the shared file.
        storage.lock().unwrap().clear().expect("clear legacy storage");

        let empty_server =
            SyncServer::new("127.0.0.1:0", storage.clone()).expect("start SyncServer on an ephemeral port");
        assert!(empty_server.get_credentials().is_empty(), "premise: legacy storage had nothing to load");

        empty_server.seed_if_empty(vec![credential("Persisted")]);
        let creds = empty_server.get_credentials();
        assert_eq!(creds.len(), 1);
        assert_eq!(creds[0].name, "Persisted");
        drop(empty_server);

        // Now the "legacy storage already had data" branch: a fresh
        // `SyncServer` over the SAME (still-shared) storage, seeded with
        // real data via the legacy path first.
        storage.lock().unwrap().save(&[credential("AlreadyLive")]).expect("seed legacy storage");
        let populated_server =
            SyncServer::new("127.0.0.1:0", storage.clone()).expect("start SyncServer on an ephemeral port");
        assert_eq!(populated_server.get_credentials().len(), 1, "premise: `new` already loaded legacy data");

        populated_server.seed_if_empty(vec![credential("ShouldNotAppear")]);
        let creds = populated_server.get_credentials();
        assert_eq!(creds.len(), 1, "already-live legacy data must win over the fallback seed");
        assert_eq!(creds[0].name, "AlreadyLive");

        // Leave the shared file the way other tests expect it.
        storage.lock().unwrap().clear().expect("clean up legacy storage");
    }
}
