//! The CTAP2 engine and its non-blocking consent flow (D6).
//!
//! Nothing here waits. [`Authenticator::begin`] either answers at once or
//! returns a [`Prompt`]; the UI later calls [`Authenticator::resolve`], and
//! [`Authenticator::tick`] ends a prompt nobody answered. At most one prompt
//! is pending; any request in the meantime is answered
//! `CTAP1_ERR_CHANNEL_BUSY`.
//!
//! Every `now_ms` is the same monotonic millisecond count that
//! [`crate::pin`] uses. Every response is a status byte, followed by the CBOR
//! body on success.

use rand_core::CryptoRngCore;

use crate::credential::{rp_id_hash, Algorithm, CredentialRecord, PrivateKey, Source};
use crate::credential_set::CredentialSet;
use crate::info::{self, MAX_MSG_SIZE};
use crate::make_credential::MakeCredential;
use crate::pin::{DevicePin, PinError};
use crate::rng;
use crate::status::Status;
use crate::store::{DeviceCredentialStore, FidoStore, StoreError};

/// How long the user has to answer a prompt.
pub const PROMPT_TIMEOUT_MS: u64 = 30 * 1000;

const CMD_MAKE_CREDENTIAL: u8 = 0x01;
const CMD_GET_INFO: u8 = 0x04;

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
}

/// A request waiting for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Never reused while this authenticator lives.
    pub id: u32,
    pub kind: PromptKind,
    pub transport: Transport,
    pub rp_id: String,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    /// Verification was requested and the PIN window was closed when the
    /// request arrived.
    pub needs_pin: bool,
    pub deadline_ms: u64,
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
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoSuchPrompt => "no such prompt is pending",
            Self::PinRequired => "approval needs the PIN",
        })
    }
}

impl std::error::Error for ResolveError {}

struct Pending {
    prompt: Prompt,
    request: MakeCredential,
}

/// The authenticator: credentials, PIN and the pending request.
pub struct Authenticator<S, R> {
    credentials: CredentialSet<S>,
    pin: DevicePin,
    rng: R,
    pending: Option<Pending>,
    next_prompt_id: u32,
}

fn status_response(status: Status) -> Vec<u8> {
    vec![status.code()]
}

impl<S: FidoStore, R: CryptoRngCore> Authenticator<S, R> {
    /// Loads whatever `storage` holds, with no vault passkeys.
    pub fn new(storage: S, rng: R, now_ms: u64) -> Self {
        let pin = DevicePin::load(&storage, now_ms);
        Self {
            credentials: CredentialSet::new(DeviceCredentialStore::open(storage)),
            pin,
            rng,
            pending: None,
            next_prompt_id: 1,
        }
    }

    #[must_use]
    pub fn credentials(&self) -> &CredentialSet<S> {
        &self.credentials
    }

    /// Replaces the vault passkeys. Never touches device passkeys.
    pub fn set_vault_passkeys(&mut self, records: Vec<CredentialRecord>) {
        self.credentials.set_vault_passkeys(records);
    }

    #[must_use]
    pub fn pin(&self) -> &DevicePin {
        &self.pin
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

    /// See [`DevicePin::verify`].
    ///
    /// # Errors
    ///
    /// As [`DevicePin::verify`].
    pub fn verify_pin(&mut self, pin: &str, now_ms: u64) -> Result<(), PinError<S::Error>> {
        let storage = self.credentials.device_mut().storage_mut();
        self.pin.verify(storage, pin, now_ms)
    }

    /// Ends the PIN unlock window, for example on sleep.
    pub fn lock_pin(&mut self) {
        self.pin.lock();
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

    fn dispatch(
        &mut self,
        request: &[u8],
        transport: Transport,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        if self.pending.is_some() {
            return Err(Status::ChannelBusy);
        }
        if request.len() > usize::from(MAX_MSG_SIZE) {
            return Err(Status::RequestTooLarge);
        }
        let (&command, params) = request.split_first().ok_or(Status::InvalidLength)?;
        match command {
            CMD_MAKE_CREDENTIAL => self.make_credential(params, transport, now_ms),
            CMD_GET_INFO => {
                let body = info::get_info(self.pin.is_set()).map_err(|_| Status::Other)?;
                let response = [&[Status::Ok.code()], body.as_slice()].concat();
                Ok(Outcome::Done(response))
            }
            _ => Err(Status::InvalidCommand),
        }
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

        let kind = self.register_kind(&request);
        let creates = matches!(
            kind,
            PromptKind::Register | PromptKind::RegisterReplacesExisting
        );
        let prompt = Prompt {
            id: self.next_prompt_id,
            kind,
            transport,
            rp_id: request.rp_id.clone(),
            user_name: request.user_name.clone(),
            user_display_name: request.user_display_name.clone(),
            needs_pin: creates && request.uv && !self.pin.is_unlocked(now_ms),
            deadline_ms: now_ms.saturating_add(PROMPT_TIMEOUT_MS),
        };
        self.next_prompt_id = self.next_prompt_id.wrapping_add(1);
        self.pending = Some(Pending {
            prompt: prompt.clone(),
            request,
        });
        Ok(Outcome::Pending(prompt))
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

    /// Applies a decision and returns the response for the host.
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
        let status = match decision {
            Decision::Deny => Status::OperationDenied,
            Decision::Timeout => Status::UserActionTimeout,
            Decision::Cancel => Status::KeepaliveCancel,
            Decision::Approve { .. } if now_ms >= pending.prompt.deadline_ms => {
                Status::UserActionTimeout
            }
            Decision::Approve { pin_ok, .. } => match pending.prompt.kind {
                PromptKind::ExcludedMatch => Status::CredentialExcluded,
                PromptKind::StorageFull => Status::KeyStoreFull,
                PromptKind::Register | PromptKind::RegisterReplacesExisting => {
                    let uv = pending.request.uv;
                    let verified = self.pin.is_set() && (pin_ok || self.pin.is_unlocked(now_ms));
                    if uv && !verified {
                        return Err(ResolveError::PinRequired);
                    }
                    let pending = self.pending.take().ok_or(ResolveError::NoSuchPrompt)?;
                    return Ok(self
                        .create_credential(pending.request)
                        .unwrap_or_else(status_response));
                }
            },
        };
        self.pending = None;
        Ok(status_response(status))
    }

    /// Ends the pending prompt once its deadline has passed, returning the
    /// response for the host.
    pub fn tick(&mut self, now_ms: u64) -> Option<Vec<u8>> {
        let prompt = self.pending()?;
        if now_ms < prompt.deadline_ms {
            return None;
        }
        let id = prompt.id;
        self.resolve(id, Decision::Timeout, now_ms).ok()
    }

    /// Generates, persists and attests a new credential. `request.uv` has been
    /// satisfied by the caller.
    fn create_credential(&mut self, request: MakeCredential) -> Result<Vec<u8>, Status> {
        let key = rng::signing_key(&mut self.rng);
        let credential_id = rng::credential_id(&mut self.rng).into_bytes().to_vec();
        let response = request.response(&credential_id, &key, request.uv)?;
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
mod tests;
