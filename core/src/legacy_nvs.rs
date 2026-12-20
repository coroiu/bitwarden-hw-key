//! The encoding `esp-idf-svc`'s `EspNvs::set_raw` gives values shorter than
//! 8 bytes: one `u64` entry holding the length in its low byte and the bytes
//! above it. Firmware used to write with it and still has to read it.

/// The bytes `value` encodes, or `None` if it is not such an entry.
#[must_use]
pub fn decode_small_value(value: u64) -> Option<Vec<u8>> {
    let bytes = value.to_le_bytes();
    bytes[1..].get(..usize::from(bytes[0])).map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_length_then_bytes_from_the_low_end() {
        assert_eq!(decode_small_value(0x0101), Some(vec![1]));
        assert_eq!(decode_small_value(0x0001), Some(vec![0]));
        assert_eq!(decode_small_value(0x0302_0103), Some(vec![1, 2, 3]));
        assert_eq!(decode_small_value(0), Some(Vec::new()));
        assert_eq!(decode_small_value(0x0706_0504_0302_0107), Some(vec![1, 2, 3, 4, 5, 6, 7]));
    }

    #[test]
    fn rejects_a_length_that_does_not_fit_the_entry() {
        assert_eq!(decode_small_value(8), None);
    }
}
