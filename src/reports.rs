//! HID report descriptor and report encoders (keyboard ID 1, mouse ID 2).

pub const KEYBOARD_ID: u8 = 1;
pub const MOUSE_ID: u8 = 2;

#[rustfmt::skip]
pub const REPORT_MAP: &[u8] = &[
    // ---- Keyboard (Report ID 1) ----
    0x05, 0x01,       // Usage Page (Generic Desktop)
    0x09, 0x06,       // Usage (Keyboard)
    0xA1, 0x01,       // Collection (Application)
    0x85, KEYBOARD_ID,//   Report ID
    0x05, 0x07,       //   Usage Page (Keyboard)
    0x19, 0xE0,       //   Usage Min (Left Ctrl)
    0x29, 0xE7,       //   Usage Max (Right GUI)
    0x15, 0x00,       //   Logical Min 0
    0x25, 0x01,       //   Logical Max 1
    0x75, 0x01,       //   Report Size 1
    0x95, 0x08,       //   Report Count 8
    0x81, 0x02,       //   Input (Data,Var,Abs) modifiers
    0x95, 0x01,       //   Report Count 1
    0x75, 0x08,       //   Report Size 8
    0x81, 0x01,       //   Input (Const) reserved
    0x95, 0x05,       //   Report Count 5
    0x75, 0x01,       //   Report Size 1
    0x05, 0x08,       //   Usage Page (LEDs)
    0x19, 0x01,       //   Usage Min (Num Lock)
    0x29, 0x05,       //   Usage Max (Kana)
    0x91, 0x02,       //   Output (Data,Var,Abs) LEDs
    0x95, 0x01,       //   Report Count 1
    0x75, 0x03,       //   Report Size 3
    0x91, 0x01,       //   Output (Const) padding
    0x95, 0x06,       //   Report Count 6
    0x75, 0x08,       //   Report Size 8
    0x15, 0x00,       //   Logical Min 0
    0x25, 0xFF,       //   Logical Max 255
    0x05, 0x07,       //   Usage Page (Keyboard)
    0x19, 0x00,       //   Usage Min 0
    0x29, 0xFF,       //   Usage Max 255
    0x81, 0x00,       //   Input (Data,Array) keys
    0xC0,             // End Collection
    // ---- Mouse (Report ID 2) ----
    0x05, 0x01,       // Usage Page (Generic Desktop)
    0x09, 0x02,       // Usage (Mouse)
    0xA1, 0x01,       // Collection (Application)
    0x85, MOUSE_ID,   //   Report ID
    0x09, 0x01,       //   Usage (Pointer)
    0xA1, 0x00,       //   Collection (Physical)
    0x05, 0x09,       //     Usage Page (Buttons)
    0x19, 0x01,       //     Usage Min 1
    0x29, 0x05,       //     Usage Max 5
    0x15, 0x00,       //     Logical Min 0
    0x25, 0x01,       //     Logical Max 1
    0x95, 0x05,       //     Report Count 5
    0x75, 0x01,       //     Report Size 1
    0x81, 0x02,       //     Input (Data,Var,Abs) buttons
    0x95, 0x01,       //     Report Count 1
    0x75, 0x03,       //     Report Size 3
    0x81, 0x01,       //     Input (Const) padding
    0x05, 0x01,       //     Usage Page (Generic Desktop)
    0x09, 0x30,       //     Usage (X)
    0x09, 0x31,       //     Usage (Y)
    0x16, 0x01, 0x80, //     Logical Min -32767
    0x26, 0xFF, 0x7F, //     Logical Max 32767
    0x75, 0x10,       //     Report Size 16
    0x95, 0x02,       //     Report Count 2
    0x81, 0x06,       //     Input (Data,Var,Rel)
    0x09, 0x38,       //     Usage (Wheel)
    0x15, 0x81,       //     Logical Min -127
    0x25, 0x7F,       //     Logical Max 127
    0x75, 0x08,       //     Report Size 8
    0x95, 0x01,       //     Report Count 1
    0x81, 0x06,       //     Input (Data,Var,Rel)
    0x05, 0x0C,       //     Usage Page (Consumer)
    0x0A, 0x38, 0x02, //     Usage (AC Pan)
    0x95, 0x01,       //     Report Count 1
    0x81, 0x06,       //     Input (Data,Var,Rel)
    0xC0,             //   End Collection
    0xC0,             // End Collection
];

pub const KEYBOARD_REPORT_LEN: usize = 8;
pub const MOUSE_REPORT_LEN: usize = 7;

/// `[modifiers, 0, k1..k6]`. More than 6 keys => rollover error (0x01 x6).
pub fn keyboard(mods: u8, keys: &[u8]) -> [u8; KEYBOARD_REPORT_LEN] {
    let mut r = [0u8; KEYBOARD_REPORT_LEN];
    r[0] = mods;
    if keys.len() > 6 {
        r[2..].fill(0x01);
    } else {
        r[2..2 + keys.len()].copy_from_slice(keys);
    }
    r
}

/// `[buttons, x_lo, x_hi, y_lo, y_hi, wheel, pan]`.
pub fn mouse(buttons: u8, dx: i32, dy: i32, wheel: i32, pan: i32) -> [u8; MOUSE_REPORT_LEN] {
    let dx = dx.clamp(-32767, 32767) as i16;
    let dy = dy.clamp(-32767, 32767) as i16;
    let w = wheel.clamp(-127, 127) as i8;
    let p = pan.clamp(-127, 127) as i8;
    let (x, y) = (dx.to_le_bytes(), dy.to_le_bytes());
    [buttons & 0x1F, x[0], x[1], y[0], y[1], w as u8, p as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_map_collections_balance() {
        // Walk items; count Collection (0xA1) and End Collection (0xC0).
        let (mut i, mut depth) = (0usize, 0i32);
        while i < REPORT_MAP.len() {
            let b = REPORT_MAP[i];
            let size = match b & 0x03 {
                3 => 4,
                n => n as usize,
            };
            match b & 0xFC {
                0xA0 => depth += 1,
                0xC0 => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0);
            i += 1 + size;
        }
        assert_eq!(i, REPORT_MAP.len(), "descriptor ends on an item boundary");
        assert_eq!(depth, 0);
    }

    #[test]
    fn keyboard_encoding() {
        assert_eq!(keyboard(0x02, &[0x04]), [2, 0, 4, 0, 0, 0, 0, 0]);
        assert_eq!(keyboard(0, &[4, 5, 6, 7, 8, 9, 10])[2..], [1; 6]);
    }

    #[test]
    fn mouse_encoding_clamps() {
        assert_eq!(mouse(1, 1, -1, 0, 0), [1, 1, 0, 0xFF, 0xFF, 0, 0]);
        let r = mouse(0xFF, 100_000, -100_000, 500, -500);
        assert_eq!(r[0], 0x1F);
        assert_eq!(i16::from_le_bytes([r[1], r[2]]), 32767);
        assert_eq!(i16::from_le_bytes([r[3], r[4]]), -32767);
        assert_eq!(r[5] as i8, 127);
        assert_eq!(r[6] as i8, -127);
    }
}
