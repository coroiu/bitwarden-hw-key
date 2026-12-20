//! Vault read: sync + decrypt ciphers, mapped to `push_protocol::Credential`.
//!
//! This is deliberately a thin SDK edge (`sync_and_decrypt`) plus a pure,
//! heavily-unit-tested mapping function (`cipher_view_to_credential`). See
//! `crate::vault_routes` for the HTTP surface built on top of this, and
//! `crate::state::VaultCredentialStore` for where the resulting
//! `Credential`s (WITH plaintext passwords) are held server-side.
//!
//! ## SDK signature confirmations (pinned rev 99ffb6ef, sdk-internal)
//!
//! - `Client::sync()` (via `bitwarden_sync::SyncClientExt`, already pinned
//!   as a dependency by eml.1) returns a `SyncClient`. Per the eml.1 delta,
//!   `SyncClient::sync(SyncRequest) -> Result<bool, SyncError>` -- the
//!   `bool` says whether a full sync ran (`true`) or was skipped because the
//!   server's revision date wasn't newer than the last recorded sync
//!   (`false`). It is NOT the sync payload. The payload only reaches this
//!   process via a registered `SyncHandler::on_sync(&SyncResponseModel)`
//!   callback -- there is no "fetch last sync response" getter on
//!   `SyncClient`.
//! - We use `SyncRequest { force: true, .. }` specifically because this
//!   server never persists a `last_sync` timestamp (each login builds a
//!   fresh in-memory `Client` -- see `crate::state::build_client`), so a
//!   revision-date skip would (at best) be a no-op and (at worst) mean the
//!   very first sync of a session returns `Ok(false)` without ever calling
//!   our handler if some other code path had already recorded a timestamp.
//!   `force: true` guarantees the handler always runs when the browser
//!   explicitly asks us to sync.
//! - `bitwarden_vault::CiphersClient::{get_all, list}` read from a
//!   `Repository<Cipher>` (state-backed storage), not from the sync
//!   response directly -- and unlike `bitwarden-vault`'s `FoldersClient`
//!   (which registers its own `SyncHandler` to populate its repository),
//!   there is no built-in cipher `SyncHandler` in this SDK revision that
//!   writes synced ciphers into a `Repository<Cipher>` for us. Wiring one
//!   up would mean adopting `bitwarden_state::repository::Repository`
//!   end-to-end for no benefit here (we don't want on-disk cipher
//!   persistence -- see the security invariant in `crate::state`). So this
//!   module takes the documented alternative: register our OWN
//!   `SyncHandler` that clones `SyncResponseModel.ciphers` directly off the
//!   wire response, then decrypts them ourselves via the `Client`'s own key
//!   store (`client.internal.get_key_store()`, `pub` per
//!   `bitwarden_core::client::client::Client` -- confirmed by reading
//!   `crates/bitwarden-core/src/client/client.rs` at the pinned rev).
//! - Decryption: `Cipher: Decryptable<KeySlotIds, SymmetricKeySlotId,
//!   CipherView>` (confirmed in `bitwarden-vault/src/cipher/cipher.rs`), so
//!   `KeyStore<KeySlotIds>::decrypt::<SymmetricKeySlotId, Cipher,
//!   CipherView>` -- written below with the output type inferred from the
//!   function's return type, matching the pattern `CiphersClient::get`
//!   itself uses internally.

use std::sync::Arc;

use bitwarden_api_api::models::CipherDetailsResponseModel;
use bitwarden_api_api::models::SyncResponseModel;
use bitwarden_core::Client;
use bitwarden_core::key_management::KeySlotIds;
use bitwarden_crypto::{KeyStore, KeyStoreContext};
use bitwarden_encoding::B64Url;
use bitwarden_sync::{SyncClientExt, SyncError, SyncHandler, SyncHandlerError, SyncRequest};
use bitwarden_vault::{Cipher, CipherType, CipherView, Fido2CredentialFullView};
use push_protocol::{Credential, Passkey};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroize;

/// Registered on the `SyncClient` for the duration of one `sync_and_decrypt`
/// call to capture the raw (still-encrypted) cipher list off the sync
/// response. See module docs for why this is necessary at this SDK rev.
struct CipherCaptureHandler {
    captured: Arc<Mutex<Vec<CipherDetailsResponseModel>>>,
}

#[async_trait::async_trait]
impl SyncHandler for CipherCaptureHandler {
    async fn on_sync(&self, response: &SyncResponseModel) -> Result<(), SyncHandlerError> {
        let mut guard = self.captured.lock().await;
        *guard = response.ciphers.clone().unwrap_or_default();
        Ok(())
    }
}

/// Errors from the SDK edge. Deliberately opaque to callers (see
/// `crate::vault_routes`) -- never forwarded verbatim over HTTP, only
/// logged server-side, matching `auth_routes::log_login_error`'s rationale.
#[derive(Debug)]
pub enum VaultSyncError {
    Sync(SyncError),
}

impl std::fmt::Display for VaultSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultSyncError::Sync(err) => write!(f, "vault sync failed: {err}"),
        }
    }
}

/// What one `sync_and_decrypt` call produced.
#[derive(Debug)]
pub struct SyncedVault {
    pub credentials: Vec<Credential>,
    /// Passkeys left out of `credentials`. See `PasskeySkip`.
    pub passkeys_skipped: usize,
}

/// Syncs the account's ciphers, decrypts every login item, and maps them to
/// the typed `push_protocol::Credential` shape (the replacement for the
/// retired bw-CLI JSON mapper). Non-login ciphers, and ciphers that fail to
/// parse or decrypt, are silently skipped -- matching the SDK's own
/// `CiphersClient::get_all`/`list` posture of "return what decrypted
/// successfully, don't fail the whole batch over one bad item."
///
/// Requires an already-`Unlocked` `Client` (caller's responsibility --
/// `crate::vault_routes` enforces this via `Session`).
///
/// # Errors
///
/// Returns `VaultSyncError::Sync` if the SDK's own account sync
/// (`client.sync().sync(...)`) fails (e.g. network error, expired session).
pub async fn sync_and_decrypt(client: &Client) -> Result<SyncedVault, VaultSyncError> {
    let captured: Arc<Mutex<Vec<CipherDetailsResponseModel>>> = Arc::new(Mutex::new(Vec::new()));

    let sync_client = client.sync();
    sync_client.register_sync_handler(Arc::new(CipherCaptureHandler {
        captured: captured.clone(),
    }));

    sync_client
        .sync(SyncRequest {
            force: true,
            exclude_subdomains: None,
        })
        .await
        .map_err(VaultSyncError::Sync)?;

    let raw_ciphers = captured.lock().await.clone();
    let key_store = client.internal.get_key_store();

    let mut passkeys_skipped = 0;
    let credentials = raw_ciphers
        .into_iter()
        .filter_map(|raw| match Cipher::try_from(raw) {
            Ok(cipher) => Some(cipher),
            Err(err) => {
                eprintln!("web-companion: skipping cipher that failed to parse: {err}");
                None
            }
        })
        .filter_map(|cipher| match decrypt_cipher(key_store, &cipher) {
            Ok(view) => Some(view),
            Err(err) => {
                eprintln!("web-companion: skipping cipher that failed to decrypt: {err}");
                None
            }
        })
        .filter_map(|view| {
            let (credential, skipped) = credential_with_passkeys(key_store, view);
            passkeys_skipped += skipped;
            credential
        })
        .collect();

    Ok(SyncedVault {
        credentials,
        passkeys_skipped,
    })
}

/// Named (rather than inlined in a closure) so the `Output = CipherView`
/// type parameter on `KeyStore::decrypt` can be pinned via the return type,
/// the same trick `bitwarden_vault::cipher_client::get::get_cipher` uses
/// internally.
fn decrypt_cipher(
    key_store: &KeyStore<KeySlotIds>,
    cipher: &Cipher,
) -> Result<CipherView, bitwarden_crypto::CryptoError> {
    key_store.decrypt(cipher)
}

/// `cipher_view_to_credential` plus the item's passkeys, which a
/// `CipherView` still holds encrypted. Also returns how many were skipped.
fn credential_with_passkeys(
    key_store: &KeyStore<KeySlotIds>,
    view: CipherView,
) -> (Option<Credential>, usize) {
    let (passkeys, skipped) = export_passkeys(&mut key_store.context(), &view);
    let credential = cipher_view_to_credential(view).map(|credential| Credential {
        passkeys,
        ..credential
    });
    (credential, skipped)
}

/// Whether an item reaches the device: a login with an id that is not in the
/// trash. The server keeps sending trashed items, with `deleted_date` set.
fn is_synced_item(view: &CipherView) -> bool {
    view.r#type == CipherType::Login && view.id.is_some() && view.deleted_date.is_none()
}

/// Why a passkey was not exported. Carries no credential data, so it is safe
/// to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasskeySkip {
    Decrypt,
    UnsupportedKey,
    CredentialId,
    KeyValue,
    UserHandle,
    Counter,
}

impl std::fmt::Display for PasskeySkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PasskeySkip::Decrypt => "failed to decrypt",
            PasskeySkip::UnsupportedKey => "not an ECDSA P-256 key",
            PasskeySkip::CredentialId => "undecodable credential id",
            PasskeySkip::KeyValue => "undecodable key value",
            PasskeySkip::UserHandle => "undecodable user handle",
            PasskeySkip::Counter => "invalid counter",
        })
    }
}

/// Decrypts and maps every passkey of a login item. A bad passkey is logged
/// and counted; it does not affect the others or the item's password.
fn export_passkeys(
    ctx: &mut KeyStoreContext<KeySlotIds>,
    view: &CipherView,
) -> (Vec<Passkey>, usize) {
    let mut passkeys = Vec::new();
    let mut skipped = 0;

    let encrypted = view
        .login
        .as_ref()
        .and_then(|login| login.fido2_credentials.as_deref())
        .unwrap_or_default();
    if !is_synced_item(view) || encrypted.is_empty() {
        return (passkeys, skipped);
    }

    // `get_fido2_credentials` decrypts an item's whole list or nothing, so
    // hand it one credential at a time.
    let mut single = view.clone();
    for credential in encrypted {
        if let Some(login) = single.login.as_mut() {
            login.fido2_credentials = Some(vec![credential.clone()]);
        }
        let exported = single
            .get_fido2_credentials(ctx)
            .ok()
            .and_then(|mut full| full.pop())
            .ok_or(PasskeySkip::Decrypt)
            .and_then(passkey_from_full_view);
        match exported {
            Ok(passkey) => passkeys.push(passkey),
            Err(reason) => {
                let cipher_id = view.id.map(Uuid::from).unwrap_or_default();
                eprintln!("web-companion: skipping a passkey of cipher {cipher_id}: {reason}");
                skipped += 1;
            }
        }
    }

    (passkeys, skipped)
}

/// Converts the SDK's all-strings form into the wire type.
fn passkey_from_full_view(mut full: Fido2CredentialFullView) -> Result<Passkey, PasskeySkip> {
    let key_value = decode_base64url(&full.key_value);
    full.key_value.zeroize();

    if full.key_algorithm != "ECDSA" || full.key_curve != "P-256" {
        return Err(PasskeySkip::UnsupportedKey);
    }
    let credential_id =
        credential_id_bytes(&full.credential_id).ok_or(PasskeySkip::CredentialId)?;
    let user_handle = match full.user_handle.as_deref() {
        Some(encoded) if !encoded.is_empty() => {
            decode_base64url(encoded).ok_or(PasskeySkip::UserHandle)?
        }
        _ => Vec::new(),
    };
    let counter = full.counter.parse().map_err(|_| PasskeySkip::Counter)?;

    Ok(Passkey {
        credential_id,
        rp_id: full.rp_id,
        user_handle,
        user_name: full.user_name,
        user_display_name: full.user_display_name,
        rp_name: full.rp_name,
        private_key: key_value.ok_or(PasskeySkip::KeyValue)?,
        discoverable: full.discoverable == "true",
        counter,
        creation_date: u64::try_from(full.creation_date.timestamp()).ok(),
    })
}

/// `None` for invalid base64url and for an empty result.
fn decode_base64url(encoded: &str) -> Option<Vec<u8>> {
    let bytes = B64Url::try_from(encoded).ok()?.into_bytes();
    (!bytes.is_empty()).then_some(bytes)
}

/// The stored credential id as the bytes a relying party knows: a GUID's 16
/// bytes, or whatever follows a `b64.` prefix. Mirrors `string_to_guid_bytes`
/// in the SDK's `bitwarden-fido`, which is too heavy to depend on for this.
fn credential_id_bytes(stored: &str) -> Option<Vec<u8>> {
    match stored.strip_prefix("b64.") {
        Some(encoded) => decode_base64url(encoded),
        None => Uuid::try_parse(stored)
            .ok()
            .map(|guid| guid.into_bytes().to_vec()),
    }
}

/// Maps a decrypted `CipherView` to the typed `push_protocol::Credential`
/// wire shape. This is the typed replacement for the retired bw-CLI JSON
/// mapper -- same field rules:
///
/// - Non-login cipher types are dropped (`None`).
/// - Trashed items (`deleted_date` set) are dropped (`None`).
/// - A cipher with no `id` is dropped (`None`) -- a `Credential` without an
///   id can't be addressed for a future re-sync/diff, and the server always
///   assigns one for real ciphers, so this only guards a defensive/testing
///   edge case.
/// - `login.username` / `login.password`: `None` -> `""` (never `None` on
///   the wire type).
/// - `login.uris`: only `uris[0].uri` is kept; `uris[1..]` are dropped;
///   `None` if there is no login, no uris, or the first uri's `uri` field
///   is itself `None`.
/// - `notes` passes through as-is (`Option<String>`).
/// - `totp`, `reprompt`, `folder_id`, `collection_ids`, `favorite` are
///   consciously NOT mapped -- `Credential` has no fields for them (M1
///   omission, matches the bead brief).
fn cipher_view_to_credential(view: CipherView) -> Option<Credential> {
    if !is_synced_item(&view) {
        return None;
    }
    let id = view.id?.into();

    let username = view
        .login
        .as_ref()
        .and_then(|login| login.username.clone())
        .unwrap_or_default();
    let password = view
        .login
        .as_ref()
        .and_then(|login| login.password.clone())
        .unwrap_or_default();
    let uri = view
        .login
        .as_ref()
        .and_then(|login| login.uris.as_ref())
        .and_then(|uris| uris.first())
        .and_then(|first| first.uri.clone());

    Some(Credential {
        id,
        name: view.name,
        username,
        password,
        uri,
        notes: view.notes,
        // Filled by `credential_with_passkeys`, which has the keys.
        passkeys: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use bitwarden_core::key_management::{create_test_crypto_with_user_key, SymmetricKeySlotId};
    use bitwarden_crypto::{CompositeEncryptable, SymmetricCryptoKey, SymmetricKeyAlgorithm};
    use bitwarden_vault::{
        CipherId, CipherRepromptType, Fido2Credential, LoginUriView, LoginView, UriMatchType,
    };
    use chrono::Utc;

    use super::*;

    const GUID_ID: &str = "00112233-4455-6677-8899-aabbccddeeff";
    const GUID_BYTES: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    /// Stands in for PKCS#8 DER; the companion only base64url-decodes it.
    const KEY_BYTES: &[u8] = b"\x30\x81\x87not-a-real-private-key\xfb\xff";

    fn b64url(bytes: &[u8]) -> String {
        B64Url::from(bytes).to_string()
    }

    fn test_key_store() -> KeyStore<KeySlotIds> {
        create_test_crypto_with_user_key(SymmetricCryptoKey::make(
            SymmetricKeyAlgorithm::Aes256CbcHmac,
        ))
    }

    fn full_view(credential_id: &str) -> Fido2CredentialFullView {
        Fido2CredentialFullView {
            credential_id: credential_id.to_string(),
            key_type: "public-key".to_string(),
            key_algorithm: "ECDSA".to_string(),
            key_curve: "P-256".to_string(),
            key_value: b64url(KEY_BYTES),
            rp_id: "webauthn.io".to_string(),
            user_handle: Some(b64url(b"user-handle")),
            user_name: Some("octocat".to_string()),
            counter: "7".to_string(),
            rp_name: Some("WebAuthn.io".to_string()),
            user_display_name: Some("The Octocat".to_string()),
            discoverable: "true".to_string(),
            creation_date: "2024-06-07T14:12:36.150Z".parse().unwrap(),
        }
    }

    fn encrypt(
        key_store: &KeyStore<KeySlotIds>,
        views: &[Fido2CredentialFullView],
    ) -> Vec<Fido2Credential> {
        views
            .to_vec()
            .encrypt_composite(&mut key_store.context(), SymmetricKeySlotId::User)
            .unwrap()
    }

    fn view_with_passkeys(passkeys: Vec<Fido2Credential>) -> CipherView {
        let mut view = base_cipher_view();
        view.login = Some(LoginView {
            fido2_credentials: Some(passkeys),
            ..login_view(Some("octocat"), Some("hunter2"), vec![])
        });
        view
    }

    /// Encrypts `views` onto one login item and runs the export on it.
    fn export(views: &[Fido2CredentialFullView]) -> (Credential, usize) {
        let key_store = test_key_store();
        let view = view_with_passkeys(encrypt(&key_store, views));
        let (credential, skipped) = credential_with_passkeys(&key_store, view);
        (credential.expect("login item should map"), skipped)
    }

    #[test]
    fn exports_every_field_of_a_passkey_with_a_guid_id() {
        let (credential, skipped) = export(&[full_view(GUID_ID)]);

        assert_eq!(skipped, 0);
        assert_eq!(credential.password, "hunter2");
        assert_eq!(
            credential.passkeys,
            vec![Passkey {
                credential_id: GUID_BYTES.to_vec(),
                rp_id: "webauthn.io".to_string(),
                user_handle: b"user-handle".to_vec(),
                user_name: Some("octocat".to_string()),
                user_display_name: Some("The Octocat".to_string()),
                rp_name: Some("WebAuthn.io".to_string()),
                private_key: KEY_BYTES.to_vec(),
                discoverable: true,
                counter: 7,
                creation_date: Some(1_717_769_556),
            }]
        );
    }

    #[test]
    fn a_b64_prefixed_id_is_decoded_at_any_length() {
        let id = [0xfbu8; 33];
        let (credential, skipped) = export(&[full_view(&format!("b64.{}", b64url(&id)))]);

        assert_eq!(skipped, 0);
        assert_eq!(credential.passkeys[0].credential_id, id.to_vec());
    }

    #[test]
    fn optional_fields_and_false_discoverable_are_mapped() {
        let (credential, skipped) = export(&[Fido2CredentialFullView {
            user_handle: None,
            user_name: None,
            user_display_name: None,
            rp_name: None,
            discoverable: "false".to_string(),
            counter: "0".to_string(),
            ..full_view(GUID_ID)
        }]);

        assert_eq!(skipped, 0);
        let passkey = &credential.passkeys[0];
        assert!(passkey.user_handle.is_empty());
        assert_eq!(passkey.user_name, None);
        assert_eq!(passkey.user_display_name, None);
        assert_eq!(passkey.rp_name, None);
        assert!(!passkey.discoverable);
        assert_eq!(passkey.counter, 0);
    }

    #[test]
    fn a_key_that_is_not_ecdsa_p256_is_skipped() {
        let (credential, skipped) = export(&[
            Fido2CredentialFullView {
                key_curve: "P-384".to_string(),
                ..full_view(GUID_ID)
            },
            Fido2CredentialFullView {
                key_algorithm: "EdDSA".to_string(),
                ..full_view(GUID_ID)
            },
        ]);

        assert_eq!(skipped, 2);
        assert!(credential.passkeys.is_empty());
        assert_eq!(credential.password, "hunter2", "the item still syncs");
    }

    #[test]
    fn undecodable_values_are_skipped_and_the_rest_kept() {
        let (credential, skipped) = export(&[
            Fido2CredentialFullView {
                key_value: "not base64url !!".to_string(),
                ..full_view(GUID_ID)
            },
            Fido2CredentialFullView {
                key_value: String::new(),
                ..full_view(GUID_ID)
            },
            full_view("not-a-guid"),
            full_view("b64.!!!"),
            full_view("b64."),
            Fido2CredentialFullView {
                user_handle: Some("!!!".to_string()),
                ..full_view(GUID_ID)
            },
            Fido2CredentialFullView {
                counter: "many".to_string(),
                ..full_view(GUID_ID)
            },
            full_view(GUID_ID),
        ]);

        assert_eq!(skipped, 7);
        assert_eq!(credential.passkeys.len(), 1);
    }

    #[test]
    fn two_passkeys_on_one_item_are_both_kept_in_order() {
        let (credential, skipped) = export(&[
            full_view(GUID_ID),
            Fido2CredentialFullView {
                rp_id: "example.com".to_string(),
                ..full_view("ffeeddcc-bbaa-9988-7766-554433221100")
            },
        ]);

        assert_eq!(skipped, 0);
        let rp_ids: Vec<&str> = credential
            .passkeys
            .iter()
            .map(|p| p.rp_id.as_str())
            .collect();
        assert_eq!(rp_ids, ["webauthn.io", "example.com"]);
    }

    #[test]
    fn a_passkey_that_fails_to_decrypt_does_not_take_the_others_with_it() {
        let key_store = test_key_store();
        let mut passkeys = encrypt(&test_key_store(), &[full_view(GUID_ID)]);
        passkeys.extend(encrypt(&key_store, &[full_view(GUID_ID)]));

        let (credential, skipped) =
            credential_with_passkeys(&key_store, view_with_passkeys(passkeys));

        assert_eq!(skipped, 1);
        assert_eq!(credential.unwrap().passkeys.len(), 1);
    }

    #[test]
    fn passkeys_of_an_item_with_its_own_cipher_key_are_exported() {
        let key_store = test_key_store();
        let mut view = view_with_passkeys(Vec::new());
        let mut ctx = key_store.context();
        let cipher_key = ctx.generate_symmetric_key();
        view.key = Some(
            ctx.wrap_symmetric_key(SymmetricKeySlotId::User, cipher_key)
                .unwrap(),
        );
        view.set_new_fido2_credentials(&mut ctx, vec![full_view(GUID_ID)])
            .unwrap();
        drop(ctx);

        let (credential, skipped) = credential_with_passkeys(&key_store, view);

        assert_eq!(skipped, 0);
        assert_eq!(credential.unwrap().passkeys[0].private_key, KEY_BYTES);
    }

    #[test]
    fn debug_output_redacts_the_private_key() {
        let (credential, _) = export(&[full_view(GUID_ID)]);
        let printed = format!("{credential:?}");

        assert!(printed.contains("[redacted]"));
        assert!(!printed.contains(&format!("{KEY_BYTES:?}")));
        assert!(!printed.contains(&b64url(KEY_BYTES)));
        assert!(!printed.contains("not-a-real-private-key"));
    }

    /// Full `CipherView` with every field set to an inert default. Tests
    /// override only the fields they care about -- `CipherView` has ~25
    /// fields (attachments, fields, permissions, etc.) that are irrelevant
    /// to the mapping under test (see `cipher_view_to_credential` doc
    /// comment for the fields that ARE consciously dropped).
    fn base_cipher_view() -> CipherView {
        let now = Utc::now();
        CipherView {
            id: Some(CipherId::new(Uuid::new_v4())),
            organization_id: None,
            folder_id: None,
            collection_ids: Vec::new(),
            key: None,
            name: "Example".to_string(),
            notes: None,
            r#type: CipherType::Login,
            login: None,
            identity: None,
            card: None,
            secure_note: None,
            ssh_key: None,
            bank_account: None,
            drivers_license: None,
            passport: None,
            favorite: false,
            reprompt: CipherRepromptType::default(),
            organization_use_totp: false,
            edit: true,
            permissions: None,
            view_password: true,
            local_data: None,
            attachments: None,
            attachment_decryption_failures: None,
            fields: None,
            password_history: None,
            creation_date: now,
            deleted_date: None,
            revision_date: now,
            archived_date: None,
        }
    }

    fn login_view(username: Option<&str>, password: Option<&str>, uris: Vec<&str>) -> LoginView {
        LoginView {
            username: username.map(str::to_string),
            password: password.map(str::to_string),
            password_revision_date: None,
            uris: if uris.is_empty() {
                None
            } else {
                Some(
                    uris.into_iter()
                        .map(|uri| LoginUriView {
                            uri: Some(uri.to_string()),
                            r#match: Some(UriMatchType::Domain),
                            uri_checksum: None,
                        })
                        .collect(),
                )
            },
            totp: None,
            autofill_on_page_load: None,
            fido2_credentials: None,
        }
    }

    #[test]
    fn maps_a_full_login_item() {
        let mut view = base_cipher_view();
        view.name = "GitHub".to_string();
        view.notes = Some("some notes".to_string());
        view.login = Some(login_view(
            Some("octocat"),
            Some("hunter2"),
            vec!["https://github.com", "https://github.com/login"],
        ));

        let expected_id: Uuid = view.id.unwrap().into();
        let credential = cipher_view_to_credential(view).expect("login item should map");

        assert_eq!(credential.id, expected_id);
        assert_eq!(credential.name, "GitHub");
        assert_eq!(credential.username, "octocat");
        assert_eq!(credential.password, "hunter2");
        assert_eq!(credential.notes, Some("some notes".to_string()));
    }

    #[test]
    fn multi_uri_login_collapses_to_the_first_uri() {
        let mut view = base_cipher_view();
        view.login = Some(login_view(
            Some("user"),
            Some("pw"),
            vec!["https://first.example", "https://second.example"],
        ));

        let credential = cipher_view_to_credential(view).expect("login item should map");

        assert_eq!(credential.uri, Some("https://first.example".to_string()));
    }

    #[test]
    fn null_username_and_notes_become_safe_defaults() {
        let mut view = base_cipher_view();
        view.notes = None;
        view.login = Some(login_view(None, None, vec![]));

        let credential = cipher_view_to_credential(view).expect("login item should map");

        assert_eq!(credential.username, "");
        assert_eq!(credential.password, "");
        assert_eq!(credential.uri, None);
        assert_eq!(credential.notes, None);
    }

    #[test]
    fn login_with_no_login_field_gets_safe_defaults() {
        // Defensive case: type == Login but `login` itself is None.
        let mut view = base_cipher_view();
        view.login = None;

        let credential = cipher_view_to_credential(view).expect("login item should map");

        assert_eq!(credential.username, "");
        assert_eq!(credential.password, "");
        assert_eq!(credential.uri, None);
    }

    #[test]
    fn non_login_item_is_filtered_out() {
        let mut view = base_cipher_view();
        view.r#type = CipherType::SecureNote;
        view.login = None;

        assert!(cipher_view_to_credential(view).is_none());
    }

    #[test]
    fn a_trashed_item_syncs_neither_password_nor_passkeys() {
        let key_store = test_key_store();
        let mut view = view_with_passkeys(encrypt(&key_store, &[full_view(GUID_ID)]));
        view.deleted_date = Some(Utc::now());

        let (credential, skipped) = credential_with_passkeys(&key_store, view);

        assert!(credential.is_none());
        assert_eq!(skipped, 0, "a trashed passkey is not a failed one");
    }

    #[test]
    fn cipher_with_no_id_is_filtered_out() {
        let mut view = base_cipher_view();
        view.id = None;

        assert!(cipher_view_to_credential(view).is_none());
    }

    #[test]
    fn first_uri_with_no_uri_value_is_treated_as_absent() {
        let mut view = base_cipher_view();
        view.login = Some(LoginView {
            uris: Some(vec![LoginUriView {
                uri: None,
                r#match: None,
                uri_checksum: None,
            }]),
            ..login_view(Some("user"), Some("pw"), vec![])
        });

        let credential = cipher_view_to_credential(view).expect("login item should map");

        assert_eq!(credential.uri, None);
    }
}
