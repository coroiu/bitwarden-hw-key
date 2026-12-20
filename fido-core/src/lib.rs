//! Platform-free FIDO2 (CTAP2) authenticator core.
//!
//! # D1: our own CTAP2 engine on `ciborium`, no adopted framework
//!
//! - `fido-authenticator` (SoloKeys/Nitrokey) was rejected: it needs Trussed,
//!   a second platform abstraction with its own store, UI and RNG traits plus
//!   littlefs2 C bindings, crossing our `Platform` seam, and its
//!   user-presence model blocks.
//! - `OpenSK`'s library was rejected: git-only and large, ships its own
//!   persistent store and a blocking user-presence `Env`, and has no NFC APDU
//!   layer.
//! - `ctap-types` alone was rejected: tied to `heapless`/`cbor-smol` with
//!   fixed capacities and API churn, while our command set is six commands and
//!   `ciborium` is already proven on xtensa in this tree.
//!
//! The cost is that CTAP correctness is ours. The mitigation is byte-exact
//! canonical-CBOR tests here, plus driving the engine with a real client
//! (`python-fido2`) through the emulator.

pub mod authenticator;
pub mod cbor;
pub mod credential;
pub mod credential_set;
pub mod ctaphid;
mod get_assertion;
pub mod info;
mod make_credential;
pub mod nfc;
mod params;
pub mod pin;
pub mod rng;
pub mod status;
pub mod store;
#[cfg(any(test, feature = "test-client"))]
pub mod test_client;

/// The one authenticator a device has, shared by its transports and its UI.
pub type Shared<S, R> = std::sync::Arc<std::sync::Mutex<authenticator::Authenticator<S, R>>>;
