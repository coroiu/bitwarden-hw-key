//! `authenticatorMakeCredential`: request parsing and the attestation object.

use ciborium::Value;
use p256::ecdsa::{signature::Signer, Signature, SigningKey};

use crate::cbor::{self, Map};
use crate::credential::rp_id_hash;
use crate::info::{AAGUID, COSE_ALG_ES256};
use crate::params::{
    self, as_array, as_bytes, as_map, as_text, descriptor_ids, get, option, optional_name, required,
};
use crate::status::Status;

/// The `WebAuthn` limit for `user.id`.
const MAX_USER_HANDLE_LEN: usize = 64;

pub(crate) const FLAG_UP: u8 = 0x01;
pub(crate) const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

/// A parsed and validated request. Names are already truncated.
pub(crate) struct MakeCredential {
    client_data_hash: [u8; 32],
    pub(crate) rp_id: String,
    pub(crate) rp_name: Option<String>,
    pub(crate) user_handle: Vec<u8>,
    pub(crate) user_name: Option<String>,
    pub(crate) user_display_name: Option<String>,
    /// Credential IDs of the `public-key` entries of `excludeList`.
    pub(crate) exclude: Vec<Vec<u8>>,
    pub(crate) rk: bool,
    pub(crate) uv: bool,
}

/// Whether `pubKeyCredParams` offers ES256.
fn offers_es256(params: &Value) -> Result<bool, Status> {
    let mut found = false;
    for param in as_array(params)? {
        let param = as_map(param)?;
        let kind = as_text(required(param, "type")?)?;
        let alg = required(param, "alg")?
            .as_integer()
            .ok_or(Status::CborUnexpectedType)?;
        found |= kind == "public-key" && alg == COSE_ALG_ES256.into();
    }
    Ok(found)
}

impl MakeCredential {
    /// Parses the CBOR parameters that follow the command byte.
    ///
    /// Extensions are ignored: there are none. `pinUvAuthParam` is screened
    /// before this, by [`params::touch_probe`].
    pub(crate) fn parse(params: &[u8]) -> Result<Self, Status> {
        let value = params::decode(params)?;
        let request = as_map(&value)?;

        let client_data_hash = as_bytes(required(request, 0x01)?)?
            .try_into()
            .map_err(|_| Status::InvalidLength)?;
        let rp = as_map(required(request, 0x02)?)?;
        let rp_id = params::rp_id(required(rp, "id")?)?;
        let user = as_map(required(request, 0x03)?)?;
        let user_handle = as_bytes(required(user, "id")?)?;
        if user_handle.is_empty() || user_handle.len() > MAX_USER_HANDLE_LEN {
            return Err(Status::InvalidLength);
        }
        let es256 = offers_es256(required(request, 0x04)?)?;
        let exclude = get(request, &0x05.into())
            .map(descriptor_ids)
            .transpose()?
            .unwrap_or_default();
        let options = get(request, &0x07.into())
            .map(as_map)
            .transpose()?
            .unwrap_or_default();
        let rk = option(options, "rk")?.unwrap_or(false);
        let uv = option(options, "uv")?.unwrap_or(false);
        let up = option(options, "up")?;

        if !es256 {
            return Err(Status::UnsupportedAlgorithm);
        }
        // User presence cannot be switched off for a new credential.
        if up == Some(false) {
            return Err(Status::InvalidOption);
        }

        Ok(Self {
            client_data_hash,
            rp_id: rp_id.to_owned(),
            rp_name: optional_name(rp, "name")?,
            user_handle: user_handle.to_vec(),
            user_name: optional_name(user, "name")?,
            user_display_name: optional_name(user, "displayName")?,
            exclude,
            rk,
            uv,
        })
    }

    /// The success response (status byte and body) for a new credential, with
    /// "packed" self-attestation and a signature counter of 0.
    pub(crate) fn response(
        &self,
        credential_id: &[u8],
        key: &SigningKey,
        user_verified: bool,
    ) -> Result<Vec<u8>, Status> {
        let auth_data = self.auth_data(credential_id, key, user_verified)?;
        let signed = [auth_data.as_slice(), &self.client_data_hash].concat();
        let signature: Signature = key.sign(&signed);
        let statement = Map::new()
            .entry("alg", COSE_ALG_ES256)
            .entry("sig", Value::Bytes(signature.to_der().as_bytes().to_vec()));
        let body = cbor::encode(
            Map::new()
                .entry(0x01, "packed")
                .entry(0x02, Value::Bytes(auth_data))
                .entry(0x03, statement),
        )
        .map_err(|_| Status::Other)?;
        Ok([&[Status::Ok.code()], body.as_slice()].concat())
    }

    fn auth_data(
        &self,
        credential_id: &[u8],
        key: &SigningKey,
        user_verified: bool,
    ) -> Result<Vec<u8>, Status> {
        let point = key.verifying_key().to_encoded_point(false);
        let (Some(x), Some(y)) = (point.x(), point.y()) else {
            return Err(Status::Other);
        };
        let cose_key = cbor::encode(
            Map::new()
                .entry(1, 2) // kty: EC2
                .entry(3, COSE_ALG_ES256)
                .entry(-1, 1) // crv: P-256
                .entry(-2, Value::Bytes(x.to_vec()))
                .entry(-3, Value::Bytes(y.to_vec())),
        )
        .map_err(|_| Status::Other)?;
        let id_len = u16::try_from(credential_id.len()).map_err(|_| Status::Other)?;

        let mut data = rp_id_hash(&self.rp_id).to_vec();
        data.push(FLAG_UP | FLAG_AT | if user_verified { FLAG_UV } else { 0 });
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&AAGUID);
        data.extend_from_slice(&id_len.to_be_bytes());
        data.extend_from_slice(credential_id);
        data.extend_from_slice(&cose_key);
        Ok(data)
    }
}
