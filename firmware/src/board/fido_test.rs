//! `fido-test-approve` only: the host answers the pending FIDO prompt in place
//! of a press, through the same consent path (PIN check included), or starts
//! NFC mode as the device's PIN screen does.

use std::sync::Arc;

use bhk_core::fido::{answer_pending, FidoLink, PromptAnswer};
use device_link::{from_cbor, FidoTestDecision, FIDO_TEST_APPLIED, FIDO_TEST_LOG_PREFIX};

use super::platform::BoardFido;

/// `MessageType::FidoTestDecision`. The outcome is logged for the host; the
/// payload never is, as it may carry the PIN. `None`: no security key this
/// boot.
pub fn decision_handler(payload: &[u8], fido: Option<&BoardFido>) {
    let decision = match from_cbor::<FidoTestDecision>(payload) {
        Ok(decision) => decision,
        Err(_) => {
            log::error!("{FIDO_TEST_LOG_PREFIX}malformed decision");
            return;
        }
    };
    let Some(fido) = fido else {
        log::warn!("{FIDO_TEST_LOG_PREFIX}refused: no security key this boot");
        return;
    };
    let mut link = Arc::clone(fido);
    let outcome = match decision {
        FidoTestDecision::Approve { account_index, pin } => answer_pending(
            &mut link,
            PromptAnswer::Approve { account: account_index.map(usize::from), pin },
        ),
        FidoTestDecision::Deny => answer_pending(&mut link, PromptAnswer::Deny),
        FidoTestDecision::NfcMode { pin } => link.start_nfc_mode(&pin),
        FidoTestDecision::EndNfcMode => {
            link.end_nfc_mode();
            Ok(())
        }
    };
    match outcome {
        Ok(()) => log::info!("{FIDO_TEST_LOG_PREFIX}{FIDO_TEST_APPLIED}"),
        Err(e) => log::warn!("{FIDO_TEST_LOG_PREFIX}refused: {e}"),
    }
}
