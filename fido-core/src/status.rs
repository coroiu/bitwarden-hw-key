//! CTAP2 status codes: the first byte of every `authenticator*` response.
//!
//! `CTAPHID` transport errors (`ERR_INVALID_SEQ` and friends) belong to the
//! transport layer, not here.

/// A CTAP status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    /// `CTAP2_OK`
    Ok = 0x00,
    /// `CTAP1_ERR_INVALID_COMMAND`
    InvalidCommand = 0x01,
    /// `CTAP1_ERR_INVALID_PARAMETER`
    InvalidParameter = 0x02,
    /// `CTAP1_ERR_INVALID_LENGTH`
    InvalidLength = 0x03,
    /// `CTAP1_ERR_CHANNEL_BUSY`: another request is already pending.
    ChannelBusy = 0x06,
    /// `CTAP2_ERR_CBOR_UNEXPECTED_TYPE`
    CborUnexpectedType = 0x11,
    /// `CTAP2_ERR_INVALID_CBOR`
    InvalidCbor = 0x12,
    /// `CTAP2_ERR_MISSING_PARAMETER`
    MissingParameter = 0x14,
    /// `CTAP2_ERR_CREDENTIAL_EXCLUDED`
    CredentialExcluded = 0x19,
    /// `CTAP2_ERR_UNSUPPORTED_ALGORITHM`
    UnsupportedAlgorithm = 0x26,
    /// `CTAP2_ERR_OPERATION_DENIED`
    OperationDenied = 0x27,
    /// `CTAP2_ERR_KEY_STORE_FULL`
    KeyStoreFull = 0x28,
    /// `CTAP2_ERR_UNSUPPORTED_OPTION`
    UnsupportedOption = 0x2B,
    /// `CTAP2_ERR_INVALID_OPTION`
    InvalidOption = 0x2C,
    /// `CTAP2_ERR_KEEPALIVE_CANCEL`
    KeepaliveCancel = 0x2D,
    /// `CTAP2_ERR_NO_CREDENTIALS`
    NoCredentials = 0x2E,
    /// `CTAP2_ERR_USER_ACTION_TIMEOUT`
    UserActionTimeout = 0x2F,
    /// `CTAP2_ERR_NOT_ALLOWED`
    NotAllowed = 0x30,
    /// `CTAP2_ERR_PIN_INVALID`
    PinInvalid = 0x31,
    /// `CTAP2_ERR_PIN_NOT_SET`
    PinNotSet = 0x35,
    /// `CTAP2_ERR_REQUEST_TOO_LARGE`
    RequestTooLarge = 0x39,
    /// `CTAP1_ERR_OTHER`
    Other = 0x7F,
}

impl Status {
    /// The byte sent on the wire.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

#[cfg(test)]
mod tests {
    use super::Status;

    #[test]
    fn codes_match_the_ctap_specification() {
        let table = [
            (Status::Ok, 0x00),
            (Status::InvalidCommand, 0x01),
            (Status::InvalidParameter, 0x02),
            (Status::InvalidLength, 0x03),
            (Status::ChannelBusy, 0x06),
            (Status::CborUnexpectedType, 0x11),
            (Status::InvalidCbor, 0x12),
            (Status::MissingParameter, 0x14),
            (Status::CredentialExcluded, 0x19),
            (Status::UnsupportedAlgorithm, 0x26),
            (Status::OperationDenied, 0x27),
            (Status::KeyStoreFull, 0x28),
            (Status::UnsupportedOption, 0x2B),
            (Status::InvalidOption, 0x2C),
            (Status::KeepaliveCancel, 0x2D),
            (Status::NoCredentials, 0x2E),
            (Status::UserActionTimeout, 0x2F),
            (Status::NotAllowed, 0x30),
            (Status::PinInvalid, 0x31),
            (Status::PinNotSet, 0x35),
            (Status::RequestTooLarge, 0x39),
            (Status::Other, 0x7F),
        ];
        for (status, code) in table {
            assert_eq!(status.code(), code, "{status:?}");
        }
    }
}
