//! A scriptable [`FidoLink`] and the platform stubs to run it in the loop.

use std::cell::RefCell;
use std::convert::Infallible;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::*;
use crate::app::App;
use crate::platform::{
    Clock, DisplayPower, DisplaySurface, FrameBuffer565, HidLinkState, InputSource, KeyboardOutput,
    OutputRequest, Platform, PowerControl, Rectangle, Storage,
};
use crate::input::NavIntent;
use crate::sync_source::SyncSource;

#[derive(Default)]
pub(crate) struct FakeState {
    pub prompt: Option<PendingPrompt>,
    /// Every applied answer. Applying one ends the prompt.
    pub answers: Vec<(u32, PromptAnswer)>,
    pub device: Vec<PasskeyInfo>,
    /// Every `set_vault_passkeys` call, as relying party IDs.
    pub vault_pushes: Vec<Vec<String>>,
    pub destructive_calls: u32,
    pub pin_locks: u32,
    /// Every `end_nfc_mode` call.
    pub nfc_ends: u32,
    /// The PIN of every `start_nfc_mode` call.
    pub nfc_starts: Vec<String>,
    /// Every `start_nfc_mode_unlocked` call.
    pub nfc_unlocked_starts: u32,
    /// What `take_nfc_notice` hands out next.
    pub notice: Option<NfcNotice>,
    pub rng: Option<PinRng>,
    pub status: FidoStatus,
    /// Every PIN operation, in order.
    pub pin_requests: Vec<PinRequest>,
    /// Outcomes for the next PIN operations and approvals; then success.
    pub refusals: std::collections::VecDeque<FidoError>,
    pub wink: bool,
    /// Bump after changing `device` behind the app's back.
    pub revision: u64,
    /// Every `delete_credential` call.
    pub deletes: Vec<(Vec<u8>, String)>,
}

#[derive(Clone, Default)]
pub(crate) struct FakeFido(pub Rc<RefCell<FakeState>>);

impl FakeFido {
    pub fn ask(&self, id: u32, rp_id: &str) {
        self.0.borrow_mut().prompt = Some(pending(id, rp_id));
    }
}

pub(crate) fn pending(id: u32, rp_id: &str) -> PendingPrompt {
    PendingPrompt {
        prompt: Prompt {
            id,
            kind: PromptKind::SignIn,
            transport: Transport::Usb,
            rp_id: rp_id.to_owned(),
            user_name: None,
            user_display_name: None,
            needs_pin: false,
            deadline_ms: 30_000,
            accounts: Vec::new(),
        },
        remaining: Duration::from_secs(30),
        status: FidoStatus::default(),
    }
}

impl FidoLink for FakeFido {
    fn pending_prompt(&mut self) -> Option<PendingPrompt> {
        self.0.borrow().prompt.clone()
    }
    fn resolve(&mut self, prompt_id: u32, answer: PromptAnswer) -> Result<(), FidoError> {
        let mut state = self.0.borrow_mut();
        if state.prompt.as_ref().map(|p| p.prompt.id) != Some(prompt_id) {
            return Err(FidoError::NoSuchPrompt);
        }
        let approving = matches!(answer, PromptAnswer::Approve { .. });
        state.answers.push((prompt_id, answer));
        if approving {
            if let Some(refusal) = state.refusals.pop_front() {
                return Err(refusal);
            }
        }
        state.prompt = None;
        Ok(())
    }
    fn status(&mut self) -> FidoStatus {
        self.0.borrow().status
    }
    fn apply_pin(&mut self, request: &PinRequest) -> Result<(), FidoError> {
        let mut state = self.0.borrow_mut();
        state.pin_requests.push(request.clone());
        let outcome = if matches!(request, PinRequest::StartNfcMode(_)) {
            Ok(())
        } else {
            state.refusals.pop_front().map_or(Ok(()), Err)
        };
        drop(state);
        match request {
            PinRequest::StartNfcMode(pin) => self.start_nfc_mode(pin),
            PinRequest::Delete { credential_id, pin } if outcome.is_ok() => {
                self.delete_credential(credential_id, pin)
            }
            PinRequest::SetNfc(enabled) if outcome.is_ok() => self.set_nfc_enabled(*enabled),
            PinRequest::FactoryReset if outcome.is_ok() => self.factory_reset(),
            PinRequest::SetPinCache(cache) if outcome.is_ok() => self.set_pin_cache(*cache),
            _ => outcome,
        }
    }
    fn credentials_revision(&mut self) -> u64 {
        self.0.borrow().revision
    }
    fn take_wink(&mut self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().wink)
    }
    fn pin_rng(&mut self) -> Option<PinRng> {
        self.0.borrow().rng.clone()
    }
    fn list_credentials(&mut self) -> Vec<PasskeyInfo> {
        self.0.borrow().device.clone()
    }
    fn delete_credential(&mut self, credential_id: &[u8], pin: &str) -> Result<(), FidoError> {
        let mut state = self.0.borrow_mut();
        state.destructive_calls += 1;
        state.deletes.push((credential_id.to_vec(), pin.to_owned()));
        state.device.retain(|p| p.credential_id != credential_id);
        state.revision += 1;
        Ok(())
    }
    fn set_pin(&mut self, _pin: &str) -> Result<(), FidoError> {
        Ok(())
    }
    fn change_pin(&mut self, _current: &str, _new: &str) -> Result<(), FidoError> {
        Ok(())
    }
    fn verify_pin(&mut self, _pin: &str) -> Result<(), FidoError> {
        Ok(())
    }
    fn lock_pin(&mut self) {
        self.0.borrow_mut().pin_locks += 1;
    }
    fn start_nfc_mode(&mut self, pin: &str) -> Result<(), FidoError> {
        let mut state = self.0.borrow_mut();
        state.nfc_starts.push(pin.to_owned());
        if let Some(refusal) = state.refusals.pop_front() {
            return Err(refusal);
        }
        state.status.nfc_mode = true;
        state.status.nfc_mode_remaining = Duration::from_millis(NFC_MODE_TIMEOUT_MS);
        Ok(())
    }
    fn start_nfc_mode_unlocked(&mut self) -> Result<(), FidoError> {
        let mut state = self.0.borrow_mut();
        state.nfc_unlocked_starts += 1;
        state.status.nfc_mode = true;
        state.status.nfc_mode_remaining = Duration::from_millis(NFC_MODE_TIMEOUT_MS);
        Ok(())
    }
    fn end_nfc_mode(&mut self) {
        let mut state = self.0.borrow_mut();
        state.nfc_ends += 1;
        state.status.nfc_mode = false;
        state.status.nfc_mode_remaining = Duration::ZERO;
    }
    fn take_nfc_notice(&mut self) -> Option<NfcNotice> {
        self.0.borrow_mut().notice.take()
    }
    fn factory_reset(&mut self) -> Result<(), FidoError> {
        self.0.borrow_mut().destructive_calls += 1;
        Ok(())
    }
    fn set_nfc_enabled(&mut self, enabled: bool) -> Result<(), FidoError> {
        self.0.borrow_mut().status.nfc_enabled = enabled;
        Ok(())
    }
    fn set_pin_cache(&mut self, cache: PinCache) -> Result<(), FidoError> {
        self.0.borrow_mut().status.pin_cache = cache;
        Ok(())
    }
    fn set_vault_passkeys(&mut self, items: &[VaultItem]) {
        let pushed = vault_records(items).into_iter().map(|r| r.rp_id).collect();
        self.0.borrow_mut().vault_pushes.push(pushed);
    }
}

/// What reached the display, inspectable after the platform moved into `run`.
#[derive(Default)]
pub(crate) struct Shown {
    pub frame: Vec<u8>,
    pub full_flushes: u32,
    pub regions: Vec<Rectangle>,
    pub power: Vec<DisplayPower>,
    /// Every flush fails while set.
    pub broken: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Display(pub Rc<RefCell<Shown>>);

fn bytes(framebuffer: &FrameBuffer565) -> Vec<u8> {
    let mut out = vec![0; (framebuffer.width() * framebuffer.height() * 2) as usize];
    framebuffer.write_be_bytes(&mut out);
    out
}

impl DisplaySurface for Display {
    type Error = &'static str;
    fn flush(&mut self, framebuffer: &FrameBuffer565) -> Result<(), &'static str> {
        let mut shown = self.0.borrow_mut();
        if shown.broken {
            return Err("broken");
        }
        shown.full_flushes += 1;
        shown.frame = bytes(framebuffer);
        Ok(())
    }
    fn flush_region(&mut self, framebuffer: &FrameBuffer565, region: Rectangle) -> Result<(), &'static str> {
        let mut shown = self.0.borrow_mut();
        if shown.broken {
            return Err("broken");
        }
        shown.regions.push(region);
        shown.frame = bytes(framebuffer);
        Ok(())
    }
    fn set_power(&mut self, power: DisplayPower) -> Result<(), &'static str> {
        self.0.borrow_mut().power.push(power);
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(crate) struct Input(
    pub Rc<RefCell<Vec<NavIntent>>>,
    /// The select button's level.
    pub Rc<std::cell::Cell<bool>>,
    /// The extra button, until it is taken.
    pub Rc<std::cell::Cell<bool>>,
);

impl InputSource for Input {
    fn poll(&mut self) -> Vec<NavIntent> {
        std::mem::take(&mut self.0.borrow_mut())
    }
    fn button_held(&self) -> bool {
        self.1.get()
    }
    fn take_extra_key(&mut self) -> bool {
        self.2.take()
    }
}

#[derive(Clone)]
pub(crate) struct TestClock(pub Rc<RefCell<Instant>>);

impl Default for TestClock {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(Instant::now())))
    }
}

impl TestClock {
    pub fn advance(&self, duration: Duration) {
        *self.0.borrow_mut() += duration;
    }
}

impl Clock for TestClock {
    fn now(&self) -> Instant {
        *self.0.borrow()
    }
}

#[derive(Default)]
pub(crate) struct NullStorage(std::collections::HashMap<String, Vec<u8>>);

impl Storage for NullStorage {
    type Error = Infallible;
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.get(key).cloned()
    }
    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Infallible> {
        self.0.insert(key.to_owned(), value);
        Ok(())
    }
}

pub(crate) struct NullKeyboard;

impl KeyboardOutput for NullKeyboard {
    fn type_text(&mut self, _request: OutputRequest) -> bool {
        true
    }
    fn link_state(&self) -> HidLinkState {
        HidLinkState::Disconnected
    }
}

/// On external power unless a test says otherwise.
#[derive(Default)]
pub(crate) struct NullPower {
    pub on_battery: bool,
}

impl PowerControl for NullPower {
    fn on_external_power(&self) -> bool {
        !self.on_battery
    }
    fn enter_deep_sleep(&mut self) {}
}

pub(crate) struct TestPlatform<F> {
    pub display: Display,
    pub input: Input,
    pub clock: TestClock,
    pub storage: NullStorage,
    pub keyboard: NullKeyboard,
    pub power: NullPower,
    pub fido: F,
}

impl<F: FidoLink> TestPlatform<F> {
    pub fn new(fido: F) -> Self {
        Self {
            display: Display::default(),
            input: Input::default(),
            clock: TestClock::default(),
            storage: NullStorage::default(),
            keyboard: NullKeyboard,
            power: NullPower::default(),
            fido,
        }
    }
}

impl<F: FidoLink> Platform for TestPlatform<F> {
    type Display = Display;
    type Input = Input;
    type Clock = TestClock;
    type Storage = NullStorage;
    type Keyboard = NullKeyboard;
    type Power = NullPower;
    type VaultStorage = NullStorage;
    type Fido = F;

    fn display(&mut self) -> &mut Display {
        &mut self.display
    }
    fn input(&mut self) -> &mut Input {
        &mut self.input
    }
    fn clock(&self) -> &TestClock {
        &self.clock
    }
    fn storage(&mut self) -> &mut NullStorage {
        &mut self.storage
    }
    fn keyboard(&mut self) -> &mut NullKeyboard {
        &mut self.keyboard
    }
    fn power(&mut self) -> &mut NullPower {
        &mut self.power
    }
    fn vault_storage(&mut self) -> &mut NullStorage {
        &mut self.storage
    }
    fn fido(&mut self) -> &mut F {
        &mut self.fido
    }
}

/// Writes the current screen to `target/fido-ui/<name>.png`.
pub(crate) fn dump_screen(app: &mut App, name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fido-ui");
    std::fs::create_dir_all(&dir).unwrap();
    let framebuffer = app.render();
    let (width, height) = (framebuffer.width(), framebuffer.height());
    let bytes = bytes(framebuffer);
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        let at = ((y * width + x) * 2) as usize;
        let pixel = u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        let scale = |value: u16, max: u16| (u32::from(value) * 255 / u32::from(max)) as u8;
        image::Rgb([
            scale(pixel >> 11, 31),
            scale((pixel >> 5) & 63, 63),
            scale(pixel & 31, 31),
        ])
    });
    let path = dir.join(format!("{name}.png"));
    image.save(&path).unwrap();
    path
}

/// A sync source whose content the test can change while `run` holds it.
#[derive(Clone, Default)]
pub(crate) struct LiveSync(pub Rc<RefCell<Vec<VaultItem>>>);

impl SyncSource for LiveSync {
    fn clear(&mut self) {
        self.0.borrow_mut().clear();
    }

    type Error = Infallible;
    fn sync(&mut self) -> Result<Vec<VaultItem>, Infallible> {
        Ok(self.0.borrow().clone())
    }
}
