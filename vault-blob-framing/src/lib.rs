//! Pure `{magic, version, len, crc32}` blob framing for
//! `firmware::board::vault_blob_storage::VaultBlobStorage` (bead
//! `ai-bitwarden-hw-key-46o.3`). No `esp` dependency, no I/O of its own
//! (flash is reached only through the [`Flash`] trait) -- this crate
//! decides what to erase so no earlier blob survives
//! ([`erase_for_rewrite`], and [`scrub_if_invalid`] for what an interrupted
//! save or clear left behind), turns a payload `&[u8]` into the bytes that belong at the front of
//! the `vault` partition, and validates what a caller read back off real
//! (possibly corrupt, possibly partially-written) flash. See the crate's
//! `Cargo.toml` doc comment for why this split exists (host-testability).
//!
//! # Wire layout
//!
//! ```text
//! offset  size  field
//! 0       4     magic    (little-endian u32, MAGIC)
//! 4       4     version  (little-endian u32, VERSION)
//! 8       4     len      (little-endian u32, payload length in bytes)
//! 12      4     crc32    (little-endian u32, CRC-32/ISO-HDLC of the payload)
//! 16      len   payload  (the caller's raw bytes, e.g. a CBOR-encoded vault)
//! ```
//!
//! [`HEADER_LEN`] (16) is the size of everything before `payload`.
//!
//! # Corruption / partial-write handling
//!
//! [`BlobHeader::decode`] rejects a header whose `magic`/`version` don't
//! match (covers: freshly-erased flash, which reads back as all `0xFF` and
//! will never coincidentally equal [`MAGIC`]; a completely different or
//! future blob format). [`validate_payload`] additionally rejects a
//! `payload` whose length or CRC-32 don't match what the header claims
//! (covers: a write that was interrupted -- e.g. by power loss -- after
//! the header landed but before the payload finished). Both failure modes
//! are surfaced identically to callers (`None`/`false`) -- deliberately
//! not distinguished, since `VaultBlobStorage::get`'s contract (per Ada's
//! design) is "corrupt or partial looks exactly like absent", so
//! `bhk_core::vault_persistence::load` falls back to its existing
//! graceful "start empty, re-sync" path either way. There is no A/B
//! buffering or generation counter here -- out of scope for this `PoC`
//! per that design comment.

#![forbid(unsafe_code)]

/// Magic value identifying a valid vault blob header. Chosen so a
/// freshly-erased flash sector (`0xFF` bytes) can never coincidentally
/// decode as this value. Read as bytes (little-endian) this spells
/// `"1LBV"` -- "Vault `BLob` v1", reversed by endianness; the mnemonic
/// only matters for a human hex-dumping the partition, the value itself
/// is arbitrary.
pub const MAGIC: u32 = 0x3142_4C56;

/// Current blob format version. [`BlobHeader::decode`] rejects any other
/// value -- there is no cross-version migration logic (nor any other
/// version to migrate from yet); a mismatch is treated the same as any
/// other corruption (see the module doc comment).
pub const VERSION: u32 = 1;

/// Size in bytes of the fixed header ([`MAGIC`] + [`VERSION`] + `len` +
/// `crc32`, each a little-endian `u32`) that precedes the payload on the
/// `vault` partition. Already a multiple of 4, so writing exactly a
/// header's worth of bytes never itself violates flash write-alignment.
pub const HEADER_LEN: usize = 16;

/// The fixed-size header that precedes a vault blob's payload on flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobHeader {
    /// Length of the payload in bytes (NOT including any word-alignment
    /// padding [`encode_blob`] may have appended after it on flash --
    /// callers read back exactly this many payload bytes, never more).
    pub len: u32,
    /// CRC-32/ISO-HDLC (the common "CRC-32" / zlib / PNG variant --
    /// reflected input/output, polynomial `0xEDB88320`, initial value and
    /// final XOR both `0xFFFF_FFFF`) of the payload bytes, computed by
    /// [`crc32`].
    pub crc32: u32,
}

impl BlobHeader {
    /// Encodes this header as its on-flash byte representation
    /// ([`HEADER_LEN`] bytes: `magic`, [`VERSION`], `len`, `crc32`, each
    /// little-endian).
    #[must_use]
    pub fn encode(self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        out[4..8].copy_from_slice(&VERSION.to_le_bytes());
        out[8..12].copy_from_slice(&self.len.to_le_bytes());
        out[12..16].copy_from_slice(&self.crc32.to_le_bytes());
        out
    }

    /// Decodes a header from exactly [`HEADER_LEN`] bytes, returning
    /// `None` if `magic` or `version` don't match the values this crate
    /// currently writes (see the module doc comment's "Corruption /
    /// partial-write handling" section -- this covers freshly-erased
    /// flash and any other format mismatch identically).
    ///
    /// Does **not** validate `len`/`crc32` against a payload -- callers
    /// that have a payload in hand should follow this with
    /// [`validate_payload`].
    ///
    /// Does not panic: `bytes` is a fixed-size `[u8; HEADER_LEN]`, so
    /// every field read below is a plain array index at a constant,
    /// in-bounds offset -- there is no `unwrap`/`expect` on this path.
    #[must_use]
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Option<Self> {
        let read_u32 = |offset: usize| u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]]);

        let magic = read_u32(0);
        let version = read_u32(4);
        if magic != MAGIC || version != VERSION {
            return None;
        }

        let len = read_u32(8);
        let crc32 = read_u32(12);
        Some(Self { len, crc32 })
    }
}

/// Computes the CRC-32/ISO-HDLC checksum of `data` (see [`BlobHeader::
/// crc32`]'s doc comment for the exact variant). A plain bit-by-bit
/// implementation, not a lookup table -- this runs at most once per
/// `VaultBlobStorage::set`/`get` call (not in any render/input hot path),
/// over at most a couple hundred KB, so the simpler, more obviously
/// correct implementation is preferred over a table-driven one.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    const POLY: u32 = 0xEDB8_8320;
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (POLY & mask);
        }
    }
    !crc
}

/// Builds the full on-flash byte sequence for `payload`: [`HEADER_LEN`]
/// bytes of header (see [`BlobHeader::encode`]) followed by `payload`
/// verbatim, with **no trailing padding** -- callers that need the total
/// write length word-aligned (real flash writes on the `vault` partition
/// do, per `VaultBlobStorage`'s doc comment) are responsible for padding
/// the result themselves; this crate has no opinion on flash alignment.
#[must_use]
pub fn encode_blob(payload: &[u8]) -> Vec<u8> {
    let header = BlobHeader { len: u32::try_from(payload.len()).unwrap_or(u32::MAX), crc32: crc32(payload) };
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    out
}

/// Returns `true` if `payload`'s length and CRC-32 match what `header`
/// claims -- the second half of validating a blob read back off flash
/// (see [`BlobHeader::decode`] for the first half, and the module doc
/// comment's "Corruption / partial-write handling" section for why a
/// mismatch here is treated identically to a bad magic/version).
#[must_use]
pub fn validate_payload(header: &BlobHeader, payload: &[u8]) -> bool {
    u32::try_from(payload.len()).is_ok_and(|len| len == header.len) && crc32(payload) == header.crc32
}

/// The raw flash region a blob lives in, as far as [`erase_for_rewrite`]
/// needs to see it. Offsets are relative to the start of the region.
pub trait Flash {
    /// Error reported by the underlying driver.
    type Error;

    /// Total size of the region in bytes, a multiple of [`Flash::erase_size`].
    fn capacity(&self) -> usize;

    /// Size in bytes of the smallest erasable block.
    fn erase_size(&self) -> usize;

    /// Fills `buf` from `offset`.
    ///
    /// # Errors
    ///
    /// Returns the driver's error if the read fails.
    fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), Self::Error>;

    /// Erases `len` bytes at `offset` (both multiples of the erase size),
    /// leaving them reading as `0xFF`.
    ///
    /// # Errors
    ///
    /// Returns the driver's error if the erase fails.
    fn erase(&mut self, offset: usize, len: usize) -> Result<(), Self::Error>;
}

/// Reads the blob at the start of `flash`. `Ok(None)` means the region was
/// read successfully and holds no valid blob (blank, unknown magic or
/// [`VERSION`], impossible length, or CRC mismatch).
///
/// # Errors
///
/// Returns the first error reported by `flash`. That says nothing about
/// whether the blob is valid.
pub fn read_blob<F: Flash>(flash: &mut F) -> Result<Option<Vec<u8>>, F::Error> {
    let mut header_bytes = [0u8; HEADER_LEN];
    flash.read(0, &mut header_bytes)?;
    let Some(header) = BlobHeader::decode(&header_bytes) else {
        return Ok(None);
    };

    let len = header.len as usize;
    if len > flash.capacity().saturating_sub(HEADER_LEN) {
        return Ok(None);
    }

    let mut payload = vec![0u8; len];
    flash.read(HEADER_LEN, &mut payload)?;
    Ok(validate_payload(&header, &payload).then_some(payload))
}

/// What [`scrub_if_invalid`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scrub {
    /// A valid blob is stored; nothing was erased.
    Kept,
    /// There is no valid blob; the whole region is now blank.
    Blank,
}

/// Erases every non-blank block if `flash` holds no valid blob (as judged by
/// [`read_blob`]), so that plaintext left by an interrupted save or removal
/// does not stay in flash while the store reads as empty.
///
/// The blob is read twice and erased only if both reads find it invalid, so a
/// single bad read that reports success cannot destroy a valid blob.
///
/// A blob of an unknown [`VERSION`] counts as invalid. A future format bump
/// must take that into account.
///
/// # Errors
///
/// Returns the first error reported by `flash`. If it came from reading the
/// blob, nothing has been erased: an unreadable blob may well be valid.
pub fn scrub_if_invalid<F: Flash>(flash: &mut F) -> Result<Scrub, F::Error> {
    if read_blob(flash)?.is_some() || read_blob(flash)?.is_some() {
        return Ok(Scrub::Kept);
    }
    erase_for_rewrite(flash, 0)?;
    Ok(Scrub::Blank)
}

/// Prepares `flash` for a blob of `write_len` bytes at offset 0 (`0` to
/// just remove the current blob), so that once those bytes are written no
/// byte of any earlier blob remains anywhere in the region.
///
/// The blocks the new blob will occupy are always erased. Every block after
/// them is read and erased only if it is not already blank, which avoids
/// wearing and waiting on the whole region.
///
/// The old blob's extent is deliberately **not** taken from its header: the
/// header may be gone or wrong (an interrupted write or erase, or firmware
/// that erased only the first block on removal) while later blocks still
/// hold plaintext.
///
/// # Errors
///
/// Returns the first error reported by `flash`; the region may then still
/// hold old data.
pub fn erase_for_rewrite<F: Flash>(flash: &mut F, write_len: usize) -> Result<(), F::Error> {
    let capacity = flash.capacity();
    let block = flash.erase_size().max(1);
    let write_end = write_len.div_ceil(block).saturating_mul(block).min(capacity);

    let mut buf = vec![0u8; block];
    // Start of the run of blocks awaiting erase; adjacent blocks are erased
    // in one call.
    let mut run_start = (write_end > 0).then_some(0);
    let mut offset = write_end;
    while offset < capacity {
        let len = block.min(capacity - offset);
        flash.read(offset, &mut buf[..len])?;
        if buf[..len].iter().any(|&b| b != 0xFF) {
            run_start.get_or_insert(offset);
        } else if let Some(start) = run_start.take() {
            flash.erase(start, offset - start)?;
        }
        offset += len;
    }
    if let Some(start) = run_start {
        flash.erase(start, capacity - start)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        crc32, encode_blob, erase_for_rewrite, read_blob, scrub_if_invalid, validate_payload, BlobHeader, Flash, Scrub, HEADER_LEN, MAGIC,
        VERSION,
    };

    #[test]
    fn crc32_matches_known_vector() {
        // "123456789" -> 0xCBF43926 is the standard CRC-32/ISO-HDLC check
        // value (the one every CRC-32 reference table quotes) -- confirms
        // this implementation picked the right polynomial/init/refin/
        // refout/xorout combination, not just "a" CRC-32 variant.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn crc32_empty_input() {
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn header_round_trips_through_encode_decode() {
        let header = BlobHeader { len: 12345, crc32: 0xDEAD_BEEF };
        let encoded = header.encode();
        assert_eq!(encoded.len(), HEADER_LEN);
        let decoded = BlobHeader::decode(&encoded).expect("valid header must decode");
        assert_eq!(decoded, header);
    }

    #[test]
    fn decode_rejects_bad_magic() {
        let mut bytes = BlobHeader { len: 0, crc32: 0 }.encode();
        bytes[0] ^= 0xFF; // corrupt one byte of the magic
        assert!(BlobHeader::decode(&bytes).is_none());
    }

    #[test]
    fn decode_rejects_bad_version() {
        let mut bytes = BlobHeader { len: 0, crc32: 0 }.encode();
        bytes[4..8].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert!(BlobHeader::decode(&bytes).is_none());
    }

    #[test]
    fn decode_rejects_erased_flash() {
        // A freshly-erased NOR flash sector reads back as all 0xFF --
        // must never be mistaken for a valid header.
        let erased = [0xFFu8; HEADER_LEN];
        assert!(BlobHeader::decode(&erased).is_none());
    }

    #[test]
    fn encode_blob_round_trips_via_manual_parse() {
        let payload = b"hello vault blob, this stands in for a CBOR-encoded credential list";
        let framed = encode_blob(payload);
        assert_eq!(framed.len(), HEADER_LEN + payload.len());

        let header_bytes: [u8; HEADER_LEN] = framed[..HEADER_LEN].try_into().expect("framed has at least HEADER_LEN bytes");
        let header = BlobHeader::decode(&header_bytes).expect("encode_blob produces a valid header");
        let read_payload = &framed[HEADER_LEN..];
        assert!(validate_payload(&header, read_payload));
        assert_eq!(read_payload, payload);
    }

    #[test]
    fn encode_blob_empty_payload() {
        let framed = encode_blob(b"");
        assert_eq!(framed.len(), HEADER_LEN);
        let header_bytes: [u8; HEADER_LEN] = framed[..HEADER_LEN].try_into().unwrap();
        let header = BlobHeader::decode(&header_bytes).unwrap();
        assert_eq!(header.len, 0);
        assert!(validate_payload(&header, b""));
    }

    #[test]
    fn validate_payload_rejects_truncated_payload() {
        let payload = b"a realistic-length payload that will be truncated to simulate a partial write";
        let header = BlobHeader { len: u32::try_from(payload.len()).unwrap(), crc32: crc32(payload) };
        let truncated = &payload[..payload.len() / 2];
        assert!(!validate_payload(&header, truncated));
    }

    #[test]
    fn validate_payload_rejects_bit_flip() {
        let payload = b"another realistic payload to corrupt a single byte of";
        let header = BlobHeader { len: u32::try_from(payload.len()).unwrap(), crc32: crc32(payload) };
        let mut corrupted = payload.to_vec();
        corrupted[3] ^= 0x01;
        assert!(!validate_payload(&header, &corrupted));
    }

    #[test]
    fn validate_payload_accepts_exact_match() {
        let payload = b"exact match payload";
        let header = BlobHeader { len: u32::try_from(payload.len()).unwrap(), crc32: crc32(payload) };
        assert!(validate_payload(&header, payload));
    }

    #[test]
    fn magic_never_equals_erased_flash_pattern() {
        // Sanity-check the "erased flash can never coincidentally match"
        // property MAGIC's doc comment claims.
        assert_ne!(MAGIC, 0xFFFF_FFFF);
        assert_ne!(MAGIC.to_le_bytes(), [0xFFu8; 4]);
    }

    const BLOCK: usize = 64;
    const BLOCKS: usize = 8;

    /// NOR-flash stand-in: erase sets bytes to `0xFF`, writes can only clear
    /// bits.
    struct FakeFlash {
        bytes: Vec<u8>,
        erases: Vec<(usize, usize)>,
        /// Any read touching this offset fails.
        bad_offset: Option<usize>,
        /// The next read touching this offset returns a flipped bit there and
        /// reports success; later reads are correct.
        glitch_offset: Option<usize>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ReadError;

    impl FakeFlash {
        fn blank() -> Self {
            Self { bytes: vec![0xFF; BLOCK * BLOCKS], erases: Vec::new(), bad_offset: None, glitch_offset: None }
        }

        /// Erase-then-write, as the firmware adapter does.
        fn set(&mut self, payload: &[u8]) {
            let framed = encode_blob(payload);
            erase_for_rewrite(self, framed.len()).unwrap();
            for (cell, byte) in self.bytes.iter_mut().zip(&framed) {
                *cell &= byte;
            }
        }

        fn remove(&mut self) {
            erase_for_rewrite(self, 0).unwrap();
        }

        /// Everything past the blob for `payload` is blank, and the blob
        /// itself is intact.
        fn holds_only(&self, payload: &[u8]) -> bool {
            let framed = encode_blob(payload);
            self.bytes[..framed.len()] == framed[..] && self.bytes[framed.len()..].iter().all(|&b| b == 0xFF)
        }

        fn is_blank(&self) -> bool {
            self.bytes.iter().all(|&b| b == 0xFF)
        }
    }

    impl Flash for FakeFlash {
        type Error = ReadError;

        fn capacity(&self) -> usize {
            self.bytes.len()
        }

        fn erase_size(&self) -> usize {
            BLOCK
        }

        fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), Self::Error> {
            if self.bad_offset.is_some_and(|bad| (offset..offset + buf.len()).contains(&bad)) {
                return Err(ReadError);
            }
            buf.copy_from_slice(&self.bytes[offset..offset + buf.len()]);
            if let Some(glitch) = self.glitch_offset.filter(|g| (offset..offset + buf.len()).contains(g)) {
                buf[glitch - offset] ^= 0x01;
                self.glitch_offset = None;
            }
            Ok(())
        }

        fn erase(&mut self, offset: usize, len: usize) -> Result<(), Self::Error> {
            assert_eq!((offset % BLOCK, len % BLOCK), (0, 0), "erase must be block aligned");
            assert!(len > 0);
            self.bytes[offset..offset + len].fill(0xFF);
            self.erases.push((offset, len));
            Ok(())
        }
    }

    #[test]
    fn remove_leaves_nothing_of_a_multi_block_blob() {
        let mut flash = FakeFlash::blank();
        flash.set(&[0x5A; BLOCK * 3]);
        flash.remove();
        assert!(flash.is_blank());
    }

    #[test]
    fn smaller_rewrite_leaves_no_earlier_bytes() {
        let mut flash = FakeFlash::blank();
        flash.set(&[0x5A; BLOCK * 5]);
        flash.set(&[0xA5; 10]);
        assert!(flash.holds_only(&[0xA5; 10]));
    }

    #[test]
    fn remove_cleans_a_tail_whose_header_is_already_gone() {
        // What removal by older firmware left behind: only block 0 erased.
        let mut flash = FakeFlash::blank();
        flash.set(&[0x5A; BLOCK * 4]);
        flash.erase(0, BLOCK).unwrap();
        flash.remove();
        assert!(flash.is_blank());
    }

    #[test]
    fn leftovers_beyond_a_blank_gap_are_erased() {
        let mut flash = FakeFlash::blank();
        flash.bytes[BLOCK * 2 + 7] = 0;
        flash.bytes[BLOCK * BLOCKS - 1] = 0;
        flash.remove();
        assert!(flash.is_blank());
        assert_eq!(flash.erases, vec![(BLOCK * 2, BLOCK), (BLOCK * (BLOCKS - 1), BLOCK)]);
    }

    #[test]
    fn blank_blocks_are_not_erased() {
        let mut flash = FakeFlash::blank();
        flash.remove();
        assert!(flash.erases.is_empty());

        flash.set(&[1; 10]);
        assert_eq!(flash.erases, vec![(0, BLOCK)]);
    }

    #[test]
    fn adjacent_blocks_are_erased_in_one_call() {
        let mut flash = FakeFlash::blank();
        flash.set(&[0x5A; BLOCK * 3]);
        flash.erases.clear();
        flash.set(&[0xA5; 10]);
        assert_eq!(flash.erases, vec![(0, BLOCK * 4)]);
    }

    #[test]
    fn a_blob_filling_the_region_can_be_replaced_and_removed() {
        let mut flash = FakeFlash::blank();
        let full = vec![0x5A; BLOCK * BLOCKS - HEADER_LEN];
        flash.set(&full);
        flash.set(&full);
        assert!(flash.holds_only(&full));
        flash.remove();
        assert!(flash.is_blank());
    }

    /// A flash holding a three-block blob, with the erase log cleared.
    fn saved() -> (FakeFlash, Vec<u8>) {
        let payload = vec![0x5A; BLOCK * 3];
        let mut flash = FakeFlash::blank();
        flash.set(&payload);
        flash.erases.clear();
        (flash, payload)
    }

    #[test]
    fn scrub_keeps_a_valid_blob() {
        let (mut flash, payload) = saved();
        assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Kept));
        assert!(flash.erases.is_empty());
        assert_eq!(read_blob(&mut flash), Ok(Some(payload)));
    }

    #[test]
    fn scrub_keeps_valid_empty_and_region_filling_blobs() {
        for payload in [Vec::new(), vec![0x5A; BLOCK * BLOCKS - HEADER_LEN]] {
            let mut flash = FakeFlash::blank();
            flash.set(&payload);
            flash.erases.clear();
            assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Kept));
            assert!(flash.erases.is_empty());
        }
    }

    #[test]
    fn scrub_of_blank_flash_erases_nothing() {
        let mut flash = FakeFlash::blank();
        assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Blank));
        assert!(flash.erases.is_empty());
    }

    #[test]
    fn scrub_erases_a_tail_left_behind_a_blank_header() {
        let (mut flash, _) = saved();
        flash.erase(0, BLOCK).unwrap();
        assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Blank));
        assert!(flash.is_blank());
    }

    #[test]
    fn scrub_erases_an_interrupted_write() {
        let (mut flash, payload) = saved();
        flash.bytes[HEADER_LEN + payload.len() - 1] = 0xFF; // last byte never programmed
        assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Blank));
        assert!(flash.is_blank());
    }

    #[test]
    fn scrub_erases_bad_header_fields() {
        // magic, version, and a length that cannot fit in the region
        for offset in [0, 4, 11] {
            let (mut flash, _) = saved();
            flash.bytes[offset] ^= 0x80;
            assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Blank), "header byte {offset}");
            assert!(flash.is_blank());
        }
    }

    #[test]
    fn scrub_keeps_a_valid_blob_that_reads_bad_once() {
        // header, then payload
        for bad in [0, HEADER_LEN + BLOCK] {
            let (mut flash, payload) = saved();
            flash.glitch_offset = Some(bad);
            assert_eq!(scrub_if_invalid(&mut flash), Ok(Scrub::Kept), "bad offset {bad}");
            assert_eq!(flash.glitch_offset, None, "the bad read must have happened");
            assert!(flash.erases.is_empty());
            assert_eq!(read_blob(&mut flash), Ok(Some(payload)));
        }
    }

    #[test]
    fn scrub_erases_nothing_when_the_blob_cannot_be_read() {
        // header, then payload
        for bad in [0, HEADER_LEN + BLOCK] {
            let (mut flash, payload) = saved();
            flash.bad_offset = Some(bad);
            assert_eq!(scrub_if_invalid(&mut flash), Err(ReadError), "bad offset {bad}");
            assert!(flash.erases.is_empty());

            flash.bad_offset = None;
            assert_eq!(read_blob(&mut flash), Ok(Some(payload)));
        }
    }
}
