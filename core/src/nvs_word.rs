//! The encoding `esp-idf-svc`'s `EspNvs::set_raw` gives values shorter than
//! 8 bytes: one `u64` entry holding the length in its low byte and the bytes
//! above it. Stored settings are in this form, so firmware keeps using it.

/// The entry for `value`, or `None` if it is too long for one.
#[must_use]
pub fn encode(value: &[u8]) -> Option<u64> {
    let mut bytes = [0; 8];
    bytes[1..].get_mut(..value.len())?.copy_from_slice(value);
    bytes[0] = u8::try_from(value.len()).ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// The bytes `word` encodes, or `None` if it is not such an entry.
#[must_use]
pub fn decode(word: u64) -> Option<Vec<u8>> {
    let bytes = word.to_le_bytes();
    bytes[1..].get(..usize::from(bytes[0])).map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words `set_raw` wrote, which devices hold.
    #[test]
    fn matches_the_length_then_bytes_layout() {
        for (value, word) in [
            (&[][..], 0),
            (&[0], 0x0001),
            (&[1], 0x0101),
            (&[1, 2, 3], 0x0302_0103),
            (&[1, 2, 3, 4, 5, 6, 7], 0x0706_0504_0302_0107),
        ] {
            assert_eq!(encode(value), Some(word));
            assert_eq!(decode(word).as_deref(), Some(value));
        }
    }

    #[test]
    fn eight_bytes_do_not_fit() {
        assert_eq!(encode(&[0; 8]), None);
        assert_eq!(decode(8), None);
    }
}
