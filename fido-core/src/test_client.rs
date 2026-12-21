//! A minimal CTAP2 client for tests: builds requests and verifies responses.
//!
//! It panics on anything malformed, as a test should. Not for production.

use std::collections::HashMap;

use ciborium::Value;
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use p256::EncodedPoint;

use crate::cbor::{self, Map};
use crate::credential::rp_id_hash;
use crate::info::{AAGUID, COSE_ALG_ES256};
use crate::store::FidoStore;

/// An in-memory [`FidoStore`]. Clones are independent.
#[derive(Debug, Default, Clone)]
pub struct MemStore {
    pub map: HashMap<String, Vec<u8>>,
    /// Makes every write fail.
    pub fail: bool,
}

impl FidoStore for MemStore {
    type Error = ();

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.map.get(key).cloned()
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), ()> {
        if self.fail {
            return Err(());
        }
        self.map.insert(key.to_owned(), value);
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), ()> {
        if self.fail {
            return Err(());
        }
        self.map.remove(key);
        Ok(())
    }
}

/// The parameters of a `makeCredential` request.
#[derive(Debug, Clone)]
pub struct MakeCredentialRequest {
    pub client_data_hash: [u8; 32],
    pub rp_id: String,
    pub rp_name: Option<String>,
    pub user_id: Vec<u8>,
    pub user_name: Option<String>,
    pub user_display_name: Option<String>,
    /// COSE algorithm identifiers offered.
    pub algorithms: Vec<i32>,
    pub exclude: Vec<Vec<u8>>,
    pub rk: Option<bool>,
    pub uv: Option<bool>,
    pub up: Option<bool>,
    pub pin_uv_auth_param: Option<Vec<u8>>,
    pub pin_uv_auth_protocol: Option<u8>,
}

impl MakeCredentialRequest {
    /// An ES256 request with no options.
    #[must_use]
    pub fn new(rp_id: &str, user_id: &[u8]) -> Self {
        Self {
            client_data_hash: [0xCD; 32],
            rp_id: rp_id.to_owned(),
            rp_name: None,
            user_id: user_id.to_vec(),
            user_name: Some("alice@example.com".to_owned()),
            user_display_name: Some("Alice".to_owned()),
            algorithms: vec![COSE_ALG_ES256],
            exclude: Vec::new(),
            rk: None,
            uv: None,
            up: None,
            pin_uv_auth_param: None,
            pin_uv_auth_protocol: None,
        }
    }

    /// The command byte followed by the canonical CBOR parameters.
    ///
    /// # Panics
    ///
    /// If the request cannot be encoded.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut rp = Map::new().entry("id", self.rp_id.as_str());
        if let Some(name) = &self.rp_name {
            rp = rp.entry("name", name.as_str());
        }
        let mut user = Map::new().entry("id", Value::Bytes(self.user_id.clone()));
        if let Some(name) = &self.user_name {
            user = user.entry("name", name.as_str());
        }
        if let Some(name) = &self.user_display_name {
            user = user.entry("displayName", name.as_str());
        }
        let params = self
            .algorithms
            .iter()
            .map(|&alg| Value::from(Map::new().entry("alg", alg).entry("type", "public-key")));
        let mut request = Map::new()
            .entry(0x01, Value::Bytes(self.client_data_hash.to_vec()))
            .entry(0x02, rp)
            .entry(0x03, user)
            .entry(0x04, Value::Array(params.collect()));
        if !self.exclude.is_empty() {
            let list = self.exclude.iter().map(|id| {
                Value::from(
                    Map::new()
                        .entry("id", Value::Bytes(id.clone()))
                        .entry("type", "public-key"),
                )
            });
            request = request.entry(0x05, Value::Array(list.collect()));
        }
        let mut options = Map::new();
        for (name, value) in [("rk", self.rk), ("uv", self.uv), ("up", self.up)] {
            if let Some(value) = value {
                options = options.entry(name, value);
            }
        }
        request = request.entry(0x07, options);
        if let Some(param) = &self.pin_uv_auth_param {
            request = request.entry(0x08, Value::Bytes(param.clone()));
        }
        if let Some(protocol) = self.pin_uv_auth_protocol {
            request = request.entry(0x09, protocol);
        }
        let mut bytes = vec![0x01];
        bytes.extend(cbor::encode(request).expect("encodable request"));
        bytes
    }
}

/// A verified attestation.
#[derive(Debug, Clone)]
pub struct Attestation {
    pub credential_id: Vec<u8>,
    pub public_key: VerifyingKey,
    pub flags: u8,
    pub counter: u32,
}

fn lookup(map: &Value, key: impl Into<Value>) -> Value {
    let key = key.into();
    let entries = map.as_map().expect("a CBOR map");
    let entry = entries.iter().find(|(k, _)| *k == key);
    entry
        .unwrap_or_else(|| panic!("missing key {key:?}"))
        .1
        .clone()
}

fn bytes(value: Value) -> Vec<u8> {
    value.into_bytes().expect("a byte string")
}

/// Checks a successful `makeCredential` response: packed self-attestation by
/// the new credential's key over `authData || clientDataHash`.
///
/// # Panics
///
/// If the status is not OK or anything does not check out.
#[must_use]
pub fn verify_attestation(response: &[u8], request: &MakeCredentialRequest) -> Attestation {
    assert_eq!(response.first(), Some(&0), "status byte");
    let body: Value = ciborium::from_reader(&response[1..]).expect("CBOR body");
    assert_eq!(lookup(&body, 0x01).as_text(), Some("packed"));
    let auth_data = bytes(lookup(&body, 0x02));
    let statement = lookup(&body, 0x03);
    assert_eq!(lookup(&statement, "alg"), Value::from(COSE_ALG_ES256));

    assert_eq!(auth_data[..32], rp_id_hash(&request.rp_id), "rpIdHash");
    let flags = auth_data[32];
    let counter = u32::from_be_bytes(auth_data[33..37].try_into().expect("counter"));
    assert_eq!(auth_data[37..53], AAGUID);
    let id_len = usize::from(u16::from_be_bytes([auth_data[53], auth_data[54]]));
    let credential_id = auth_data[55..55 + id_len].to_vec();

    let cose: Value = ciborium::from_reader(&auth_data[55 + id_len..]).expect("COSE key");
    assert_eq!(lookup(&cose, 1), Value::from(2));
    assert_eq!(lookup(&cose, 3), Value::from(COSE_ALG_ES256));
    assert_eq!(lookup(&cose, -1), Value::from(1));
    let (x, y) = (bytes(lookup(&cose, -2)), bytes(lookup(&cose, -3)));
    let point =
        EncodedPoint::from_affine_coordinates(x.as_slice().into(), y.as_slice().into(), false);
    let public_key = VerifyingKey::from_encoded_point(&point).expect("a P-256 point");

    let signature = Signature::from_der(&bytes(lookup(&statement, "sig"))).expect("DER signature");
    let signed = [auth_data.as_slice(), &request.client_data_hash].concat();
    public_key
        .verify(&signed, &signature)
        .expect("attestation signature");

    Attestation {
        credential_id,
        public_key,
        flags,
        counter,
    }
}

/// The parameters of a `getAssertion` request.
#[derive(Debug, Clone)]
pub struct GetAssertionRequest {
    pub client_data_hash: [u8; 32],
    pub rp_id: String,
    /// Sent only if not empty.
    pub allow: Vec<Vec<u8>>,
    pub up: Option<bool>,
    pub uv: Option<bool>,
    pub pin_uv_auth_param: Option<Vec<u8>>,
    pub pin_uv_auth_protocol: Option<u8>,
}

impl GetAssertionRequest {
    /// A discoverable request with no options.
    #[must_use]
    pub fn new(rp_id: &str) -> Self {
        Self {
            client_data_hash: [0xAB; 32],
            rp_id: rp_id.to_owned(),
            allow: Vec::new(),
            up: None,
            uv: None,
            pin_uv_auth_param: None,
            pin_uv_auth_protocol: None,
        }
    }

    /// The command byte followed by the canonical CBOR parameters.
    ///
    /// # Panics
    ///
    /// If the request cannot be encoded.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut request = Map::new()
            .entry(0x01, self.rp_id.as_str())
            .entry(0x02, Value::Bytes(self.client_data_hash.to_vec()));
        if !self.allow.is_empty() {
            let list = self.allow.iter().map(|id| {
                Value::from(
                    Map::new()
                        .entry("id", Value::Bytes(id.clone()))
                        .entry("type", "public-key"),
                )
            });
            request = request.entry(0x03, Value::Array(list.collect()));
        }
        let mut options = Map::new();
        for (name, value) in [("up", self.up), ("uv", self.uv)] {
            if let Some(value) = value {
                options = options.entry(name, value);
            }
        }
        request = request.entry(0x05, options);
        if let Some(param) = &self.pin_uv_auth_param {
            request = request.entry(0x06, Value::Bytes(param.clone()));
        }
        if let Some(protocol) = self.pin_uv_auth_protocol {
            request = request.entry(0x07, protocol);
        }
        let mut bytes = vec![0x02];
        bytes.extend(cbor::encode(request).expect("encodable request"));
        bytes
    }
}

/// A verified assertion.
#[derive(Debug, Clone)]
pub struct Assertion {
    pub credential_id: Vec<u8>,
    pub flags: u8,
    pub counter: u32,
    pub user_id: Option<Vec<u8>>,
    pub user_name: Option<String>,
    pub user_selected: bool,
    pub user_display_name: Option<String>,
    pub number_of_credentials: Option<u64>,
}

/// Checks a successful `getAssertion` response against the credential's
/// public key: a signature over `authData || clientDataHash`.
///
/// # Panics
///
/// If the status is not OK or anything does not check out.
#[must_use]
pub fn verify_assertion(
    response: &[u8],
    request: &GetAssertionRequest,
    public_key: &VerifyingKey,
) -> Assertion {
    assert_eq!(response.first(), Some(&0), "status byte");
    let body: Value = ciborium::from_reader(&response[1..]).expect("CBOR body");
    let entries = body.as_map().expect("a CBOR map");
    let optional = |key: i32| {
        let found = entries.iter().find(|(k, _)| *k == Value::from(key));
        found.map(|(_, v)| v.clone())
    };

    let auth_data = bytes(lookup(&body, 0x02));
    assert_eq!(auth_data.len(), 37);
    assert_eq!(auth_data[..32], rp_id_hash(&request.rp_id), "rpIdHash");
    let signature = Signature::from_der(&bytes(lookup(&body, 0x03))).expect("DER signature");
    let signed = [auth_data.as_slice(), &request.client_data_hash].concat();
    public_key
        .verify(&signed, &signature)
        .expect("assertion signature");

    let credential = lookup(&body, 0x01);
    assert_eq!(lookup(&credential, "type").as_text(), Some("public-key"));
    let user = optional(4);
    let field = |key: &str| {
        let entries = user.as_ref()?.as_map()?;
        let found = entries.iter().find(|(k, _)| k.as_text() == Some(key));
        found.map(|(_, v)| v.clone())
    };
    Assertion {
        credential_id: bytes(lookup(&credential, "id")),
        flags: auth_data[32],
        counter: u32::from_be_bytes(auth_data[33..37].try_into().expect("counter")),
        user_id: field("id").map(bytes),
        user_name: field("name").and_then(|v| v.into_text().ok()),
        user_selected: optional(6) == Some(Value::Bool(true)),
        user_display_name: field("displayName").and_then(|v| v.into_text().ok()),
        number_of_credentials: optional(5).map(|v| {
            let number = v.into_integer().expect("numberOfCredentials");
            u64::try_from(number).expect("numberOfCredentials")
        }),
    }
}

/// The host side of `CTAPHID` framing: the reports carrying one message.
///
/// # Panics
///
/// If the payload does not fit the 16-bit length field.
#[must_use]
pub fn hid_packets(cid: u32, command: u8, payload: &[u8]) -> Vec<[u8; 64]> {
    let len = u16::try_from(payload.len()).expect("a CTAPHID payload length");
    let mut first = [0; 64];
    first[..4].copy_from_slice(&cid.to_be_bytes());
    first[4] = 0x80 | command;
    first[5..7].copy_from_slice(&len.to_be_bytes());
    let head = payload.len().min(57);
    first[7..7 + head].copy_from_slice(&payload[..head]);
    let mut packets = vec![first];
    for (seq, chunk) in (0..).zip(payload[head..].chunks(59)) {
        let mut packet = [0; 64];
        packet[..4].copy_from_slice(&cid.to_be_bytes());
        packet[4] = seq;
        packet[5..5 + chunk.len()].copy_from_slice(chunk);
        packets.push(packet);
    }
    packets
}

/// A message reassembled from input reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidMessage {
    pub cid: u32,
    pub command: u8,
    pub payload: Vec<u8>,
}

/// Splits a stream of input reports into messages.
///
/// # Panics
///
/// If the reports are not whole, well-formed messages.
#[must_use]
pub fn hid_messages(reports: &[[u8; 64]]) -> Vec<HidMessage> {
    let mut reports = reports.iter();
    let mut messages = Vec::new();
    while let Some(first) = reports.next() {
        assert_ne!(first[4] & 0x80, 0, "an initialization packet");
        let cid = u32::from_be_bytes(first[..4].try_into().expect("a channel"));
        let len = usize::from(u16::from_be_bytes([first[5], first[6]]));
        let mut payload = first[7..].to_vec();
        let mut seq = 0;
        while payload.len() < len {
            let next = reports.next().expect("a continuation packet");
            assert_eq!(next[..4], first[..4], "one channel per message");
            assert_eq!(next[4], seq, "sequence number");
            payload.extend_from_slice(&next[5..]);
            seq += 1;
        }
        payload.truncate(len);
        messages.push(HidMessage {
            cid,
            command: first[4] & 0x7F,
            payload,
        });
    }
    messages
}
