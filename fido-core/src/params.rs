//! Parsing shared by the request parameters of the CTAP2 commands.

use ciborium::Value;

use crate::credential::truncate_name;
use crate::status::Status;

/// A relying party ID is a domain name, so no longer than one.
const MAX_RP_ID_LEN: usize = 253;
/// Parsing recurses, and the firmware stack is small.
const MAX_CBOR_DEPTH: usize = 8;

pub(crate) type Entries = [(Value, Value)];

pub(crate) fn get<'a>(map: &'a Entries, key: &Value) -> Option<&'a Value> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub(crate) fn required(map: &Entries, key: impl Into<Value>) -> Result<&Value, Status> {
    get(map, &key.into()).ok_or(Status::MissingParameter)
}

pub(crate) fn as_map(value: &Value) -> Result<&Entries, Status> {
    value
        .as_map()
        .map(Vec::as_slice)
        .ok_or(Status::CborUnexpectedType)
}

pub(crate) fn as_array(value: &Value) -> Result<&[Value], Status> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Status::CborUnexpectedType)
}

pub(crate) fn as_bytes(value: &Value) -> Result<&[u8], Status> {
    value
        .as_bytes()
        .map(Vec::as_slice)
        .ok_or(Status::CborUnexpectedType)
}

pub(crate) fn as_text(value: &Value) -> Result<&str, Status> {
    value.as_text().ok_or(Status::CborUnexpectedType)
}

pub(crate) fn optional_name(map: &Entries, key: &str) -> Result<Option<String>, Status> {
    get(map, &key.into())
        .map(|v| as_text(v).map(truncate_name))
        .transpose()
}

pub(crate) fn option(options: &Entries, key: &str) -> Result<Option<bool>, Status> {
    get(options, &key.into())
        .map(|v| v.as_bool().ok_or(Status::CborUnexpectedType))
        .transpose()
}

/// Decodes exactly one CBOR value.
pub(crate) fn decode(params: &[u8]) -> Result<Value, Status> {
    let mut rest = params;
    let value: Value = ciborium::de::from_reader_with_recursion_limit(&mut rest, MAX_CBOR_DEPTH)
        .map_err(|_| Status::InvalidCbor)?;
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(Status::InvalidCbor)
    }
}

pub(crate) fn rp_id(value: &Value) -> Result<&str, Status> {
    let rp_id = as_text(value)?;
    if rp_id.is_empty() || rp_id.len() > MAX_RP_ID_LEN {
        return Err(Status::InvalidLength);
    }
    Ok(rp_id)
}

/// Screens a request's `pinUvAuthParam`, before anything else in it is
/// looked at. `true` is the zero-length touch probe. There is no `clientPin`,
/// so no PIN/UV auth protocol is supported and a non-empty parameter is
/// refused.
pub(crate) fn touch_probe(
    params: &[u8],
    auth_param_key: u8,
    protocol_key: u8,
) -> Result<bool, Status> {
    let value = decode(params)?;
    let request = as_map(&value)?;
    let Some(auth_param) = get(request, &auth_param_key.into()) else {
        return Ok(false);
    };
    if as_bytes(auth_param)?.is_empty() {
        return Ok(true);
    }
    required(request, protocol_key)?;
    Err(Status::InvalidParameter)
}

/// The IDs of the `public-key` entries of a credential descriptor list.
pub(crate) fn descriptor_ids(list: &Value) -> Result<Vec<Vec<u8>>, Status> {
    let mut ids = Vec::new();
    for descriptor in as_array(list)? {
        let descriptor = as_map(descriptor)?;
        let id = as_bytes(required(descriptor, "id")?)?;
        if as_text(required(descriptor, "type")?)? == "public-key" {
            ids.push(id.to_vec());
        }
    }
    Ok(ids)
}
