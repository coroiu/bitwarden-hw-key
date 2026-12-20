//! The build-id marker firmware embeds in its image, so a host tool can read
//! which build an ELF file contains and check that the same build is the one
//! answering after a flash.

/// Bytes preceding the build id in the image.
pub const MARKER_PREFIX: &str = "bhk-build-id:";
/// Bytes following the build id in the image.
pub const MARKER_SUFFIX: &str = ":bhk-end";
/// Longest build id [`extract`] accepts.
const MAX_BUILD_ID_LEN: usize = 128;

/// Wraps a build id (anything `concat!` accepts) in the marker.
#[macro_export]
macro_rules! build_id_marker {
    ($($id:tt)*) => {
        concat!("bhk-build-id:", $($id)*, ":bhk-end")
    };
}

/// Finds the first well-formed marker in `image` and returns its build id.
#[must_use]
pub fn extract(image: &[u8]) -> Option<String> {
    let prefix = MARKER_PREFIX.as_bytes();
    let suffix = MARKER_SUFFIX.as_bytes();
    image
        .windows(prefix.len())
        .enumerate()
        .filter(|(_, window)| *window == prefix)
        .find_map(|(at, _)| {
            let rest = &image[at + prefix.len()..];
            let rest = &rest[..rest.len().min(MAX_BUILD_ID_LEN + suffix.len())];
            let end = rest.windows(suffix.len()).position(|w| w == suffix)?;
            let id = &rest[..end];
            if id.is_empty() || !id.iter().all(u8::is_ascii_graphic) {
                return None;
            }
            String::from_utf8(id.to_vec()).ok()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_output_is_what_extract_reads() {
        let image = [b"\x7fELF junk\0".as_slice(), build_id_marker!("abc123-dirty", "+demo-seed").as_bytes(), b"\0more"].concat();
        assert_eq!(extract(&image).as_deref(), Some("abc123-dirty+demo-seed"));
    }

    #[test]
    fn skips_a_bare_prefix_and_finds_the_real_marker() {
        let image = [MARKER_PREFIX.as_bytes(), b"\0\0", build_id_marker!("f00").as_bytes()].concat();
        assert_eq!(extract(&image).as_deref(), Some("f00"));
    }

    #[test]
    fn image_without_a_marker_yields_none() {
        assert_eq!(extract(b"nothing here"), None);
    }
}
