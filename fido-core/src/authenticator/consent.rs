//! What a pending request will do once approved, and the NFC two-tap arming.
//!
//! An NFC reader cannot be held waiting for the user, so under
//! [`NfcConsent::TwoTap`] the first tap is refused and only leaves a prompt.
//! Approving it stores an [`Arm`], which the next matching tap consumes.

use crate::credential::rp_id_hash;
use crate::get_assertion::GetAssertion;
use crate::make_credential::MakeCredential;
use crate::status::Status;

use super::PromptKind;

/// How long an approval waits for the second tap.
pub const ARM_TIMEOUT_MS: u64 = 30 * 1000;

/// How consent is collected for NFC requests that need the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfcConsent {
    /// Refuse the first tap with `not_approved_status`; approval arms the
    /// next one.
    TwoTap { not_approved_status: Status },
    /// The reader keeps the tag in the field and polls, as over USB.
    HeldTap,
}

impl Default for NfcConsent {
    fn default() -> Self {
        Self::TwoTap {
            not_approved_status: Status::OperationDenied,
        }
    }
}

/// What of a registration was shown to the user or decides what gets stored,
/// beyond the relying party and user handle.
#[derive(PartialEq, Eq)]
struct Registration {
    rk: bool,
    user_name: Option<String>,
    user_display_name: Option<String>,
}

impl Registration {
    fn of(request: &MakeCredential) -> Self {
        Self {
            rk: request.rk,
            user_name: request.user_name.clone(),
            user_display_name: request.user_display_name.clone(),
        }
    }
}

/// A request that needs the user.
pub(super) enum Request {
    MakeCredential(MakeCredential),
    GetAssertion {
        request: GetAssertion,
        /// Credential IDs, in the order the accounts are offered.
        candidates: Vec<Vec<u8>>,
    },
    Selection,
    /// The zero-length `pinUvAuthParam` touch probe.
    Probe,
}

impl Request {
    pub(super) fn uv(&self) -> bool {
        match self {
            Self::MakeCredential(request) => request.uv,
            Self::GetAssertion { request, .. } => request.uv,
            Self::Selection | Self::Probe => false,
        }
    }

    fn rp_id_hash(&self) -> Option<[u8; 32]> {
        match self {
            Self::MakeCredential(request) => Some(rp_id_hash(&request.rp_id)),
            Self::GetAssertion { request, .. } => Some(rp_id_hash(&request.rp_id)),
            Self::Selection | Self::Probe => None,
        }
    }

    /// Whether `other` is the same request sent again.
    pub(super) fn repeats(&self, other: &Self) -> bool {
        self.rp_id_hash() == other.rp_id_hash()
            && self.uv() == other.uv()
            && match (self, other) {
                (Self::MakeCredential(a), Self::MakeCredential(b)) => {
                    a.user_handle == b.user_handle && Registration::of(a) == Registration::of(b)
                }
                (
                    Self::GetAssertion { candidates: a, .. },
                    Self::GetAssertion { candidates: b, .. },
                ) => a == b,
                (Self::Selection, Self::Selection) => true,
                _ => false,
            }
    }
}

/// A single-use approval for the next matching NFC request.
pub(super) struct Arm {
    kind: PromptKind,
    rp_id_hash: Option<[u8; 32]>,
    /// The user handle of a registration, or the picked credential ID.
    pub(super) account: Vec<u8>,
    /// `Some` for a registration.
    registration: Option<Registration>,
    /// The PIN was verified for the approval.
    uv: bool,
    expires_ms: u64,
}

impl Arm {
    pub(super) fn new(
        kind: PromptKind,
        request: &Request,
        account: Vec<u8>,
        uv: bool,
        now_ms: u64,
    ) -> Self {
        Self {
            kind,
            rp_id_hash: request.rp_id_hash(),
            account,
            registration: match request {
                Request::MakeCredential(request) => Some(Registration::of(request)),
                _ => None,
            },
            uv,
            expires_ms: now_ms.saturating_add(ARM_TIMEOUT_MS),
        }
    }

    pub(super) fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.expires_ms.saturating_sub(now_ms)
    }

    pub(super) fn is_live(&self, now_ms: u64) -> bool {
        now_ms < self.expires_ms
    }

    /// Whether this approval covers `request`, which would prompt as `kind`.
    pub(super) fn covers(&self, kind: PromptKind, request: &Request, now_ms: u64) -> bool {
        self.is_live(now_ms)
            && self.rp_id_hash == request.rp_id_hash()
            && (self.uv || !request.uv())
            && match request {
                Request::MakeCredential(request) => {
                    self.kind == kind
                        && self.account == request.user_handle
                        && self.registration == Some(Registration::of(request))
                }
                // A registration's account is a user handle the host chose, so
                // it must never be read as a credential ID.
                Request::GetAssertion { candidates, .. } => {
                    matches!(self.kind, PromptKind::SignIn | PromptKind::SignInPick)
                        && candidates.contains(&self.account)
                }
                Request::Selection => self.kind == PromptKind::Selection,
                // Answered at once over NFC, so never armed.
                Request::Probe => false,
            }
    }
}
