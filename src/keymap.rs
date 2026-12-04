//! Windows scan code (set 1) -> USB HID keyboard usage (page 0x07).

/// Returns the HID usage for a scan code. `extended` is the E0 prefix flag.
pub fn usage(scan: u32, extended: bool) -> Option<u8> {
    let u = if extended {
        match scan {
            0x1C => 0x58, // keypad enter
            0x1D => 0xE4, // right ctrl
            0x35 => 0x54, // keypad /
            0x37 => 0x46, // print screen
            0x38 => 0xE6, // right alt
            0x47 => 0x4A, // home
            0x48 => 0x52, // up
            0x49 => 0x4B, // page up
            0x4B => 0x50, // left
            0x4D => 0x4F, // right
            0x4F => 0x4D, // end
            0x50 => 0x51, // down
            0x51 => 0x4E, // page down
            0x52 => 0x49, // insert
            0x53 => 0x4C, // delete
            0x5B => 0xE3, // left win
            0x5C => 0xE7, // right win
            0x5D => 0x65, // menu
            _ => return None,
        }
    } else {
        match scan {
            0x01 => 0x29, // esc
            0x02..=0x0A => 0x1E + (scan as u8 - 0x02), // 1-9
            0x0B => 0x27, // 0
            0x0C => 0x2D, // -
            0x0D => 0x2E, // =
            0x0E => 0x2A, // backspace
            0x0F => 0x2B, // tab
            0x10 => 0x14, // q
            0x11 => 0x1A, // w
            0x12 => 0x08, // e
            0x13 => 0x15, // r
            0x14 => 0x17, // t
            0x15 => 0x1C, // y
            0x16 => 0x18, // u
            0x17 => 0x0C, // i
            0x18 => 0x12, // o
            0x19 => 0x13, // p
            0x1A => 0x2F, // [
            0x1B => 0x30, // ]
            0x1C => 0x28, // enter
            0x1D => 0xE0, // left ctrl
            0x1E => 0x04, // a
            0x1F => 0x16, // s
            0x20 => 0x07, // d
            0x21 => 0x09, // f
            0x22 => 0x0A, // g
            0x23 => 0x0B, // h
            0x24 => 0x0D, // j
            0x25 => 0x0E, // k
            0x26 => 0x0F, // l
            0x27 => 0x33, // ;
            0x28 => 0x34, // '
            0x29 => 0x35, // `
            0x2A => 0xE1, // left shift
            0x2B => 0x31, // backslash
            0x2C => 0x1D, // z
            0x2D => 0x1B, // x
            0x2E => 0x06, // c
            0x2F => 0x19, // v
            0x30 => 0x05, // b
            0x31 => 0x11, // n
            0x32 => 0x10, // m
            0x33 => 0x36, // ,
            0x34 => 0x37, // .
            0x35 => 0x38, // /
            0x36 => 0xE5, // right shift
            0x37 => 0x55, // keypad *
            0x38 => 0xE2, // left alt
            0x39 => 0x2C, // space
            0x3A => 0x39, // caps lock
            0x3B..=0x44 => 0x3A + (scan as u8 - 0x3B), // F1-F10
            0x45 => 0x53, // num lock
            0x46 => 0x47, // scroll lock
            0x47 => 0x5F, // keypad 7
            0x48 => 0x60, // keypad 8
            0x49 => 0x61, // keypad 9
            0x4A => 0x56, // keypad -
            0x4B => 0x5C, // keypad 4
            0x4C => 0x5D, // keypad 5
            0x4D => 0x5E, // keypad 6
            0x4E => 0x57, // keypad +
            0x4F => 0x59, // keypad 1
            0x50 => 0x5A, // keypad 2
            0x51 => 0x5B, // keypad 3
            0x52 => 0x62, // keypad 0
            0x53 => 0x63, // keypad .
            0x56 => 0x64, // ISO backslash
            0x57 => 0x44, // F11
            0x58 => 0x45, // F12
            _ => return None,
        }
    };
    Some(u)
}

/// Modifier bit for a usage in 0xE0..=0xE7, else None.
pub fn modifier_bit(usage: u8) -> Option<u8> {
    (0xE0..=0xE7).contains(&usage).then(|| 1 << (usage - 0xE0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_arrows() {
        assert_eq!(usage(0x1E, false), Some(0x04)); // a
        assert_eq!(usage(0x2C, false), Some(0x1D)); // z
        assert_eq!(usage(0x02, false), Some(0x1E)); // 1
        assert_eq!(usage(0x0B, false), Some(0x27)); // 0
        assert_eq!(usage(0x3B, false), Some(0x3A)); // F1
        assert_eq!(usage(0x48, true), Some(0x52)); // up
        assert_eq!(usage(0x5B, true), Some(0xE3)); // left win
    }

    #[test]
    fn modifiers() {
        assert_eq!(modifier_bit(0xE0), Some(0x01));
        assert_eq!(modifier_bit(0xE7), Some(0x80));
        assert_eq!(modifier_bit(0x04), None);
    }
}
