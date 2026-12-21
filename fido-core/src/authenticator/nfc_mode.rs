//! NFC mode: the only way a request over NFC gets approved.
//!
//! An NFC reader cannot be held waiting for the user, and Android treats a
//! refusal as final. So consent comes first. The user presses the extra button
//! and enters the PIN ([`Authenticator::start_nfc_mode`]), or, while the PIN is
//! still cached, only presses it
//! ([`Authenticator::start_nfc_mode_unlocked`]); for
//! [`NFC_MODE_TIMEOUT_MS`] the next registration or sign-in over NFC is then
//! carried out at once, as one verified operation, and ends the mode.
//!
//! A sign-in without an `allowList` that matches several accounts says so
//! (`numberOfCredentials`), and `getNextAssertion` returns the others, most
//! recently used first, for the client to list (CTAP 2.0 sections 5.2 and 5.3).
//! That is part of the same operation: it needs no NFC mode, but any other
//! command, a new `SELECT`, 30 s without a call, or anything that ends NFC mode
//! drops what is left.
//!
//! What does not use the mode up: `getInfo`, `authenticatorSelection`, the
//! zero-length `pinUvAuthParam` touch probe, an unprompted `up=false`
//! pre-flight, and any request that finds no credential or fails to parse.
//! None of them creates or signs anything for the user.
//!
//! A request that needs the user while the mode is off is refused
//! (`OPERATION_DENIED`) and leaves an [`NfcNotice::NeedsNfcMode`] for the
//! screen. Nothing is remembered for a later tap.

use std::collections::VecDeque;

use rand_core::CryptoRngCore;

use crate::get_assertion::GetAssertion;
use crate::pin::PinError;
use crate::status::Status;
use crate::store::FidoStore;

use super::consent::Request;
use super::{status_response, Ask, Authenticator, Claims, Listing, Outcome, PromptKind};

/// How long NFC mode lasts if nothing uses it.
pub const NFC_MODE_TIMEOUT_MS: u64 = 60 * 1000;

/// How long `getNextAssertion` is accepted after the call before it.
pub const NEXT_ASSERTION_TIMEOUT_MS: u64 = 30 * 1000;

/// A sign-in with accounts the client has yet to fetch.
pub(super) struct NextAssertions {
    request: GetAssertion,
    /// Credential IDs not yet signed with, in order.
    remaining: VecDeque<Vec<u8>>,
    claims: Claims,
    deadline_ms: u64,
}

/// What an NFC tap did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfcOperation {
    Register,
    /// A registration that replaced the passkey stored for the same account.
    ReplacePasskey,
    SignIn,
}

/// How it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfcOutcome {
    Succeeded,
    /// The relying party already knows a credential on this device.
    AlreadyRegistered,
    StorageFull,
    Failed,
}

/// Something the screen should tell the user about NFC, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NfcNotice {
    /// A tap used the mode up.
    Done {
        operation: NfcOperation,
        outcome: NfcOutcome,
        rp_id: String,
        /// The user name, else the display name, of the account. `None` also
        /// if the client chooses.
        account: Option<String>,
        /// The client was offered several accounts, and which one it signs in
        /// with is not known here.
        client_chooses: bool,
    },
    /// A tap needed the user while NFC mode was off.
    NeedsNfcMode { rp_id: String },
}

/// Why NFC mode did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NfcModeError<E> {
    /// NFC is switched off in Settings.
    NfcOff,
    /// The PIN was not accepted, or none is set.
    Pin(PinError<E>),
    /// The PIN is not cached, so it has to be entered.
    PinRequired,
}

impl<S: FidoStore, R: CryptoRngCore> Authenticator<S, R> {
    /// Starts NFC mode after verifying `pin`, which counts as an attempt like
    /// any other and opens the unlock window like any other.
    ///
    /// # Errors
    ///
    /// [`NfcModeError`]. A PIN that is not accepted ends NFC mode; with NFC
    /// off the mode stays as it was.
    pub fn start_nfc_mode(
        &mut self,
        pin: &str,
        now_ms: u64,
    ) -> Result<(), NfcModeError<S::Error>> {
        if !self.nfc_enabled {
            return Err(NfcModeError::NfcOff);
        }
        self.verify_pin(pin, now_ms).map_err(NfcModeError::Pin)?;
        self.enter_nfc_mode(now_ms);
        Ok(())
    }

    /// Starts NFC mode inside the unlock window, without the PIN. The window
    /// is not extended, and the mode ends with it at the latest.
    ///
    /// # Errors
    ///
    /// [`NfcModeError`]; the mode stays as it was.
    pub fn start_nfc_mode_unlocked(&mut self, now_ms: u64) -> Result<(), NfcModeError<S::Error>> {
        if !self.nfc_enabled {
            return Err(NfcModeError::NfcOff);
        }
        if !self.pin.is_unlocked(now_ms) {
            return Err(NfcModeError::PinRequired);
        }
        self.enter_nfc_mode(now_ms);
        let window_end = self.pin.unlocked_until();
        self.nfc_mode_until = self.nfc_mode_until.map(|until| until.min(window_end));
        Ok(())
    }

    fn enter_nfc_mode(&mut self, now_ms: u64) {
        self.nfc_mode_until = Some(now_ms.saturating_add(NFC_MODE_TIMEOUT_MS));
        self.next_assertions = None;
        self.nfc_notice = None;
        self.last_nfc_notice = None;
    }

    /// Ends NFC mode without using it, and whatever a tap left to fetch.
    pub fn end_nfc_mode(&mut self) {
        self.nfc_mode_until = None;
        self.next_assertions = None;
    }

    /// For the NFC binding: the client selected the application anew.
    pub(crate) fn forget_next_assertions(&mut self) {
        self.next_assertions = None;
    }

    /// Whether the next registration or sign-in over NFC will be carried out.
    #[must_use]
    pub fn is_nfc_mode(&self, now_ms: u64) -> bool {
        self.nfc_mode_until.is_some_and(|until| now_ms < until)
    }

    /// How long NFC mode still lasts; 0 when it is off.
    #[must_use]
    pub fn nfc_mode_remaining_ms(&self, now_ms: u64) -> u64 {
        self.nfc_mode_until
            .map_or(0, |until| until.saturating_sub(now_ms))
    }

    /// What NFC last had to say, once.
    pub fn take_nfc_notice(&mut self) -> Option<NfcNotice> {
        self.nfc_notice.take()
    }

    /// The latest notice, also after it was taken; none once NFC mode starts.
    #[must_use]
    pub fn last_nfc_notice(&self) -> Option<&NfcNotice> {
        self.last_nfc_notice.as_ref()
    }

    fn notify(&mut self, notice: NfcNotice) {
        self.last_nfc_notice = Some(notice.clone());
        self.nfc_notice = Some(notice);
    }

    /// A request that needs the user, arriving over NFC.
    pub(super) fn ask_nfc(&mut self, ask: Ask, now_ms: u64) -> Result<Outcome, Status> {
        if !self.is_nfc_mode(now_ms) {
            self.notify(NfcNotice::NeedsNfcMode { rp_id: ask.rp_id });
            return Err(Status::OperationDenied);
        }
        let Ask {
            kind,
            rp_id,
            user_name,
            user_display_name,
            accounts,
            request,
        } = ask;
        let account_name = |user: Option<String>, display: Option<String>| user.or(display);
        let mut next = None;
        let (account, who) = match &request {
            // Nothing was created or signed: the mode stays.
            Request::Selection => return Ok(Outcome::Done(status_response(Status::Ok))),
            Request::Probe => return Err(self.probe_status()),
            Request::MakeCredential(request) => (
                request.user_handle.clone(),
                account_name(user_name, user_display_name),
            ),
            // The most recently used account first. With several, the client
            // fetches the others and asks the user.
            Request::GetAssertion {
                request,
                candidates,
            } => {
                let (first, others) = candidates.split_first().ok_or(Status::NoCredentials)?;
                let who = if others.is_empty() {
                    let only = accounts.first();
                    account_name(
                        only.and_then(|a| a.user_name.clone()),
                        only.and_then(|a| a.user_display_name.clone()),
                    )
                } else {
                    next = Some(NextAssertions {
                        request: request.clone(),
                        remaining: others.iter().cloned().collect(),
                        claims: Claims {
                            verified: true,
                            picked: false,
                            accounts: None,
                        },
                        deadline_ms: now_ms.saturating_add(NEXT_ASSERTION_TIMEOUT_MS),
                    });
                    None
                };
                (first.clone(), who)
            }
        };
        let operation = match kind {
            PromptKind::RegisterReplacesExisting => NfcOperation::ReplacePasskey,
            PromptKind::SignIn | PromptKind::SignInPick => NfcOperation::SignIn,
            _ => NfcOperation::Register,
        };

        // One operation, whatever its outcome. The PIN was checked to start.
        self.nfc_mode_until = None;
        let response = self.complete(
            kind,
            request,
            &account,
            Claims {
                verified: true,
                picked: false,
                accounts: next.as_ref().map(|n| n.remaining.len() + 1),
            },
        );
        let outcome = match response.first().copied() {
            Some(code) if code == Status::Ok.code() => NfcOutcome::Succeeded,
            Some(code) if code == Status::CredentialExcluded.code() => {
                NfcOutcome::AlreadyRegistered
            }
            Some(code) if code == Status::KeyStoreFull.code() => NfcOutcome::StorageFull,
            _ => NfcOutcome::Failed,
        };
        let client_chooses = next.is_some() && outcome == NfcOutcome::Succeeded;
        if client_chooses {
            self.next_assertions = next;
        }
        self.notify(NfcNotice::Done {
            operation,
            outcome,
            rp_id,
            account: who,
            client_chooses,
        });
        Ok(Outcome::Done(response))
    }

    /// `authenticatorGetNextAssertion`. `sequence` is what the previous
    /// command left, already dropped.
    pub(super) fn next_assertion(
        &mut self,
        sequence: Option<NextAssertions>,
        now_ms: u64,
    ) -> Result<Outcome, Status> {
        let mut sequence = sequence
            .filter(|s| now_ms <= s.deadline_ms)
            .ok_or(Status::NotAllowed)?;
        let credential_id = sequence.remaining.pop_front().ok_or(Status::NotAllowed)?;
        let response = self.sign_assertion(
            &sequence.request,
            &credential_id,
            sequence.claims,
            Listing::Offered,
        )?;
        if !sequence.remaining.is_empty() {
            sequence.deadline_ms = now_ms.saturating_add(NEXT_ASSERTION_TIMEOUT_MS);
            self.next_assertions = Some(sequence);
        }
        Ok(Outcome::Done(response))
    }
}
