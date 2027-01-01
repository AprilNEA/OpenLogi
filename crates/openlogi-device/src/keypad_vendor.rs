//! The MX Creative Keypad's vendor channel rides the keypad's HID++ node but
//! is not HID++: the device sends input report `0x13` and accepts output
//! report `0x14`, and bytes 1–2 of both name the channel (`ff 02`). Byte 3
//! selects the function — `00` for grid-key frames, `2b` for an image write
//! and its acknowledgement — and the function's payload follows.
//! Hardware-verified 2026-10 with `openlogi-hid`'s `mx_keypad_grid_probe` and
//! `mx_keypad_lcd_probe`.

const INPUT_REPORT_ID: u8 = 0x13;
const OUTPUT_REPORT_ID: u8 = 0x14;
const CHANNEL: [u8; 2] = [0xff, 0x02];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum VendorFunction {
    /// Grid-key frames: which keys are held now.
    GridKeys = 0x00,
    Image = 0x2b,
}

pub(crate) fn input_payload(report: &[u8], function: VendorFunction) -> Option<&[u8]> {
    match report {
        [INPUT_REPORT_ID, c0, c1, byte, payload @ ..]
            if [*c0, *c1] == CHANNEL && *byte == function as u8 =>
        {
            Some(payload)
        }
        _ => None,
    }
}

pub(crate) const fn output_header(function: VendorFunction) -> [u8; 4] {
    [OUTPUT_REPORT_ID, CHANNEL[0], CHANNEL[1], function as u8]
}

#[cfg(test)]
mod tests;
