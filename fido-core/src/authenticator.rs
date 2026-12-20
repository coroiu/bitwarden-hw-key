//! The CTAP2 engine and its non-blocking consent flow (D6).
//!
//! Nothing here waits. [`Authenticator::begin`] either answers at once or
//! returns a [`Prompt`]; the UI later calls [`Authenticator::resolve`], and
//! [`Authenticator::tick`] ends a prompt nobody answered. At most one prompt
//! is pending; any request in the meantime is answered
//! `CTAP1_ERR_CHANNEL_BUSY`.
//!
//! The response of a resolved prompt is both returned by `resolve` and held
//! for the transport that began it: see [`Authenticator::take_response`].
//!
//! NFC under [`NfcConsent::TwoTap`] differs: [`Authenticator::begin`] answers
//! "not approved" at once and leaves a prompt marked [`Prompt::arm_only`],
//! which the UI finds through [`Authenticator::pending`]. No transport waits
//! for it, so requests that need no user are still answered meanwhile.
//!
//! Every `now_ms` is the same monotonic millisecond count that
//! [`crate::pin`] uses. Every response is a status byte, followed by the CBOR
//! body on success.

use std::time::Instant;

use rand_core::CryptoRngCore;

use crate::credential::{rp_id_hash, Algorithm, CredentialRecord, PrivateKey, Source};
use crate::credential_set::CredentialSet;
use crate::get_assertion::{GetAssertion, Signing};
use crate::info::{self, MAX_MSG_SIZE};
use crate::make_credential::MakeCredential;
use crate::params;
use crate::pin::{DevicePin, PinError};
use crate::rng;
use crate::status::Status;
use crate::store::{DeviceCredentialStore, FidoStore, StoreError};

mod consent;
mod local;

use consent::{Arm, Request};
pub use consent::{NfcConsent, ARM_TIMEOUT_MS};
pub use local::DeleteError;

/// How long the key operations of the last makeCredential or getAssertion
/// took, for the transport to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub operation: &'static str,
    /// Generating the key, or decoding the stored one.
    pub key_us: u64,
    /// Signing and encoding the response.
    pub sign_us: u64,
}

fn elapsed_us(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// How long the user has to answer a prompt.
pub const PROMPT_TIMEOUT_MS: u64 = 30 * 1000;

const NFC_KEY: &str = "nfc";

const CMD_MAKE_CREDENTIAL: u8 = 0x01;
const CMD_GET_ASSERTION: u8 = 0x02;
const CMD_GET_INFO: u8 = 0x04;
const CMD_RESET: u8 = 0x07;
const CMD_GET_NEXT_ASSERTION: u8 = 0x08;
const CMD_SELECTION: u8 = 0x0B;

/// The transport a request arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Usb,
    Nfc,
}

/// What the user is asked. Only [`Decision::Approve`] leads to the outcome
/// described; the other decisions have the same result for every kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// Create a new passkey.
    Register,
    /// Create a passkey that replaces the one stored for this account.
    RegisterReplacesExisting,
    /// The relying party already knows a credential here. Approving reveals
    /// that (`CTAP2_ERR_CREDENTIAL_EXCLUDED`).
    ExcludedMatch,
    /// No room for another passkey. Approving acknowledges it
    /// (`CTAP2_ERR_KEY_STORE_FULL`).
    StorageFull,
    /// Sign in with the one matching passkey.
    SignIn,
    /// Sign in with one of several passkeys; approving picks one.
    SignInPick,
    /// The host asks which authenticator the user means, by
    /// `authenticatorSelection` or a zero-length `pinUvAuthParam`.
    Selection,
}

/// One account a sign-in prompt offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    /// For the "Device" / "Vault" badge.
    pub source: Source,
}

/// A request waiting for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Never reused while this authenticator lives.
    pub id: u32,
    pub kind: PromptKind,
    pub transport: Transport,
    /// Empty for [`PromptKind::Selection`].
    pub rp_id: String,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    /// Verification was requested and the PIN window was closed when the
    /// request arrived.
    pub needs_pin: bool,
    pub deadline_ms: u64,
    /// The accounts of a sign-in, the default (most recently used) first.
    /// Empty for other kinds.
    pub accounts: Vec<Account>,
    /// No host is waiting: approving arms the next NFC tap.
    pub arm_only: bool,
}

/// The user's (or the transport's) answer to a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve {
        /// Index of the picked account, for prompts that offer several.
        account: Option<usize>,
        /// The PIN was entered for this prompt and
        /// [`Authenticator::verify_pin`] accepted it.
        pin_ok: bool,
    },
    Deny,
    Timeout,
    /// The host withdrew the request.
    Cancel,
}

/// The result of [`Authenticator::begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The response to send now.
    /// Under NFC two-tap this may also have left a prompt behind.
    Done(Vec<u8>),
    /// The response follows from [`Authenticator::resolve`] or
    /// [`Authenticator::tick`].
    Pending(Prompt),
}

/// Why a decision was not applied. The pending prompt, if any, is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// No prompt with this ID is pending.
    NoSuchPrompt,
    /// Approval needs the PIN first.
    PinRequired,
    /// The prompt offers no account with that index.
    NoSuchAccount,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoSuchPrompt => "no such prompt is pending",
            Self::PinRequired => "approval needs the PIN",
            Self::NoSuchAccount => "no such account",
        })
    }
}

impl std::error::Error for ResolveError {}

struct Pending {
    prompt: Prompt,
    request: Request,
}

/// A request that needs the user, before it has a prompt.
struct Ask {
    kind: PromptKind,
    rp_id: String,
    user_name: Option<String>,
    user_display_name: Option<String>,
    accounts: Vec<Account>,
    request: Request,
}

/// The authenticator: credentials, PIN and the pending request.
pub struct Authenticator<S, R> {
    credentials: CredentialSet<S>,
    pin: DevicePin,
    rng: R,
    pending: Option<Pending>,
    next_prompt_id: u32,
    nfc_consent: NfcConsent,
    arm: Option<Arm>,
    /// The response of the last resolved prompt, until its transport takes it.
    response: Option<(u32, Vec<u8>)>,
    nfc_enabled: bool,
    usb_mounted: bool,
    /// The host asked the user to be shown which device this is.
    wink: bool,
    timing: Option<Timing>,
    /// See [`Authenticator::refuse_vault_passkeys`].
    vault_refused: bool,
}

fn status_response(status: Status) -> Vec<u8> {
    vec![status.code()]
}

impl<S: FidoStore, R: CryptoRngCore> Authenticator<S, R> {
    /// Loads whatever `storage` holds, with no vault passkeys.
    pub fn new(storage: S, rng: R, now_ms: u64) -> Self {
        let pin = DevicePin::load(&storage, now_ms);
        // Anything but a stored "on" is off, an unreadable value included.
        let nfc_enabled = storage.get(NFC_KEY).map_or(true, |v| v == [1]);
        Self {
            nfc_enabled,
            usb_mounted: false,
            wink: false,
            timing: None,
            vault_refused: false,
            credentials: CredentialSet::new(DeviceCredentialStore::open(storage)),
            pin,
            rng,
            pending: None,
            next_prompt_id: 1,
            nfc_consent: NfcConsent::default(),
            arm: None,
            response: None,
        }
    }

    #[must_use]
    pub fn credentials(&self) -> &CredentialSet<S> {
        &self.credentials
    }

    /// Replaces the vault passkeys. Never touches device passkeys.
    pub fn set_vault_passkeys(&mut self, records: Vec<CredentialRecord>) {
        if self.vault_refused {
            return;
        }
        self.credentials.set_vault_passkeys(records);
    }

    /// Keeps vault passkeys out for good, for a build in which the host can
    /// approve requests.
    pub fn refuse_vault_passkeys(&mut self) {
        self.vault_refused = true;
        self.credentials.set_vault_passkeys(Vec::new());
    }

    #[must_use]
    pub fn pin(&self) -> &DevicePin {
        &self.pin
    }

    /// Random bytes from the authenticator's RNG, for its UI.
    pub fn fill_random(&mut self, dest: &mut [u8]) {
        self.rng.fill_bytes(dest);
    }

    /// See [`DevicePin::set`].
    ///
    /// # Errors
    ///
    /// As [`DevicePin::set`].
    pub fn set_pin(&mut self, pin: &str) -> Result<(), PinError<S::Error>> {
        let storage = self.credentials.device_mut().storage_mut();
        self.pin.set(storage, pin, &mut self.rng)
    }

    /// See [`DevicePin::verify`]. A failure drops any NFC approval waiting
    /// for its tap.
    ///
    /// # Errors
    ///
    /// As [`DevicePin::verify`].
    pub fn verify_pin(&mut self, pin: &str, now_ms: u64) -> Result<(), PinError<S::Error>> {
        let storage = self.credentials.device_mut().storage_mut();
        let result = self.pin.verify(storage, pin, now_ms);
        if result.is_err() {
            self.arm = None;
        }
        result
    }

    /// See [`DevicePin::change`]. A failure drops any NFC approval waiting
    /// for its tap.
    ///
    /// # Errors
    ///
    /// As [`DevicePin::change`].
    pub fn change_pin(
        &mut self,
        current: &str,
        new: &str,
        now_ms: u64,
    ) -> Result<(), PinError<S::Error>> {
        let storage = self.credentials.device_mut().storage_mut();
        let result = self
            .pin
            .change(storage, current, new, now_ms, &mut self.rng);
        if result.is_err() {
            self.arm = None;
        }
        result
    }

    /// The user's NFC setting; on unless switched off. The NFC transport
    /// obeys it, the engine does not.
    #[must_use]
    pub fn nfc_enabled(&self) -> bool {
        self.nfc_enabled
    }

    /// Persists the NFC setting. Switching off drops an approval waiting for
    /// its tap.
    ///
    /// # Errors
    ///
    /// A storage failure; the setting is then unchanged.
    pub fn set_nfc_enabled(&mut self, enabled: bool) -> Result<(), StoreError<S::Error>> {
        let storage = self.credentials.device_mut().storage_mut();
        storage
            .set(NFC_KEY, vec![u8::from(enabled)])
            .map_err(StoreError::Storage)?;
        self.nfc_enabled = enabled;
        if !enabled {
            self.arm = None;
        }
        Ok(())
    }

    /// Whether the USB transport last reported being mounted by a host.
    #[must_use]
    pub fn usb_mounted(&self) -> bool {
        self.usb_mounted
    }

    /// For the USB transport to report its state.
    pub fn set_usb_mounted(&mut self, mounted: bool) {
        self.usb_mounted = mounted;
    }

    /// For a transport: the host sent a wink.
    pub fn request_wink(&mut self) {
        self.wink = true;
    }

    /// Whether a wink is waiting to be shown; clears it.
    pub fn take_wink(&mut self) -> bool {
        std::mem::take(&mut self.wink)
    }

    /// The timing of the last key operation, once.
    pub fn take_timing(&mut self) -> Option<Timing> {
        self.timing.take()
    }

    /// Ends the PIN unlock window, for example on sleep. An NFC approval
    /// waiting for its tap is dropped too.
    pub fn lock_pin(&mut self) {
        self.pin.lock();
        self.arm = None;
    }

    /// Changes how NFC collects consent. Drops any approval waiting for a tap.
    pub fn set_nfc_consent(&mut self, consent: NfcConsent) {
        self.nfc_consent = consent;
        self.arm = None;
    }

    /// Whether an approval is waiting for the second NFC tap.
    #[must_use]
    pub fn is_armed(&self, now_ms: u64) -> bool {
        self.arm.as_ref().is_some_and(|arm| arm.is_live(now_ms))
    }

    /// How long the approval still waits for the second NFC tap; 0 without
    /// one.
    #[must_use]
    pub fn arm_remaining_ms(&self, now_ms: u64) -> u64 {
        self.arm.as_ref().map_or(0, |arm| arm.remaining_ms(now_ms))
    }

    /// Withdraws an approval waiting for its tap.
    pub fn disarm(&mut self) {
        self.arm = None;
    }

    /// Hands the response of a resolved prompt to the transport that began it,
    /// once. Only the most recent one is held.
    pub fn take_response(&mut self, prompt_id: u32) -> Option<Vec<u8>> {
        match &self.response {
            Some((id, _)) if *id == prompt_id => self.response.take().map(|(_, r)| r),
            _ => None,
        }
    }

    /// The prompt waiting for an answer.
    #[must_use]
    pub fn pending(&self) -> Option<&Prompt> {
        self.pending.as_ref().map(|p| &p.prompt)
    }

    /// Handles one CTAP2 request: the command byte and its CBOR parameters.
    pub fn begin(&mut self, request: &[u8], transport: Transport, now_ms: u64) -> Outcome {
        self.dispatch(request, transport, now_ms)
            .unwrap_or_else(|status| Outcome::Done(status_response(status)))
    }

    /// [`Authenticator::begin`] for an NFC reader that cannot poll: it cannot
    /// be held, so [`NfcConsent::HeldTap`] gives way to the default two-tap.
    pub(crate) fn begin_nfc_without_polling(&mut self, request: &[u8], now_ms: u64) -> Outcome {
        let configured = self.nfc_consent;
        if configured == NfcConsent::HeldTap {
            self.nfc_consent = NfcConsent::default();
        }
        let outcome = self.begin(request, Transport::Nfc, now_ms);
        self.nfc_consent = configured;
        outcome
    }

    fn dispatch(
        &mut self,
        request: &[u8],
        transport: Transport,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        // With a host waiting, nothing else is served. An arm-only prompt has
        // none, and the second tap starts with `getInfo`.
        if self.pending().is_some_and(|prompt| !prompt.arm_only) {
            return Err(Status::ChannelBusy);
        }
        if request.len() > usize::from(MAX_MSG_SIZE) {
            return Err(Status::RequestTooLarge);
        }
        let (&command, params) = request.split_first().ok_or(Status::InvalidLength)?;
        match command {
            CMD_MAKE_CREDENTIAL => {
                if params::touch_probe(params, 0x08, 0x09)? {
                    self.probe(transport, now_ms)
                } else {
                    self.make_credential(params, transport, now_ms)
                }
            }
            CMD_GET_ASSERTION => {
                if params::touch_probe(params, 0x06, 0x07)? {
                    self.probe(transport, now_ms)
                } else {
                    self.get_assertion(params, transport, now_ms)
                }
            }
            CMD_GET_INFO => {
                let body = info::get_info(self.pin.is_set()).map_err(|_| Status::Other)?;
                let response = [&[Status::Ok.code()], body.as_slice()].concat();
                Ok(Outcome::Done(response))
            }
            CMD_SELECTION if params.is_empty() => {
                self.select_authenticator(Request::Selection, transport, now_ms)
            }
            CMD_SELECTION => Err(Status::InvalidLength),
            // Reset is only offered on the device, and the account is picked
            // there, so there is never a next assertion.
            CMD_RESET | CMD_GET_NEXT_ASSERTION => Err(Status::NotAllowed),
            _ => Err(Status::InvalidCommand),
        }
    }

    /// A zero-length `pinUvAuthParam`: the host wants a touch, then to hear
    /// whether there is a PIN. Nothing is created or signed. Over NFC the tap
    /// is the touch; a two-tap prompt here would answer the request the host
    /// sends next with "busy".
    fn probe(&mut self, transport: Transport, now_ms: u64) -> Result<Outcome, Status> {
        match transport {
            Transport::Usb => self.select_authenticator(Request::Probe, transport, now_ms),
            Transport::Nfc => Err(self.probe_status()),
        }
    }

    fn probe_status(&self) -> Status {
        if self.pin.is_set() {
            Status::PinInvalid
        } else {
            Status::PinNotSet
        }
    }

    fn select_authenticator(
        &mut self,
        request: Request,
        transport: Transport,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        let ask = Ask {
            kind: PromptKind::Selection,
            rp_id: String::new(),
            user_name: None,
            user_display_name: None,
            accounts: Vec::new(),
            request,
        };
        self.ask(ask, transport, now_ms)
    }

    fn make_credential(
        &mut self,
        params: &[u8],
        transport: Transport,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        let request = MakeCredential::parse(params)?;
        if request.uv && !self.pin.is_set() {
            return Err(Status::UnsupportedOption);
        }
        let ask = Ask {
            kind: self.register_kind(&request),
            rp_id: request.rp_id.clone(),
            user_name: request.user_name.clone(),
            user_display_name: request.user_display_name.clone(),
            accounts: Vec::new(),
            request: Request::MakeCredential(request),
        };
        self.ask(ask, transport, now_ms)
    }

    fn register_kind(&self, request: &MakeCredential) -> PromptKind {
        let hash = rp_id_hash(&request.rp_id);
        if request
            .exclude
            .iter()
            .any(|id| self.credentials.find(&hash, id).is_some())
        {
            return PromptKind::ExcludedMatch;
        }
        let device = self.credentials.device();
        if request.rk && device.replaceable(&hash, &request.user_handle).is_some() {
            PromptKind::RegisterReplacesExisting
        } else if device.is_full() {
            PromptKind::StorageFull
        } else {
            PromptKind::Register
        }
    }

    fn get_assertion(
        &mut self,
        params: &[u8],
        transport: Transport,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        let request = GetAssertion::parse(params)?;
        if request.uv && !self.pin.is_set() {
            return Err(Status::UnsupportedOption);
        }
        // Without user presence a discoverable lookup would tell any host who
        // has an account here.
        if !request.up && request.allow_list.is_none() {
            return Err(Status::InvalidOption);
        }

        let hash = rp_id_hash(&request.rp_id);
        let matches: Vec<&CredentialRecord> = match &request.allow_list {
            // The relying party already knows the user: take the first match.
            Some(list) => list
                .iter()
                .find_map(|id| self.credentials.find(&hash, id))
                .into_iter()
                .collect(),
            None => self.credentials.discoverable(&hash),
        };
        let first = *matches.first().ok_or(Status::NoCredentials)?;

        if !request.up {
            // An open PIN window says someone entered the PIN earlier, not
            // that they are here now.
            if request.uv {
                return Err(Status::OperationDenied);
            }
            let signing = Signing {
                user_present: false,
                user_verified: false,
                counter: self.credentials.current_counter(first).ok_or(Status::Other)?,
                user_selected: false,
            };
            let started = Instant::now();
            let key = first.private_key.signing_key().map_err(|_| Status::Other)?;
            let key_us = elapsed_us(started);
            let started = Instant::now();
            let response = request.response(first, &key, signing)?;
            self.timing = Some(Timing {
                operation: "GetAssertion",
                key_us,
                sign_us: elapsed_us(started),
            });
            return Ok(Outcome::Done(response));
        }

        let accounts: Vec<Account> = matches
            .iter()
            .map(|r| Account {
                user_name: r.user_name.clone(),
                user_display_name: r.user_display_name.clone(),
                source: r.source.clone(),
            })
            .collect();
        let single = accounts.len() == 1;
        let candidates = matches.iter().map(|r| r.credential_id.clone()).collect();
        let ask = Ask {
            kind: if single {
                PromptKind::SignIn
            } else {
                PromptKind::SignInPick
            },
            rp_id: request.rp_id.clone(),
            user_name: first.user_name.clone().filter(|_| single),
            user_display_name: first.user_display_name.clone().filter(|_| single),
            accounts,
            request: Request::GetAssertion {
                request,
                candidates,
            },
        };
        self.ask(ask, transport, now_ms)
    }

    /// Prompts for a request that needs the user, or completes it at once if
    /// an earlier NFC tap was approved for it.
    fn ask(&mut self, ask: Ask, transport: Transport, now_ms: u64) -> Result<Outcome, Status> {
        let not_approved = match (transport, self.nfc_consent) {
            (
                Transport::Nfc,
                NfcConsent::TwoTap {
                    not_approved_status,
                },
            ) => Some(not_approved_status),
            _ => None,
        };
        if not_approved.is_some() {
            let covered = self
                .arm
                .as_ref()
                .is_some_and(|arm| arm.covers(ask.kind, &ask.request, now_ms));
            let covering = if covered { self.arm.take() } else { None };
            if let Some(arm) = covering {
                return Ok(Outcome::Done(self.complete(
                    ask.kind,
                    ask.request,
                    &arm.account,
                )));
            }
        }
        if let Some(pending) = &self.pending {
            // Only an arm-only prompt gets here; see `dispatch`.
            return match not_approved {
                Some(status) if pending.request.repeats(&ask.request) => {
                    Ok(Outcome::Done(status_response(status)))
                }
                _ => Err(Status::ChannelBusy),
            };
        }

        let verifies = !matches!(
            ask.kind,
            PromptKind::ExcludedMatch | PromptKind::StorageFull
        );
        let prompt = Prompt {
            id: self.next_prompt_id,
            kind: ask.kind,
            transport,
            rp_id: ask.rp_id,
            user_name: ask.user_name,
            user_display_name: ask.user_display_name,
            needs_pin: verifies && ask.request.uv() && !self.pin.is_unlocked(now_ms),
            deadline_ms: now_ms.saturating_add(PROMPT_TIMEOUT_MS),
            accounts: ask.accounts,
            arm_only: not_approved.is_some(),
        };
        self.next_prompt_id = self.next_prompt_id.wrapping_add(1);
        self.pending = Some(Pending {
            prompt: prompt.clone(),
            request: ask.request,
        });
        Ok(match not_approved {
            Some(status) => Outcome::Done(status_response(status)),
            None => Outcome::Pending(prompt),
        })
    }

    /// Applies a decision and returns the response for the host. For an
    /// [`Prompt::arm_only`] prompt there is none: the result is empty.
    ///
    /// An approval at or after the deadline counts as a timeout.
    ///
    /// # Errors
    ///
    /// [`ResolveError`]; nothing changes and there is nothing to send.
    pub fn resolve(
        &mut self,
        prompt_id: u32,
        decision: Decision,
        now_ms: u64,
    ) -> Result<Vec<u8>, ResolveError> {
        let pending = self
            .pending
            .as_ref()
            .filter(|p| p.prompt.id == prompt_id)
            .ok_or(ResolveError::NoSuchPrompt)?;
        let approved = match decision {
            Decision::Approve { account, pin_ok } if now_ms < pending.prompt.deadline_ms => {
                let account = match &pending.request {
                    Request::MakeCredential(request) => request.user_handle.clone(),
                    Request::GetAssertion { candidates, .. } => candidates
                        .get(account.unwrap_or(0))
                        .ok_or(ResolveError::NoSuchAccount)?
                        .clone(),
                    Request::Selection | Request::Probe => Vec::new(),
                };
                let verifies = !matches!(
                    pending.prompt.kind,
                    PromptKind::ExcludedMatch | PromptKind::StorageFull
                );
                let user_verified = self.pin.is_set() && (pin_ok || self.pin.is_unlocked(now_ms));
                if verifies && pending.request.uv() && !user_verified {
                    return Err(ResolveError::PinRequired);
                }
                Ok((account, user_verified))
            }
            Decision::Approve { .. } | Decision::Timeout => Err(Status::UserActionTimeout),
            Decision::Deny => Err(Status::OperationDenied),
            Decision::Cancel => Err(Status::KeepaliveCancel),
        };

        let Pending { prompt, request } = self.pending.take().ok_or(ResolveError::NoSuchPrompt)?;
        // A refusal also withdraws what was approved before.
        if decision == Decision::Deny {
            self.arm = None;
        }
        if prompt.arm_only {
            if let Ok((account, user_verified)) = approved {
                self.arm = Some(Arm::new(
                    prompt.kind,
                    &request,
                    account,
                    user_verified,
                    now_ms,
                ));
            }
            return Ok(Vec::new());
        }
        let response = match approved {
            Ok((account, _)) => self.complete(prompt.kind, request, &account),
            Err(status) => status_response(status),
        };
        self.response = Some((prompt.id, response.clone()));
        Ok(response)
    }

    /// Ends the pending prompt once its deadline has passed, returning the
    /// response for the host, if one is waiting.
    pub fn tick(&mut self, now_ms: u64) -> Option<Vec<u8>> {
        let prompt = self.pending()?;
        if now_ms < prompt.deadline_ms {
            return None;
        }
        let id = prompt.id;
        self.resolve(id, Decision::Timeout, now_ms)
            .ok()
            .filter(|response| !response.is_empty())
    }

    /// Carries out an approved request. `account` is the picked credential ID
    /// of a sign-in; any verification `request` asked for has happened.
    fn complete(&mut self, kind: PromptKind, request: Request, account: &[u8]) -> Vec<u8> {
        let response = match (kind, request) {
            (PromptKind::ExcludedMatch, _) => Err(Status::CredentialExcluded),
            (PromptKind::StorageFull, _) => Err(Status::KeyStoreFull),
            (_, Request::MakeCredential(request)) => self.create_credential(request),
            (_, Request::GetAssertion { request, .. }) => {
                self.sign_assertion(&request, account, kind == PromptKind::SignInPick)
            }
            (_, Request::Selection) => Ok(status_response(Status::Ok)),
            (_, Request::Probe) => Err(self.probe_status()),
        };
        response.unwrap_or_else(status_response)
    }

    fn sign_assertion(
        &mut self,
        request: &GetAssertion,
        credential_id: &[u8],
        user_selected: bool,
    ) -> Result<Vec<u8>, Status> {
        let hash = rp_id_hash(&request.rp_id);
        // A sync or a delete may have removed it while the user decided.
        let record = self
            .credentials
            .find(&hash, credential_id)
            .ok_or(Status::NoCredentials)?
            .clone();
        let started = Instant::now();
        let key = record
            .private_key
            .signing_key()
            .map_err(|_| Status::Other)?;
        let key_us = elapsed_us(started);
        let counter = self
            .credentials
            .record_use(&hash, credential_id)
            .map_err(|_| Status::Other)?;
        let signing = Signing {
            user_present: true,
            user_verified: request.uv,
            counter,
            user_selected,
        };
        let started = Instant::now();
        let response = request.response(&record, &key, signing);
        self.timing = Some(Timing {
            operation: "GetAssertion",
            key_us,
            sign_us: elapsed_us(started),
        });
        response
    }

    /// Generates, persists and attests a new credential. `request.uv` has been
    /// satisfied by the caller.
    fn create_credential(&mut self, request: MakeCredential) -> Result<Vec<u8>, Status> {
        let started = Instant::now();
        let key = rng::signing_key(&mut self.rng);
        let key_us = elapsed_us(started);
        let credential_id = rng::credential_id(&mut self.rng).into_bytes().to_vec();
        let started = Instant::now();
        let response = request.response(&credential_id, &key, request.uv)?;
        self.timing = Some(Timing {
            operation: "MakeCredential",
            key_us,
            sign_us: elapsed_us(started),
        });
        let record = CredentialRecord {
            source: Source::Device,
            credential_id,
            rp_id_hash: rp_id_hash(&request.rp_id),
            rp_id: request.rp_id,
            user_handle: request.user_handle,
            user_name: request.user_name,
            user_display_name: request.user_display_name,
            rp_name: request.rp_name,
            private_key: PrivateKey::from_signing_key(&key).map_err(|_| Status::Other)?,
            algorithm: Algorithm::Es256,
            discoverable: request.rk,
            counter: 0,
            created_seq: 0,
            creation_date: None,
        };
        self.credentials
            .device_mut()
            .insert(record)
            .map_err(|error| match error {
                StoreError::Full => Status::KeyStoreFull,
                _ => Status::Other,
            })?;
        Ok(response)
    }
}

#[cfg(test)]
mod assertion_tests;
#[cfg(test)]
mod tests;
