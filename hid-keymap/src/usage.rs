//! USB HID Usage IDs (Keyboard/Keypad Usage Page, `0x07`) for a US QWERTY
//! layout, and the `char -> (usage id, modifier byte)` lookup table that
//! [`crate::text_to_reports`] drives.
//!
//! Usage IDs below are taken from the USB HID Usage Tables spec, section
//! "Keyboard/Keypad Page (0x07)". Only the keys reachable from a US-ASCII
//! printable character (plus Enter/Tab) are named here -- this is
//! deliberately not a full keyboard usage table (no function keys, arrows,
//! modifiers-as-keys, etc.), matching this crate's proof-of-concept scope.

use crate::{MODIFIER_LEFT_SHIFT, MODIFIER_NONE};

/// `a` (lowercase letters are usage IDs `KEY_A..=KEY_A + 25`, in order).
pub const KEY_A: u8 = 0x04;
/// `1` (`1`-`9` are usage IDs `KEY_1..=KEY_1 + 8`, in order; `0` is
/// [`KEY_0`], one past `9`, not part of that contiguous run).
pub const KEY_1: u8 = 0x1E;
/// `0`.
pub const KEY_0: u8 = 0x27;
/// Enter / Return.
pub const KEY_ENTER: u8 = 0x28;
/// Tab.
pub const KEY_TAB: u8 = 0x2B;
/// Space.
pub const KEY_SPACE: u8 = 0x2C;
/// `-` unshifted, `_` shifted.
pub const KEY_MINUS: u8 = 0x2D;
/// `=` unshifted, `+` shifted.
pub const KEY_EQUAL: u8 = 0x2E;
/// `[` unshifted, `{` shifted.
pub const KEY_LEFT_BRACKET: u8 = 0x2F;
/// `]` unshifted, `}` shifted.
pub const KEY_RIGHT_BRACKET: u8 = 0x30;
/// `\` unshifted, `|` shifted.
pub const KEY_BACKSLASH: u8 = 0x31;
/// `;` unshifted, `:` shifted.
pub const KEY_SEMICOLON: u8 = 0x33;
/// `'` unshifted, `"` shifted.
pub const KEY_APOSTROPHE: u8 = 0x34;
/// `` ` `` unshifted, `~` shifted.
pub const KEY_GRAVE: u8 = 0x35;
/// `,` unshifted, `<` shifted.
pub const KEY_COMMA: u8 = 0x36;
/// `.` unshifted, `>` shifted.
pub const KEY_PERIOD: u8 = 0x37;
/// `/` unshifted, `?` shifted.
pub const KEY_SLASH: u8 = 0x38;

/// Look up the USB HID `(usage id, modifier byte)` for one character under
/// a US QWERTY layout.
///
/// Covers: `a`-`z`, `A`-`Z`, `0`-`9`, space, `\n` (Enter), `\t` (Tab), and
/// the standard US-keyboard shifted/unshifted symbol row (`` !@#$%^&*()-_=+[]{}\|;:'",.<>/?`~ ``).
/// Returns `None` for anything else (control characters other than `\n`/
/// `\t`, and any non-ASCII character) -- callers decide how to handle
/// that; [`crate::text_to_reports`] drops and logs it.
#[must_use]
pub fn lookup(ch: char) -> Option<(u8, u8)> {
    Some(match ch {
        'a'..='z' => (KEY_A + (ch as u8 - b'a'), MODIFIER_NONE),
        'A'..='Z' => (KEY_A + (ch as u8 - b'A'), MODIFIER_LEFT_SHIFT),
        '1'..='9' => (KEY_1 + (ch as u8 - b'1'), MODIFIER_NONE),
        '0' => (KEY_0, MODIFIER_NONE),
        ' ' => (KEY_SPACE, MODIFIER_NONE),
        '\n' => (KEY_ENTER, MODIFIER_NONE),
        '\t' => (KEY_TAB, MODIFIER_NONE),
        '-' => (KEY_MINUS, MODIFIER_NONE),
        '_' => (KEY_MINUS, MODIFIER_LEFT_SHIFT),
        '=' => (KEY_EQUAL, MODIFIER_NONE),
        '+' => (KEY_EQUAL, MODIFIER_LEFT_SHIFT),
        '[' => (KEY_LEFT_BRACKET, MODIFIER_NONE),
        '{' => (KEY_LEFT_BRACKET, MODIFIER_LEFT_SHIFT),
        ']' => (KEY_RIGHT_BRACKET, MODIFIER_NONE),
        '}' => (KEY_RIGHT_BRACKET, MODIFIER_LEFT_SHIFT),
        '\\' => (KEY_BACKSLASH, MODIFIER_NONE),
        '|' => (KEY_BACKSLASH, MODIFIER_LEFT_SHIFT),
        ';' => (KEY_SEMICOLON, MODIFIER_NONE),
        ':' => (KEY_SEMICOLON, MODIFIER_LEFT_SHIFT),
        '\'' => (KEY_APOSTROPHE, MODIFIER_NONE),
        '"' => (KEY_APOSTROPHE, MODIFIER_LEFT_SHIFT),
        '`' => (KEY_GRAVE, MODIFIER_NONE),
        '~' => (KEY_GRAVE, MODIFIER_LEFT_SHIFT),
        ',' => (KEY_COMMA, MODIFIER_NONE),
        '<' => (KEY_COMMA, MODIFIER_LEFT_SHIFT),
        '.' => (KEY_PERIOD, MODIFIER_NONE),
        '>' => (KEY_PERIOD, MODIFIER_LEFT_SHIFT),
        '/' => (KEY_SLASH, MODIFIER_NONE),
        '?' => (KEY_SLASH, MODIFIER_LEFT_SHIFT),
        '!' => (KEY_1, MODIFIER_LEFT_SHIFT),
        '@' => (KEY_1 + 1, MODIFIER_LEFT_SHIFT),
        '#' => (KEY_1 + 2, MODIFIER_LEFT_SHIFT),
        '$' => (KEY_1 + 3, MODIFIER_LEFT_SHIFT),
        '%' => (KEY_1 + 4, MODIFIER_LEFT_SHIFT),
        '^' => (KEY_1 + 5, MODIFIER_LEFT_SHIFT),
        '&' => (KEY_1 + 6, MODIFIER_LEFT_SHIFT),
        '*' => (KEY_1 + 7, MODIFIER_LEFT_SHIFT),
        '(' => (KEY_1 + 8, MODIFIER_LEFT_SHIFT),
        ')' => (KEY_0, MODIFIER_LEFT_SHIFT),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_contiguous_and_unshifted() {
        assert_eq!(lookup('a'), Some((0x04, MODIFIER_NONE)));
        assert_eq!(lookup('z'), Some((0x1D, MODIFIER_NONE)));
    }

    #[test]
    fn letters_uppercase_are_shifted_same_usage_as_lowercase() {
        let (usage_lower, _) = lookup('a').unwrap();
        let (usage_upper, modifiers_upper) = lookup('A').unwrap();
        assert_eq!(usage_lower, usage_upper);
        assert_eq!(modifiers_upper, MODIFIER_LEFT_SHIFT);
    }

    #[test]
    fn digits_zero_is_after_nine_not_before_one() {
        assert_eq!(lookup('1'), Some((0x1E, MODIFIER_NONE)));
        assert_eq!(lookup('9'), Some((0x26, MODIFIER_NONE)));
        assert_eq!(lookup('0'), Some((0x27, MODIFIER_NONE)));
    }

    #[test]
    fn shifted_digit_symbols_reuse_the_digit_usage_id() {
        assert_eq!(lookup('!'), Some((lookup('1').unwrap().0, MODIFIER_LEFT_SHIFT)));
        assert_eq!(lookup('@'), Some((lookup('2').unwrap().0, MODIFIER_LEFT_SHIFT)));
        assert_eq!(lookup(')'), Some((lookup('0').unwrap().0, MODIFIER_LEFT_SHIFT)));
    }

    #[test]
    fn non_ascii_and_control_chars_are_unmapped() {
        assert_eq!(lookup('é'), None);
        assert_eq!(lookup('\u{1F600}'), None); // emoji
        assert_eq!(lookup('\0'), None);
        assert_eq!(lookup('\r'), None); // only \n is mapped, not \r
    }
}
