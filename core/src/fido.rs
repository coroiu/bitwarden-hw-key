//! The security key seam: what the device's own UI may ask of the FIDO
//! authenticator ([`FidoLink`], the 8th [`crate::platform::Platform`]
//! capability).
//!
//! `firmware` and `emulator` only have to build a [`fido_core::Shared`] (a
//! `FidoStore` plus an RNG); the implementation for it is here. Their
//! transports must pass [`now_ms`] as the `now_ms` of every `fido_core` call,
//! so they and the UI agree on deadlines.
//!
//! # Isolation rule
//!
//! Device-created passkeys live in the authenticator's own store. A vault sync
//! and "Clear all items" (`crate::vault_persistence::clear_all`) never touch
//! it: the only thing they reach is [`FidoLink::set_vault_passkeys`], which
//! replaces the read-only vault snapshot. Only [`FidoLink::delete_credential`]
//! and [`FidoLink::factory_reset`], both started by the user on the device,
//! remove device passkeys.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use fido_core::authenticator::{Authenticator, Decision, NfcModeError, ResolveError};
use fido_core::credential::{rp_id_hash, Algorithm, CredentialRecord, PrivateKey};
use fido_core::store::{FidoStore, StoreError};
use rand_core::{CryptoRngCore, RngCore};

pub use fido_core::authenticator::{
    Account, NfcNotice, NfcOperation, NfcOutcome, Prompt, PromptKind, Transport,
    NFC_MODE_TIMEOUT_MS,
};
pub use fido_core::credential::Source;
use fido_core::authenticator::DeleteError;
pub use fido_core::pin::{PinCache, PinError, MAX_PIN_LEN, MIN_PIN_LEN};

/// Randomness for the UI (where a PIN digit wheel starts).
pub type PinRng = Rc<RefCell<dyn RngCore>>;

use crate::vault_item::VaultItem;

/// Milliseconds on the monotonic clock shared by the authenticator's users.
#[must_use]
pub fn now_ms() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    u64::try_from(ORIGIN.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The state of the security key, for status lines and Settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent facts, not a state
pub struct FidoStatus {
    pub usb_mounted: bool,
    pub nfc_enabled: bool,
    pub pin_set: bool,
    /// Inside the unlock window a correct PIN opened.
    pub pin_unlocked: bool,
    /// How long a correct PIN is cached.
    pub pin_cache: PinCache,
    /// No retries left: only a factory reset helps.
    pub pin_locked: bool,
    pub pin_retries_left: u8,
    /// Zero when attempts are not currently refused.
    pub pin_cooldown: Duration,
    /// NFC mode is on: the next registration or sign-in over NFC is carried
    /// out.
    pub nfc_mode: bool,
    /// How long it still lasts; zero when it is off.
    pub nfc_mode_remaining: Duration,
}

/// A request waiting for the user, as of the moment it was polled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPrompt {
    pub prompt: Prompt,
    /// Time left to answer.
    pub remaining: Duration,
    /// So a `needs_pin` prompt can show a locked or cooling-down PIN.
    pub status: FidoStatus,
}

/// The user's answer to a prompt. There is deliberately no "PIN was fine"
/// flag: the link verifies the PIN itself. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub enum PromptAnswer {
    Approve {
        /// Index of the picked account, for prompts that offer several.
        account: Option<usize>,
        /// Needed for a `needs_pin` prompt unless the unlock window is open.
        pin: Option<String>,
    },
    Deny,
    Timeout,
}

impl std::fmt::Debug for PromptAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Approve { account, pin } => f
                .debug_struct("Approve")
                .field("account", account)
                .field("pin", &pin.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::Deny => f.write_str("Deny"),
            Self::Timeout => f.write_str("Timeout"),
        }
    }
}

/// A PIN operation a widget asks the run loop for; the outcome comes back
/// through [`crate::render::Widget::on_fido_result`]. `Debug` never prints a
/// PIN.
#[derive(Clone, PartialEq, Eq)]
pub enum PinRequest {
    Verify(String),
    Set(String),
    Change { current: String, new: String },
    /// Delete a device passkey.
    Delete { credential_id: Vec<u8>, pin: String },
    /// The NFC switch. No PIN involved; it shares the PIN operations' path.
    SetNfc(bool),
    /// The "PIN cache" setting. No PIN either.
    SetPinCache(PinCache),
    /// [`FidoLink::start_nfc_mode`].
    StartNfcMode(String),
    /// [`FidoLink::factory_reset`]. No PIN: it is the way out of a locked one.
    FactoryReset,
}

impl std::fmt::Debug for PinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Verify(_) => "Verify(<redacted>)",
            Self::Set(_) => "Set(<redacted>)",
            Self::Change { .. } => "Change(<redacted>)",
            Self::Delete { .. } => "Delete(<redacted>)",
            Self::StartNfcMode(_) => "StartNfcMode(<redacted>)",
            Self::SetNfc(true) => "SetNfc(true)",
            Self::SetNfc(false) => "SetNfc(false)",
            Self::FactoryReset => "FactoryReset",
            Self::SetPinCache(_) => "SetPinCache",
        })
    }
}

/// One passkey as the UI lists it. No key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyInfo {
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    pub source: Source,
    /// Device creation order; 0 for vault passkeys.
    pub created_seq: u64,
}

/// Why a [`FidoLink`] operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FidoError {
    /// The prompt is gone (answered, expired or withdrawn).
    NoSuchPrompt,
    /// Approval needs the PIN.
    PinRequired,
    NoSuchAccount,
    /// NFC is switched off in Settings.
    NfcOff,
    Pin(PinError<()>),
    /// No such device passkey.
    NotFound,
    Storage,
    /// This platform has no security key.
    Unavailable,
}

impl std::fmt::Display for FidoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchPrompt => ResolveError::NoSuchPrompt.fmt(f),
            Self::PinRequired => ResolveError::PinRequired.fmt(f),
            Self::NoSuchAccount => ResolveError::NoSuchAccount.fmt(f),
            Self::NfcOff => f.write_str("NFC is off in Settings"),
            Self::Pin(error) => error.fmt(f),
            Self::NotFound => f.write_str("no such passkey"),
            Self::Storage => f.write_str("storage failed"),
            Self::Unavailable => f.write_str("no security key on this platform"),
        }
    }
}

impl std::error::Error for FidoError {}

/// What the UI and the run loop can do with the authenticator.
pub trait FidoLink {
    /// The request waiting for the user, after ending an expired one. The run
    /// loop calls this every iteration; without it an unanswered request would
    /// keep the authenticator busy.
    fn pending_prompt(&mut self) -> Option<PendingPrompt>;

    /// # Errors
    ///
    /// [`FidoError`]; the prompt, if still there, stays pending.
    fn resolve(&mut self, prompt_id: u32, answer: PromptAnswer) -> Result<(), FidoError>;

    fn status(&mut self) -> FidoStatus;

    /// Changes whenever [`Self::list_credentials`] may have.
    fn credentials_revision(&mut self) -> u64;

    /// Device passkeys, then vault passkeys.
    fn list_credentials(&mut self) -> Vec<PasskeyInfo>;

    /// Deletes a device passkey after verifying `pin`.
    ///
    /// # Errors
    ///
    /// [`FidoError`]; nothing is deleted.
    fn delete_credential(&mut self, credential_id: &[u8], pin: &str) -> Result<(), FidoError>;

    /// # Errors
    ///
    /// [`FidoError`].
    fn set_pin(&mut self, pin: &str) -> Result<(), FidoError>;

    /// # Errors
    ///
    /// [`FidoError`].
    fn change_pin(&mut self, current: &str, new: &str) -> Result<(), FidoError>;

    /// Opens the unlock window.
    ///
    /// # Errors
    ///
    /// [`FidoError`].
    fn verify_pin(&mut self, pin: &str) -> Result<(), FidoError>;

    /// Ends the unlock window, and NFC mode with it. For deep sleep; screen
    /// sleep only ends NFC mode.
    fn lock_pin(&mut self);

    /// Verifies `pin` and turns NFC mode on: for [`NFC_MODE_TIMEOUT_MS`] the
    /// next registration or sign-in over NFC is carried out, as verified.
    ///
    /// # Errors
    ///
    /// [`FidoError`]; NFC mode is then as it was.
    fn start_nfc_mode(&mut self, pin: &str) -> Result<(), FidoError>;

    /// Turns NFC mode on without the PIN, inside the unlock window.
    ///
    /// # Errors
    ///
    /// [`FidoError`]; [`FidoError::PinRequired`] outside the window.
    fn start_nfc_mode_unlocked(&mut self) -> Result<(), FidoError>;

    /// Turns NFC mode off.
    fn end_nfc_mode(&mut self);

    /// What NFC last had to say (a tap was carried out, or refused for lack of
    /// NFC mode), once.
    fn take_nfc_notice(&mut self) -> Option<NfcNotice>;

    /// Carries out what a widget asked for.
    ///
    /// # Errors
    ///
    /// [`FidoError`].
    fn apply_pin(&mut self, request: &PinRequest) -> Result<(), FidoError> {
        match request {
            PinRequest::Verify(pin) => self.verify_pin(pin),
            PinRequest::Set(pin) => self.set_pin(pin),
            PinRequest::Change { current, new } => self.change_pin(current, new),
            PinRequest::Delete { credential_id, pin } => self.delete_credential(credential_id, pin),
            PinRequest::SetNfc(enabled) => self.set_nfc_enabled(*enabled),
            PinRequest::SetPinCache(cache) => self.set_pin_cache(*cache),
            PinRequest::StartNfcMode(pin) => self.start_nfc_mode(pin),
            PinRequest::FactoryReset => self.factory_reset(),
        }
    }

    /// Whether the host asked, since the last call, to be shown which device
    /// this is. The run loop answers by flashing the screen.
    fn take_wink(&mut self) -> bool {
        false
    }

    /// The platform's randomness, if it has a security key.
    fn pin_rng(&mut self) -> Option<PinRng>;

    /// Wipes device passkeys and the PIN. Never vault items.
    ///
    /// # Errors
    ///
    /// [`FidoError::Storage`].
    fn factory_reset(&mut self) -> Result<(), FidoError>;

    /// # Errors
    ///
    /// [`FidoError`].
    fn set_nfc_enabled(&mut self, enabled: bool) -> Result<(), FidoError>;

    /// # Errors
    ///
    /// [`FidoError`].
    fn set_pin_cache(&mut self, cache: PinCache) -> Result<(), FidoError>;

    /// Replaces the vault passkeys with those of `items` (all of them).
    fn set_vault_passkeys(&mut self, items: &[VaultItem]);
}

/// The link of a platform that has no security key (yet).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoFido;

impl FidoLink for NoFido {
    fn pending_prompt(&mut self) -> Option<PendingPrompt> {
        None
    }
    fn resolve(&mut self, _prompt_id: u32, _answer: PromptAnswer) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn status(&mut self) -> FidoStatus {
        FidoStatus::default()
    }
    fn credentials_revision(&mut self) -> u64 {
        0
    }
    fn list_credentials(&mut self) -> Vec<PasskeyInfo> {
        Vec::new()
    }
    fn delete_credential(&mut self, _credential_id: &[u8], _pin: &str) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn set_pin(&mut self, _pin: &str) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn change_pin(&mut self, _current: &str, _new: &str) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn verify_pin(&mut self, _pin: &str) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn lock_pin(&mut self) {}
    fn start_nfc_mode(&mut self, _pin: &str) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn start_nfc_mode_unlocked(&mut self) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn end_nfc_mode(&mut self) {}
    fn take_nfc_notice(&mut self) -> Option<NfcNotice> {
        None
    }
    fn pin_rng(&mut self) -> Option<PinRng> {
        None
    }
    fn factory_reset(&mut self) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn set_pin_cache(&mut self, _cache: PinCache) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn set_nfc_enabled(&mut self, _enabled: bool) -> Result<(), FidoError> {
        Err(FidoError::Unavailable)
    }
    fn set_vault_passkeys(&mut self, _items: &[VaultItem]) {}
}

/// Answers whatever prompt is pending right now, through the same
/// [`FidoLink::resolve`] the device's screens use. For test builds that let a
/// host stand in for the press.
///
/// # Errors
///
/// [`FidoError::NoSuchPrompt`] if nothing is pending, otherwise as
/// [`FidoLink::resolve`].
pub fn answer_pending<F: FidoLink>(link: &mut F, answer: PromptAnswer) -> Result<(), FidoError> {
    let pending = link.pending_prompt().ok_or(FidoError::NoSuchPrompt)?;
    link.resolve(pending.prompt.id, answer)
}

/// The authenticator records of every passkey in `items`. The same passkey in
/// a second item (a cloned login) is left out: the first is the one that would
/// be used anyway.
#[must_use]
pub fn vault_records(items: &[VaultItem]) -> Vec<CredentialRecord> {
    let mut seen = HashSet::new();
    items
        .iter()
        .flat_map(|item| {
            item.passkeys.iter().map(|passkey| CredentialRecord {
                source: Source::Vault {
                    item_id: Some(item.id.to_string()),
                },
                credential_id: passkey.credential_id.clone(),
                rp_id: passkey.rp_id.clone(),
                rp_id_hash: rp_id_hash(&passkey.rp_id),
                user_handle: passkey.user_handle.clone(),
                user_name: passkey.user_name.clone(),
                user_display_name: passkey.user_display_name.clone(),
                rp_name: passkey.rp_name.clone(),
                private_key: PrivateKey::from_pkcs8_der(passkey.private_key.clone()),
                algorithm: Algorithm::Es256,
                discoverable: passkey.discoverable,
                counter: passkey.counter,
                created_seq: 0,
                creation_date: passkey.creation_date,
            })
        })
        .filter(|record| seen.insert((record.rp_id_hash, record.credential_id.clone())))
        .collect()
}

fn lock<S, R>(shared: &fido_core::Shared<S, R>) -> MutexGuard<'_, Authenticator<S, R>> {
    // A panicked transport thread must not take the UI down with it.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn store_error<E>(error: &StoreError<E>) -> FidoError {
    match error {
        StoreError::NotFound => FidoError::NotFound,
        _ => FidoError::Storage,
    }
}

#[allow(clippy::needless_pass_by_value)] // used as a `map_err` argument
fn pin_error<E>(error: PinError<E>) -> FidoError {
    FidoError::Pin(match error {
        PinError::InvalidFormat => PinError::InvalidFormat,
        PinError::NotSet => PinError::NotSet,
        PinError::AlreadySet => PinError::AlreadySet,
        PinError::Wrong { retries_left } => PinError::Wrong { retries_left },
        PinError::Cooldown { remaining_ms } => PinError::Cooldown { remaining_ms },
        PinError::Locked => PinError::Locked,
        PinError::Store(_) => return FidoError::Storage,
    })
}

fn nfc_mode_error<E>(error: NfcModeError<E>) -> FidoError {
    match error {
        NfcModeError::NfcOff => FidoError::NfcOff,
        NfcModeError::PinRequired => FidoError::PinRequired,
        NfcModeError::Pin(error) => pin_error(error),
    }
}

fn status_of<S: FidoStore, R: CryptoRngCore>(
    authenticator: &Authenticator<S, R>,
    now: u64,
) -> FidoStatus {
    let pin = authenticator.pin();
    FidoStatus {
        usb_mounted: authenticator.usb_mounted(),
        nfc_enabled: authenticator.nfc_enabled(),
        pin_set: pin.is_set(),
        pin_unlocked: pin.is_unlocked(now),
        pin_cache: authenticator.pin_cache(),
        pin_locked: pin.is_locked(),
        pin_retries_left: pin.retries_left(),
        pin_cooldown: Duration::from_millis(pin.cooldown_remaining_ms(now)),
        nfc_mode: authenticator.is_nfc_mode(now),
        nfc_mode_remaining: Duration::from_millis(authenticator.nfc_mode_remaining_ms(now)),
    }
}

/// [`FidoLink::pending_prompt`] at a given time.
fn poll_at<S: FidoStore, R: CryptoRngCore>(
    shared: &fido_core::Shared<S, R>,
    now: u64,
) -> Option<PendingPrompt> {
    let mut authenticator = lock(shared);
    // The response is also held for the transport's `take_response`.
    let _ = authenticator.tick(now);
    let prompt = authenticator.pending()?.clone();
    Some(PendingPrompt {
        remaining: Duration::from_millis(prompt.deadline_ms.saturating_sub(now)),
        status: status_of(&authenticator, now),
        prompt,
    })
}

/// [`FidoLink::resolve`] at a given time.
fn resolve_at<S: FidoStore, R: CryptoRngCore>(
    shared: &fido_core::Shared<S, R>,
    prompt_id: u32,
    answer: PromptAnswer,
    now: u64,
) -> Result<(), FidoError> {
    let mut authenticator = lock(shared);
    let decision = match answer {
        PromptAnswer::Approve { account, pin } => {
            // A stale or expired answer must neither cost a PIN retry nor
            // open the unlock window.
            let _ = authenticator.tick(now);
            if authenticator.pending().map(|p| p.id) != Some(prompt_id) {
                return Err(FidoError::NoSuchPrompt);
            }
            let pin_ok = match pin {
                Some(pin) => {
                    authenticator.verify_pin(&pin, now).map_err(pin_error)?;
                    true
                }
                None => false,
            };
            Decision::Approve { account, pin_ok }
        }
        PromptAnswer::Deny => Decision::Deny,
        PromptAnswer::Timeout => Decision::Timeout,
    };
    authenticator
        .resolve(prompt_id, decision, now)
        .map(|_| ())
        .map_err(|error| match error {
            ResolveError::NoSuchPrompt => FidoError::NoSuchPrompt,
            ResolveError::PinRequired => FidoError::PinRequired,
            ResolveError::NoSuchAccount => FidoError::NoSuchAccount,
        })
}

/// The authenticator's own RNG, for the UI.
struct LinkRng<S, R>(fido_core::Shared<S, R>);

impl<S: FidoStore, R: CryptoRngCore> RngCore for LinkRng<S, R> {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }
    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        lock(&self.0).fill_random(dest);
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl<S: FidoStore + 'static, R: CryptoRngCore + 'static> FidoLink for fido_core::Shared<S, R> {
    fn pending_prompt(&mut self) -> Option<PendingPrompt> {
        poll_at(self, now_ms())
    }

    fn resolve(&mut self, prompt_id: u32, answer: PromptAnswer) -> Result<(), FidoError> {
        resolve_at(self, prompt_id, answer, now_ms())
    }

    fn status(&mut self) -> FidoStatus {
        status_of(&lock(self), now_ms())
    }

    fn credentials_revision(&mut self) -> u64 {
        lock(self).credentials().revision()
    }

    fn list_credentials(&mut self) -> Vec<PasskeyInfo> {
        lock(self)
            .list_credentials()
            .into_iter()
            .map(|record| PasskeyInfo {
                credential_id: record.credential_id.clone(),
                rp_id: record.rp_id.clone(),
                user_name: record.user_name.clone(),
                user_display_name: record.user_display_name.clone(),
                source: record.source.clone(),
                created_seq: record.created_seq,
            })
            .collect()
    }

    fn delete_credential(&mut self, credential_id: &[u8], pin: &str) -> Result<(), FidoError> {
        lock(self)
            .delete_device_credential_with_pin(credential_id, pin, now_ms())
            .map_err(|error| match error {
                DeleteError::PinRequired => FidoError::PinRequired,
                DeleteError::Pin(error) => pin_error(error),
                DeleteError::Store(e) => store_error(&e),
            })
    }

    fn set_pin(&mut self, pin: &str) -> Result<(), FidoError> {
        lock(self).set_pin(pin).map_err(pin_error)
    }

    fn change_pin(&mut self, current: &str, new: &str) -> Result<(), FidoError> {
        lock(self)
            .change_pin(current, new, now_ms())
            .map_err(pin_error)
    }

    fn verify_pin(&mut self, pin: &str) -> Result<(), FidoError> {
        lock(self).verify_pin(pin, now_ms()).map_err(pin_error)
    }

    fn lock_pin(&mut self) {
        lock(self).lock_pin();
    }

    fn start_nfc_mode(&mut self, pin: &str) -> Result<(), FidoError> {
        lock(self)
            .start_nfc_mode(pin, now_ms())
            .map_err(nfc_mode_error)
    }

    fn start_nfc_mode_unlocked(&mut self) -> Result<(), FidoError> {
        lock(self)
            .start_nfc_mode_unlocked(now_ms())
            .map_err(nfc_mode_error)
    }

    fn end_nfc_mode(&mut self) {
        lock(self).end_nfc_mode();
    }

    fn take_nfc_notice(&mut self) -> Option<NfcNotice> {
        lock(self).take_nfc_notice()
    }

    fn take_wink(&mut self) -> bool {
        lock(self).take_wink()
    }

    fn pin_rng(&mut self) -> Option<PinRng> {
        Some(Rc::new(RefCell::new(LinkRng(self.clone()))))
    }

    fn factory_reset(&mut self) -> Result<(), FidoError> {
        lock(self).factory_reset().map_err(|e| store_error(&e))
    }

    fn set_nfc_enabled(&mut self, enabled: bool) -> Result<(), FidoError> {
        lock(self)
            .set_nfc_enabled(enabled)
            .map_err(|e| store_error(&e))
    }

    fn set_pin_cache(&mut self, cache: PinCache) -> Result<(), FidoError> {
        lock(self).set_pin_cache(cache).map_err(|e| store_error(&e))
    }

    fn set_vault_passkeys(&mut self, items: &[VaultItem]) {
        lock(self).set_vault_passkeys(vault_records(items));
    }
}

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
