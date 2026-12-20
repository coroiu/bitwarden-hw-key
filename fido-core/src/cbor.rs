//! CTAP2 canonical CBOR.
//!
//! Map keys are ordered as CTAP2 requires: by major type first, then by
//! encoded length, then bytewise. For the integer and text keys CTAP2 uses,
//! that is:
//!
//! 1. non-negative integers, ascending (`1, 3, 24`);
//! 2. negative integers, by ascending magnitude (`-1, -2, -3`), as in a COSE
//!    key `{1, 3, -1, -2, -3}`;
//! 3. text strings, shorter first, then bytewise (`rk, up, uv, plat`).
//!
//! `ciborium` already emits minimal-length integers and definite lengths.

use ciborium::Value;

/// Why a value has no CTAP2 canonical encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A map key that is neither an integer nor a text string.
    UnsupportedKey,
    /// Two entries of one map share a key.
    DuplicateKey,
    /// A float or tag, neither of which CTAP2 messages use.
    UnsupportedValue,
    /// The CBOR serializer failed.
    Serialize,
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnsupportedKey => "CBOR map key is not an integer or text",
            Self::DuplicateKey => "duplicate CBOR map key",
            Self::UnsupportedValue => "CBOR floats and tags are not allowed",
            Self::Serialize => "CBOR serialization failed",
        })
    }
}

impl std::error::Error for EncodeError {}

/// Builds a CBOR map. Insertion order does not matter: [`encode`] sorts.
#[derive(Default)]
#[must_use]
pub struct Map(Vec<(Value, Value)>);

impl Map {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an entry.
    pub fn entry(mut self, key: impl Into<Value>, value: impl Into<Value>) -> Self {
        self.0.push((key.into(), value.into()));
        self
    }
}

impl From<Map> for Value {
    fn from(map: Map) -> Self {
        Value::Map(map.0)
    }
}

/// Encodes `value` in CTAP2 canonical form, ordering all nested maps.
///
/// # Errors
///
/// Returns an [`EncodeError`] if the value has no canonical CTAP2 form.
pub fn encode(value: impl Into<Value>) -> Result<Vec<u8>, EncodeError> {
    serialize(&canonicalize(value.into())?)
}

fn serialize(value: &Value) -> Result<Vec<u8>, EncodeError> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).map_err(|_| EncodeError::Serialize)?;
    Ok(out)
}

fn canonicalize(value: Value) -> Result<Value, EncodeError> {
    match value {
        Value::Integer(_) | Value::Bytes(_) | Value::Text(_) | Value::Bool(_) | Value::Null => {
            Ok(value)
        }
        Value::Array(items) => items
            .into_iter()
            .map(canonicalize)
            .collect::<Result<_, _>>()
            .map(Value::Array),
        Value::Map(entries) => canonicalize_map(entries),
        _ => Err(EncodeError::UnsupportedValue),
    }
}

fn canonicalize_map(entries: Vec<(Value, Value)>) -> Result<Value, EncodeError> {
    let mut keyed = entries
        .into_iter()
        .map(|(key, value)| {
            if !matches!(key, Value::Integer(_) | Value::Text(_)) {
                return Err(EncodeError::UnsupportedKey);
            }
            // A head byte carries the major type and then the length, so a
            // plain bytewise comparison of encoded integer and text keys is
            // exactly the CTAP2 order.
            Ok((serialize(&key)?, key, canonicalize(value)?))
        })
        .collect::<Result<Vec<_>, _>>()?;
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    if keyed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(EncodeError::DuplicateKey);
    }
    Ok(Value::Map(
        keyed.into_iter().map(|(_, k, v)| (k, v)).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(encoded: &[u8]) -> Vec<Value> {
        let value: Value = ciborium::from_reader(encoded).unwrap();
        value
            .into_map()
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }

    fn map_of(keys: impl IntoIterator<Item = Value>) -> Map {
        keys.into_iter().fold(Map::new(), |m, k| m.entry(k, 0))
    }

    fn assert_order(expected: &[Value]) {
        let reversed = expected.iter().rev().cloned();
        assert_eq!(keys(&encode(map_of(reversed)).unwrap()), expected);
    }

    #[test]
    fn unsigned_keys_ascend_across_length_boundaries() {
        assert_order(&[1, 2, 23, 24, 255, 256, 65536].map(Value::from));
    }

    #[test]
    fn cose_key_order_is_positive_then_negative_by_magnitude() {
        let encoded = encode(
            Map::new()
                .entry(-3, 0)
                .entry(3, -7)
                .entry(-1, 1)
                .entry(1, 2)
                .entry(-2, 0),
        )
        .unwrap();
        assert_eq!(
            encoded,
            [0xA5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x00, 0x22, 0x00]
        );
    }

    #[test]
    fn text_keys_sort_by_length_then_bytes() {
        assert_order(&["b", "aa", "ab", "aaa"].map(Value::from));
        // 24 bytes needs a two-byte head and must follow every shorter key.
        let long = "a".repeat(24);
        assert_order(&["z".repeat(23).into(), long.into()]);
    }

    #[test]
    fn integer_keys_precede_text_keys() {
        assert_order(&[1000.into(), (-1).into(), "a".into()]);
    }

    #[test]
    fn nested_maps_inside_arrays_are_ordered() {
        let inner = Map::new().entry("type", 1).entry("id", 2);
        let encoded = encode(Value::Array(vec![inner.into()])).unwrap();
        assert_eq!(encoded, b"\x81\xA2\x62id\x02\x64type\x01");
    }

    #[test]
    fn rejects_duplicate_keys() {
        let map = Map::new().entry(1, 0).entry(1, 1);
        assert_eq!(encode(map), Err(EncodeError::DuplicateKey));
    }

    #[test]
    fn rejects_unsupported_keys_and_values() {
        let map = Map::new().entry(Value::Bytes(vec![1]), 0);
        assert_eq!(encode(map), Err(EncodeError::UnsupportedKey));
        assert_eq!(
            encode(Value::Float(1.0)),
            Err(EncodeError::UnsupportedValue)
        );
        assert_eq!(
            encode(Value::Tag(0, Box::new(0.into()))),
            Err(EncodeError::UnsupportedValue)
        );
    }
}
