//! `fido-test-approve` only: the host answers the pending FIDO prompt in place
//! of a press, through the same consent path (PIN check included).

use std::sync::Arc;

use bhk_core::fido::{answer_pending, PromptAnswer};
use device_link::{from_cbor, FidoTestDecision, FIDO_TEST_APPLIED, FIDO_TEST_LOG_PREFIX};

use super::platform::BoardFido;

/// `MessageType::FidoTestDecision`. The outcome is logged for the host; the
/// payload never is, as it may carry the PIN. `None`: no security key this
/// boot.
pub fn decision_handler(payload: &[u8], fido: Option<&BoardFido>) {
    let answer = match from_cbor::<FidoTestDecision>(payload) {
        Ok(FidoTestDecision::Approve { account_index, pin }) => {
            PromptAnswer::Approve { account: account_index.map(usize::from), pin }
        }
        Ok(FidoTestDecision::Deny) => PromptAnswer::Deny,
        Err(_) => {
            log::error!("{FIDO_TEST_LOG_PREFIX}malformed decision");
            return;
        }
    };
    let Some(fido) = fido else {
        log::warn!("{FIDO_TEST_LOG_PREFIX}refused: no security key this boot");
        return;
    };
    match answer_pending(&mut Arc::clone(fido), answer) {
        Ok(()) => log::info!("{FIDO_TEST_LOG_PREFIX}{FIDO_TEST_APPLIED}"),
        Err(e) => log::warn!("{FIDO_TEST_LOG_PREFIX}refused: {e}"),
    }
}
