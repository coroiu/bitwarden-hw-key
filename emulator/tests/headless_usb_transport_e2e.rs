//! Headless proof of the USB/BLE transport seam (bead
//! `ai-bitwarden-hw-key-z6u.6`, design
//! `.planning/design/2026-12-20-usb-hid-keyboard.md`): the simulated links
//! set over `POST /api/keyboard/links` decide which transport an Autofill
//! press is pinned to (`transport` in `GET /api/typed`), the title bar shows
//! one typing-target glyph (USB bitmap vs BLE), no target routes to the
//! Not Connected screen, and a link that drops mid-request aborts it
//! without failing over.
//!
//! Set `BHK_SHOT_DIR` to also write the 8x zoomed glyph crops there.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bhk_core::render::chrome::TITLE_BAR_HEIGHT;
use bhk_core::render::theme::{USB_GLYPH_ROWS, USB_GLYPH_WIDTH};
use bhk_core::{run, App, SyncSource};
use emulator::desktop::{DesktopStorage, PushSyncSource, SyncServer};
use emulator::platform::{FileStorage, HostPlatform, HttpInput, RecordingPowerControl, SharedCapturingKeyboard, SharedHeadlessSurface, TypedStep};
use push_protocol::{Credential, SyncRequest};
use uuid::Uuid;

const USER: &str = "usb-typist@example.com";
const PASS: &str = "Correct-Horse-Battery-Staple-USB";

fn http(addr: SocketAddr, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    req.extend_from_slice(body);
    stream.write_all(&req).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let status: u16 = std::str::from_utf8(&raw[..raw.iter().position(|&b| b == b'\r').unwrap()]).unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let start = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    (status, raw[start..].to_vec())
}

struct Rig {
    addr: SocketAddr,
    platform: HostPlatform<SharedHeadlessSurface, HttpInput>,
    app: App,
    sync: PushSyncSource,
}

impl Rig {
    fn new() -> Self {
        let storage = Arc::new(Mutex::new(DesktopStorage::new().unwrap()));
        let mut server = SyncServer::new("127.0.0.1:0", storage).unwrap();
        let addr = server.local_addr();
        let creds = server.get_credentials_ref();
        let queue = server.get_input_queue_ref();
        let surface = SharedHeadlessSurface::new();
        server.set_screenshot_surface(surface.handle());
        let keyboard = SharedCapturingKeyboard::new();
        server.set_typed_keyboard(keyboard.handle());
        std::thread::spawn(move || while server.handle_request().is_ok() {});

        let credential = Credential {
            id: Uuid::new_v4(),
            name: "USB Target".into(),
            username: USER.into(),
            password: PASS.into(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        };
        let mut cbor = Vec::new();
        ciborium::into_writer(&SyncRequest { credentials: vec![credential] }, &mut cbor).unwrap();
        assert_eq!(http(addr, "POST", "/api/sync", &cbor).0, 200);
        let mut sync = PushSyncSource::new(creds);
        let items = sync.sync().unwrap();
        let tmp = |n: &str| FileStorage::new(std::env::temp_dir().join(format!("bhk-usb-e2e-{n}-{}.json", Uuid::new_v4()))).unwrap();
        let platform = HostPlatform::new(surface, HttpInput::new(queue), tmp("kv"), tmp("vault"), keyboard, RecordingPowerControl::new());
        let app = App::new(320, 170, items);
        let mut rig = Self { addr, platform, app, sync };
        rig.frame();
        // Home -> Vault -> detail (Autofill default-focused).
        rig.press("Activate");
        rig.press("Activate");
        rig
    }

    fn frame(&mut self) {
        let mut n = 0;
        run(&mut self.platform, &mut self.app, &mut self.sync, Duration::from_millis(0), None, None, || {
            n += 1;
            n <= 1
        });
    }

    fn press(&mut self, intent: &str) {
        assert_eq!(http(self.addr, "POST", "/api/input", format!("\"{intent}\"").as_bytes()).0, 200);
        self.frame();
    }

    fn links(&mut self, json: &str) {
        assert_eq!(http(self.addr, "POST", "/api/keyboard/links", json.as_bytes()).0, 200);
        self.frame();
    }

    fn typed(&self) -> Vec<TypedStep> {
        serde_json::from_slice(&http(self.addr, "GET", "/api/typed", b"").1).unwrap()
    }

    fn aborted(&self) -> u64 {
        let v: serde_json::Value = serde_json::from_slice(&http(self.addr, "GET", "/api/keyboard/links", b"").1).unwrap();
        v["aborted"].as_u64().unwrap()
    }

    fn shot(&self) -> image::RgbImage {
        let (status, body) = http(self.addr, "GET", "/api/screenshot", b"");
        assert_eq!(status, 200);
        image::load_from_memory(&body).unwrap().to_rgb8()
    }
}

/// The bounding-box crop of everything that is not the title bar
/// background, left of the status dot: the typing-target glyph.
fn glyph_crop(img: &image::RgbImage) -> Vec<Vec<bool>> {
    let bg = *img.get_pixel(200, 2);
    let (mut x0, mut x1, mut y0, mut y1) = (u32::MAX, 0, u32::MAX, 0);
    for y in 0..TITLE_BAR_HEIGHT - 1 {
        for x in 255..304 {
            if *img.get_pixel(x, y) != bg {
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
    }
    assert!(x0 != u32::MAX, "no glyph found in the title bar");
    (y0..=y1).map(|y| (x0..=x1).map(|x| *img.get_pixel(x, y) != bg).collect()).collect()
}

fn save_zoom(name: &str, img: &image::RgbImage) {
    let Ok(dir) = std::env::var("BHK_SHOT_DIR") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    // Title bar right region, 8x nearest-neighbour.
    let (w, h) = (64, TITLE_BAR_HEIGHT);
    let mut out = image::RgbImage::new(w * 8, h * 8);
    for y in 0..h * 8 {
        for x in 0..w * 8 {
            out.put_pixel(x, y, *img.get_pixel(256 + x / 8, y / 8));
        }
    }
    out.save(format!("{dir}/{name}.png")).unwrap();
    img.save(format!("{dir}/{name}-full.png")).unwrap();
}

fn is_usb_glyph(crop: &[Vec<bool>]) -> bool {
    crop.len() == USB_GLYPH_ROWS.len()
        && crop.iter().zip(USB_GLYPH_ROWS).all(|(row, want)| {
            row.len() == USB_GLYPH_WIDTH as usize && row.iter().zip(want.bytes()).all(|(&ink, w)| ink == (w == b'#'))
        })
}

fn expected_autofill(transport: &str) -> Vec<TypedStep> {
    let t = transport.to_string();
    vec![
        TypedStep::Type { text: USER.into(), transport: t.clone() },
        TypedStep::Key { key: "Tab".into(), transport: t.clone() },
        TypedStep::Type { text: PASS.into(), transport: t },
    ]
}

#[test]
fn usb_only_types_over_usb_and_shows_the_usb_glyph() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":true,"ble":"disconnected"}"#);
    let before = rig.shot();
    { let c = glyph_crop(&before); let d: Vec<String> = c.iter().map(|r| r.iter().map(|&b| if b {'#'} else {'.'}).collect()).collect(); assert!(is_usb_glyph(&c), "USB target must draw the USB bitmap:\n{}", d.join("\n")); }
    save_zoom("usb-target", &before);
    rig.press("Activate");
    assert_eq!(rig.typed(), expected_autofill("usb"));
}

#[test]
fn ble_only_types_over_ble_and_shows_the_ble_glyph() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":false,"ble":"connected"}"#);
    let before = rig.shot();
    assert!(!is_usb_glyph(&glyph_crop(&before)), "BLE target must not draw the USB bitmap");
    save_zoom("ble-target", &before);
    rig.press("Activate");
    assert_eq!(rig.typed(), expected_autofill("ble"));
}

#[test]
fn both_links_up_goes_to_usb() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":true,"ble":"connected"}"#);
    assert!(is_usb_glyph(&glyph_crop(&rig.shot())));
    rig.press("Activate");
    assert_eq!(rig.typed(), expected_autofill("usb"));
}

#[test]
fn a_suspended_usb_host_falls_back_to_ble() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":true,"usb_suspended":true,"ble":"connected"}"#);
    assert!(!is_usb_glyph(&glyph_crop(&rig.shot())));
    rig.press("Activate");
    assert_eq!(rig.typed(), expected_autofill("ble"));
}

#[test]
fn no_target_routes_to_not_connected_and_types_nothing() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":false,"ble":"disconnected"}"#);
    let detail = rig.shot();
    assert!(!is_usb_glyph(&glyph_crop(&detail)), "no USB glyph without USB");
    save_zoom("no-target", &detail);
    rig.press("Activate");
    assert!(rig.typed().is_empty());
    let after = rig.shot();
    assert_ne!(detail, after, "pressing Autofill with no target must push the Not Connected screen");
    save_zoom("not-connected-screen", &after);
}

#[test]
fn a_link_dropping_mid_request_aborts_without_failing_over() {
    let mut rig = Rig::new();
    rig.links(r#"{"usb_mounted":true,"ble":"connected","drop_after_reports":1}"#);
    rig.press("Activate");
    assert_eq!(rig.typed(), vec![TypedStep::Type { text: USER.into(), transport: "usb".into() }], "only the step before the drop was typed, and nothing went to BLE");
    assert_eq!(rig.aborted(), 1);
    assert!(!rig.typed().iter().any(|s| matches!(s, TypedStep::Type { text, .. } if text == PASS)), "the password must never be typed after the drop");
    // The glyph now reflects the surviving link.
    rig.frame();
    assert!(!is_usb_glyph(&glyph_crop(&rig.shot())));
}
