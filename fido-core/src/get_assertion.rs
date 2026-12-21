//! `authenticatorGetAssertion`: request parsing and the signed response.

use ciborium::Value;

use crate::cbor::{self, Map};
use crate::credential::{rp_id_hash, CredentialRecord, Signer};
use crate::make_credential::{FLAG_UP, FLAG_UV};
use crate::params::{self, as_array, as_bytes, as_map, descriptor_ids, get, option, required};
use crate::status::Status;

/// A parsed and validated request.
#[derive(Clone)]
pub(crate) struct GetAssertion {
    client_data_hash: [u8; 32],
    pub(crate) rp_id: String,
    /// `None` if absent or empty: the discoverable flow.
    pub(crate) allow_list: Option<Vec<Vec<u8>>>,
    pub(crate) up: bool,
    pub(crate) uv: bool,
}

/// What the response says besides the signature.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Signing {
    pub(crate) user_present: bool,
    pub(crate) user_verified: bool,
    pub(crate) counter: u32,
    /// The user picked this account on the device.
    pub(crate) user_selected: bool,
    /// How many accounts the client is to choose from, on the first of them.
    pub(crate) number_of_credentials: Option<usize>,
}

impl GetAssertion {
    /// Parses the CBOR parameters that follow the command byte. Extensions are
    /// ignored; `pinUvAuthParam` is screened before this, by
    /// [`params::touch_probe`].
    pub(crate) fn parse(params: &[u8]) -> Result<Self, Status> {
        let value = params::decode(params)?;
        let request = as_map(&value)?;

        let rp_id = params::rp_id(required(request, 0x01)?)?;
        let client_data_hash = as_bytes(required(request, 0x02)?)?
            .try_into()
            .map_err(|_| Status::InvalidLength)?;
        let allow_list = match get(request, &0x03.into()) {
            Some(list) if !as_array(list)?.is_empty() => Some(descriptor_ids(list)?),
            _ => None,
        };
        let options = get(request, &0x05.into())
            .map(as_map)
            .transpose()?
            .unwrap_or_default();
        if option(options, "rk")?.is_some() {
            return Err(Status::UnsupportedOption);
        }

        Ok(Self {
            client_data_hash,
            rp_id: rp_id.to_owned(),
            allow_list,
            up: option(options, "up")?.unwrap_or(true),
            uv: option(options, "uv")?.unwrap_or(false),
        })
    }

    /// The success response (status byte and body) for `record`.
    pub(crate) fn response(
        &self,
        record: &CredentialRecord,
        key: &Signer,
        signing: Signing,
    ) -> Result<Vec<u8>, Status> {
        let mut auth_data = rp_id_hash(&self.rp_id).to_vec();
        let up = if signing.user_present { FLAG_UP } else { 0 };
        let uv = if signing.user_verified { FLAG_UV } else { 0 };
        auth_data.push(up | uv);
        auth_data.extend_from_slice(&signing.counter.to_be_bytes());

        let signed = [auth_data.as_slice(), &self.client_data_hash].concat();
        let signature = key.sign(&signed).map_err(|_| Status::Other)?;
        let credential = Map::new()
            .entry("id", Value::Bytes(record.credential_id.clone()))
            .entry("type", "public-key");
        let mut body = Map::new()
            .entry(0x01, credential)
            .entry(0x02, Value::Bytes(auth_data))
            .entry(0x03, Value::Bytes(signature.to_der().as_bytes().to_vec()));
        if record.discoverable && !record.user_handle.is_empty() {
            let mut user = Map::new().entry("id", Value::Bytes(record.user_handle.clone()));
            // Names identify the user, so only after verification.
            if self.allow_list.is_none() && signing.user_verified {
                if let Some(name) = &record.user_name {
                    user = user.entry("name", name.as_str());
                }
                if let Some(name) = &record.user_display_name {
                    user = user.entry("displayName", name.as_str());
                }
            }
            body = body.entry(0x04, user);
        }
        if let Some(number) = signing.number_of_credentials {
            let number = u64::try_from(number).map_err(|_| Status::Other)?;
            body = body.entry(0x05, number);
        }
        if signing.user_selected {
            body = body.entry(0x06, true);
        }
        let body = cbor::encode(body).map_err(|_| Status::Other)?;
        Ok([&[Status::Ok.code()], body.as_slice()].concat())
    }
}
