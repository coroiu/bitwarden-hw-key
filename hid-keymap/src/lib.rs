//! `hid-keymap`: US-ASCII text -> USB HID boot-keyboard input report
//! sequence, for M2 (Type it: BLE HID keyboard output),
//! `ai-bitwarden-hw-key-gty.2`.
//!
//! This crate is the layout/scancode layer only -- it has no knowledge of
//! BLE, GATT, or `bhk-core`, and produces plain in-memory
//! [`HidReport`] values. The firmware's BLE HID actuator
//! (`ai-bitwarden-hw-key-gty.9`) is the thing that actually sends these
//! bytes as HID boot-keyboard input reports; this crate just computes what
//! those bytes should be, which is why it's isolated as its own
//! dependency-light, host-unit-testable crate (see `Cargo.toml`).
//!
//! # Report shape
//!
//! [`HidReport`] models the 8-byte USB HID boot-keyboard input report:
//! one modifier byte, one reserved byte (always `0`), and up to 6
//! simultaneous key usage IDs. This crate never needs more than one key
//! down at a time, so [`HidReport::key_down`] always fills only the first
//! key slot.
//!
//! # Sequencing
//!
//! [`text_to_reports`] walks the input `&str` char by char and, for each
//! mappable character, pushes a key-DOWN report (usage ID + modifier byte
//! for that character) immediately followed by a key-UP report (all
//! zero). Every character gets its own down+up pair -- there is no
//! "already held" fast path that skips the up report when the same key
//! repeats. That matters for input like `"aa"` or `"ll"`: an
//! implementation that only emits a fresh key-DOWN when the *usage id*
//! changes would collapse two presses of the same key into what a host
//! sees as one held-then-released key, losing a character. Because this
//! crate always emits an explicit key-up after every key-down, two
//! consecutive identical characters naturally produce
//! `[down, up, down, up]` -- two distinct keypresses -- with no special
//! casing required (see the `identical_consecutive_characters_*` tests).
//!
//! # Unmappable characters
//!
//! Only US-ASCII printable characters (plus `\n` as Enter and `\t` as
//! Tab) are mappable -- see [`usage::lookup`] for the exact table. Any
//! other character (non-ASCII Unicode, or an ASCII control character
//! other than `\n`/`\t`) is **dropped**, never silently corrupted or
//! substituted, and never causes a panic:
//!
//! - it is logged at `warn` level via the `log` facade, and
//! - it is collected in [`TextToReports::dropped`], so callers that want
//!   to surface this to the user (or a headless test that wants to
//!   assert nothing was silently lost) don't have to depend on a logger
//!   being installed.
//!
//! # Example
//!
//! ```
//! use hid_keymap::{text_to_reports, MODIFIER_LEFT_SHIFT};
//!
//! let result = text_to_reports("Hi!");
//! assert!(result.dropped.is_empty());
//! // 'H' -> shifted 'h', then key-up; 'i' -> unshifted, then key-up; ...
//! assert_eq!(result.reports.len(), 6);
//! assert_eq!(result.reports[0].modifiers, MODIFIER_LEFT_SHIFT);
//! assert_eq!(result.reports[1], hid_keymap::HidReport::key_up());
//! ```

pub mod typist;
pub mod usage;

/// No modifier keys held.
pub const MODIFIER_NONE: u8 = 0x00;
/// Left Shift, bit 1 of the HID boot-keyboard modifier byte.
pub const MODIFIER_LEFT_SHIFT: u8 = 0x02;

/// One USB HID boot-keyboard input report: modifier byte + up to 6
/// simultaneous key usage IDs (Keyboard/Keypad Usage Page `0x07`).
///
/// This is the 8-byte-on-the-wire shape (`[modifiers, reserved=0, key0,
/// key1, key2, key3, key4, key5]`); see [`HidReport::to_bytes`].
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct HidReport {
    /// Modifier byte, e.g. [`MODIFIER_LEFT_SHIFT`].
    pub modifiers: u8,
    /// Up to 6 simultaneous key usage IDs; unused slots are `0`
    /// (`Reserved (no event indicated)` per the HID usage table).
    pub keys: [u8; 6],
}

impl HidReport {
    /// The all-zero "no keys down" report. Also what every key-up in a
    /// [`text_to_reports`] sequence looks like.
    #[must_use]
    pub const fn key_up() -> Self {
        Self { modifiers: 0, keys: [0; 6] }
    }

    /// A report with exactly one key down (in the first key slot) under
    /// the given modifiers.
    #[must_use]
    pub const fn key_down(usage_id: u8, modifiers: u8) -> Self {
        let mut keys = [0u8; 6];
        keys[0] = usage_id;
        Self { modifiers, keys }
    }

    /// The 8-byte USB HID boot-keyboard input report wire format:
    /// `[modifiers, reserved=0, key0..key5]`.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 8] {
        let mut bytes = [0u8; 8];
        bytes[0] = self.modifiers;
        bytes[2..8].copy_from_slice(&self.keys);
        bytes
    }
}

/// A key-down spells out what is being typed, so `Debug` does not print it.
impl core::fmt::Debug for HidReport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if *self == Self::default() {
            f.write_str("HidReport(key-up)")
        } else {
            f.write_str("HidReport(<redacted>)")
        }
    }
}

/// Result of [`text_to_reports`]: the report sequence to send, plus any
/// characters that had no mapping and were dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextToReports {
    /// The key-down/key-up report sequence, in send order.
    pub reports: Vec<HidReport>,
    /// Characters from the input that had no US-ASCII HID mapping and
    /// were dropped, in the order they were encountered. Empty if every
    /// character mapped.
    pub dropped: Vec<char>,
}

/// Map US-ASCII text to a sequence of USB HID boot-keyboard input reports.
///
/// For each mappable character, pushes a key-down report followed by a
/// key-up report (see the module docs for why this correctly handles
/// repeated characters like `"aa"`). Characters with no mapping are
/// dropped: logged via `log::warn!` and recorded in
/// [`TextToReports::dropped`] -- see the module docs' "Unmappable
/// characters" section.
#[must_use]
pub fn text_to_reports(text: &str) -> TextToReports {
    let mut reports = Vec::with_capacity(text.len() * 2);
    let mut dropped = Vec::new();

    for ch in text.chars() {
        if let Some((usage_id, modifiers)) = usage::lookup(ch) {
            reports.push(HidReport::key_down(usage_id, modifiers));
            reports.push(HidReport::key_up());
        } else {
            log::warn!(
                "hid-keymap: dropping unmappable character {ch:?} (not in the US-ASCII keymap)"
            );
            dropped.push(ch);
        }
    }

    TextToReports { reports, dropped }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_string_produces_no_reports_and_nothing_dropped() {
        let result = text_to_reports("");
        assert!(result.reports.is_empty());
        assert!(result.dropped.is_empty());
    }

    #[test]
    fn lowercase_letter_is_key_down_then_key_up_with_no_modifier() {
        let result = text_to_reports("a");
        assert_eq!(result.reports.len(), 2);
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_A, MODIFIER_NONE));
        assert_eq!(result.reports[1], HidReport::key_up());
        assert!(result.dropped.is_empty());
    }

    #[test]
    fn uppercase_letter_sets_shift_modifier_on_the_down_report_only() {
        let result = text_to_reports("A");
        assert_eq!(result.reports.len(), 2);
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_A, MODIFIER_LEFT_SHIFT));
        // key-up is always all-zero, even after a shifted key-down.
        assert_eq!(result.reports[1], HidReport::key_up());
    }

    #[test]
    fn digits_map_to_unshifted_reports() {
        let result = text_to_reports("07");
        assert_eq!(result.reports.len(), 4);
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_0, MODIFIER_NONE));
        assert_eq!(
            result.reports[2],
            HidReport::key_down(usage::KEY_1 + 6, MODIFIER_NONE) // '7'
        );
    }

    #[test]
    fn representative_shifted_symbols() {
        for (ch, expected_usage) in [
            ('!', usage::KEY_1),
            ('@', usage::KEY_1 + 1),
            ('#', usage::KEY_1 + 2),
            ('(', usage::KEY_1 + 8),
            (')', usage::KEY_0),
        ] {
            let result = text_to_reports(&ch.to_string());
            assert_eq!(result.reports.len(), 2, "char {ch:?}");
            assert_eq!(
                result.reports[0],
                HidReport::key_down(expected_usage, MODIFIER_LEFT_SHIFT),
                "char {ch:?}"
            );
            assert_eq!(result.reports[1], HidReport::key_up(), "char {ch:?}");
        }
    }

    #[test]
    fn space_maps_to_unshifted_space_key() {
        let result = text_to_reports(" ");
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_SPACE, MODIFIER_NONE));
    }

    #[test]
    fn newline_maps_to_enter_and_tab_maps_to_tab() {
        let result = text_to_reports("\n\t");
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_ENTER, MODIFIER_NONE));
        assert_eq!(result.reports[2], HidReport::key_down(usage::KEY_TAB, MODIFIER_NONE));
    }

    #[test]
    fn identical_consecutive_characters_get_an_intervening_key_up() {
        // "aa" must NOT collapse into a single held keypress: the host
        // needs to see key-up between the two key-downs to register two
        // separate 'a' presses.
        let result = text_to_reports("aa");
        assert_eq!(result.reports.len(), 4);
        let down_a = HidReport::key_down(usage::KEY_A, MODIFIER_NONE);
        assert_eq!(result.reports[0], down_a);
        assert_eq!(result.reports[1], HidReport::key_up());
        assert_eq!(result.reports[2], down_a);
        assert_eq!(result.reports[3], HidReport::key_up());
    }

    #[test]
    fn identical_consecutive_uppercase_characters_also_get_an_intervening_key_up() {
        let result = text_to_reports("ll");
        assert_eq!(result.reports.len(), 4);
        assert_eq!(result.reports[1], HidReport::key_up());
        assert_eq!(result.reports[0], result.reports[2]);
    }

    #[test]
    fn unmappable_characters_are_dropped_not_panicking_and_not_corrupting_neighbors() {
        let result = text_to_reports("a\u{1F600}b"); // a, emoji, b
        assert_eq!(result.dropped, vec!['\u{1F600}']);
        // Only 'a' and 'b' produced reports -- 4 total, not 6.
        assert_eq!(result.reports.len(), 4);
        assert_eq!(result.reports[0], HidReport::key_down(usage::KEY_A, MODIFIER_NONE));
        assert_eq!(
            result.reports[2],
            HidReport::key_down(usage::KEY_A + 1, MODIFIER_NONE) // 'b'
        );
    }

    #[test]
    fn multiple_unmappable_characters_are_all_recorded_in_order() {
        let result = text_to_reports("é™x");
        assert_eq!(result.dropped, vec!['é', '™']);
        assert_eq!(result.reports.len(), 2); // just 'x'
    }

    #[test]
    fn all_dropped_input_produces_zero_reports() {
        let result = text_to_reports("é™");
        assert!(result.reports.is_empty());
        assert_eq!(result.dropped.len(), 2);
    }

    #[test]
    fn to_bytes_matches_the_8_byte_boot_keyboard_wire_format() {
        let report = HidReport::key_down(usage::KEY_A, MODIFIER_LEFT_SHIFT);
        assert_eq!(report.to_bytes(), [MODIFIER_LEFT_SHIFT, 0, usage::KEY_A, 0, 0, 0, 0, 0]);
        assert_eq!(HidReport::key_up().to_bytes(), [0u8; 8]);
    }
}
