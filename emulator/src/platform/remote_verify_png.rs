//! Converts a `device_link::MessageType::FramebufferData` sequence's
//! reassembled raw pixel bytes into a PNG -- the host-side half of the
//! agent verify-seam's capture path (WS5, bead ai-bitwarden-hw-key-2ox.5):
//! once a captured device frame is reassembled from its chunked wire form,
//! this is what turns it into something an agent (or a human) can actually
//! look at, exactly like [`super::headless_surface::HeadlessSurface::encode_png`]
//! does for the emulator's own in-memory framebuffer.
//!
//! Deliberately reuses [`super::headless_surface::rgb565_raw_to_rgb888`]
//! rather than re-deriving the channel-expansion convention a second time
//! -- the whole point of sharing that helper is that a screenshot taken
//! over HTTP (headless) and one taken over serial (a real T-Embed running
//! the `remote-verify` firmware feature) are pixel-identical for the same
//! underlying Rgb565 value.

use super::headless_surface::rgb565_raw_to_rgb888;

/// Errors from [`framebuffer_bytes_to_png`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramebufferPngError {
    /// `bytes.len()` wasn't exactly `width * height * 2`.
    WrongLength { expected: usize, actual: usize },
}

/// Decodes `bytes` -- raw big-endian Rgb565 pixel data, row-major, exactly
/// `bhk_core::platform::FrameBuffer565::write_be_bytes`'s output format
/// (the same bytes a `CapturingSurface::flush` on the real T-Embed stores,
/// and a `device_link::MessageType::FramebufferData` sequence's payload
/// carries after its 5-byte `FramebufferHeader`) -- into an in-memory PNG.
///
/// # Errors
///
/// Returns [`FramebufferPngError::WrongLength`] if `bytes.len() != width *
/// height * 2`.
///
/// # Panics
///
/// Panics if in-memory PNG encoding fails, which should not be possible
/// for a buffer built directly from well-formed pixel bytes (no filesystem
/// or format-mismatch failure modes apply here) -- mirrors
/// `HeadlessSurface::encode_png`'s identical panic contract.
pub fn framebuffer_bytes_to_png(width: u16, height: u16, bytes: &[u8]) -> Result<Vec<u8>, FramebufferPngError> {
    let expected = usize::from(width) * usize::from(height) * 2;
    if bytes.len() != expected {
        return Err(FramebufferPngError::WrongLength { expected, actual: bytes.len() });
    }

    let mut image = image::RgbImage::new(u32::from(width), u32::from(height));
    for (index, chunk) in bytes.chunks_exact(2).enumerate() {
        let value = u16::from_be_bytes([chunk[0], chunk[1]]);
        // `index` never approaches `u32::MAX` for any panel this project
        // targets (320x170 = 54,400 pixels) -- same non-concern
        // `HeadlessSurface::encode_png`'s identical cast already documents.
        #[allow(clippy::cast_possible_truncation)]
        let index = index as u32;
        let x = index % u32::from(width);
        let y = index / u32::from(width);
        image.put_pixel(x, y, image::Rgb(rgb565_raw_to_rgb888(value)));
    }

    let mut buffer = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
        .expect("in-memory PNG encode should never fail");
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_length_is_rejected() {
        assert_eq!(
            framebuffer_bytes_to_png(2, 2, &[0u8; 3]),
            Err(FramebufferPngError::WrongLength { expected: 8, actual: 3 })
        );
    }

    #[test]
    fn decodes_a_solid_red_frame() {
        // Rgb565 pure red = 0xF800 big-endian -> bytes [0xF8, 0x00].
        let bytes = [0xF8, 0x00].repeat(4); // 2x2
        let png = framebuffer_bytes_to_png(2, 2, &bytes).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(decoded.width(), 2);
        assert_eq!(decoded.height(), 2);
        for pixel in decoded.pixels() {
            assert_eq!(*pixel, image::Rgb([0xF8, 0x00, 0x00]));
        }
    }

    #[test]
    fn decodes_a_solid_green_frame() {
        // Rgb565 pure green = 0x07E0 big-endian -> bytes [0x07, 0xE0].
        let bytes = [0x07, 0xE0].repeat(4); // 2x2
        let png = framebuffer_bytes_to_png(2, 2, &bytes).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgb8();
        for pixel in decoded.pixels() {
            assert_eq!(*pixel, image::Rgb([0x00, 0xFC, 0x00]));
        }
    }

    #[test]
    fn preserves_pixel_positions_not_just_colors_present() {
        // Top-left pixel green, everything else black.
        let mut bytes = vec![0u8; 3 * 3 * 2];
        bytes[0] = 0x07;
        bytes[1] = 0xE0;
        let png = framebuffer_bytes_to_png(3, 3, &bytes).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(*decoded.get_pixel(0, 0), image::Rgb([0x00, 0xFC, 0x00]));
        assert_eq!(*decoded.get_pixel(1, 0), image::Rgb([0, 0, 0]));
        assert_eq!(*decoded.get_pixel(0, 1), image::Rgb([0, 0, 0]));
    }

    /// Cross-check against `HeadlessSurface::encode_png`'s own conversion:
    /// building a `FrameBuffer565`, flushing it through a `HeadlessSurface`,
    /// and independently taking its raw wire bytes through
    /// `framebuffer_bytes_to_png` must produce byte-identical PNGs -- the
    /// whole point of sharing `rgb565_raw_to_rgb888` between the two paths.
    #[test]
    fn matches_headless_surface_encode_png_for_the_same_frame() {
        use crate::platform::HeadlessSurface;
        use bhk_core::platform::{DisplaySurface, FrameBuffer565};
        use embedded_graphics::pixelcolor::{Rgb565, WebColors};
        use embedded_graphics::prelude::DrawTarget;

        let mut framebuffer = FrameBuffer565::new(4, 4);
        framebuffer.clear(Rgb565::CSS_HOT_PINK).unwrap();

        let mut headless = HeadlessSurface::new();
        headless.flush(&framebuffer).unwrap();
        let headless_png = headless.encode_png().unwrap();

        let mut wire_bytes = vec![0u8; 4 * 4 * 2];
        framebuffer.write_be_bytes(&mut wire_bytes);
        let wire_png = framebuffer_bytes_to_png(4, 4, &wire_bytes).unwrap();

        let headless_decoded = image::load_from_memory(&headless_png).unwrap().to_rgb8();
        let wire_decoded = image::load_from_memory(&wire_png).unwrap().to_rgb8();
        assert_eq!(headless_decoded, wire_decoded);
    }
}
