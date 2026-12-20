//! What a pending request will do once approved.

use crate::get_assertion::GetAssertion;
use crate::make_credential::MakeCredential;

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
}
