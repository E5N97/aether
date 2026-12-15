//! A minimal EDID 1.4 base block naming the virtual monitor after the connected device, so
//! Windows lists "iPad Pro M4" or "iPhone 17 PM" rather than the driver's built-in name. The
//! serial is derived from the name, so Windows keeps separate settings (scale, arrangement)
//! for each device.
//!
//! Modes do not come from here: the driver advertises the list we set with `SETMODES`.

/// EDID's monitor-name descriptor holds 13 characters. Shorten marketing names to fit:
/// "iPad Pro 13-inch (M4)" → "iPad Pro M4", "iPhone 17 Pro Max" → "iPhone 17 PM".
pub fn short_name(name: &str) -> String {
    let mut s = name.to_string();
    // Drop screen sizes such as "13-inch " / "12.9-inch ".
    let words: Vec<&str> = s.split_whitespace().filter(|w| !w.ends_with("-inch")).collect();
    s = words.join(" ").replace(['(', ')'], "");
    for (long, short) in [(" Pro Max", " PM"), (" Plus", "+"), ("iPadOS ", "")] {
        if s.chars().count() > 13 {
            s = s.replace(long, short);
        }
    }
    if s.chars().count() > 13 {
        s = s.replace(' ', "");
    }
    s.chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).take(13).collect()
}

/// FNV-1a: a stable 32-bit serial per device name.
pub fn serial(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// 128-byte EDID 1.4 block. `width_cm`/`height_cm` give Windows the physical size it uses to
/// recommend a scale factor.
pub fn build(name: &str, width_cm: u8, height_cm: u8) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    e[8..10].copy_from_slice(&[0x04, 0xB4]); // manufacturer "AET"
    e[10..12].copy_from_slice(&[0x01, 0x00]); // product code
    e[12..16].copy_from_slice(&serial(name).to_le_bytes());
    e[16] = 1; // week
    e[17] = (2026 - 1990) as u8;
    e[18] = 1; // EDID 1.4
    e[19] = 4;
    e[20] = 0xA5; // digital, 8 bits per colour, DisplayPort
    e[21] = width_cm;
    e[22] = height_cm;
    e[23] = 120; // gamma 2.2
    e[24] = 0x06; // RGB 4:4:4, sRGB default, preferred timing in DTD 1
    // sRGB primaries and D65 white.
    e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    for i in 0..8 {
        e[38 + i * 2] = 0x01; // unused standard timings
        e[39 + i * 2] = 0x01;
    }
    // Descriptor 1: preferred detailed timing, 1920×1080 @ 60 (CEA-861 VIC 16).
    e[54..72].copy_from_slice(&[
        0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1E,
    ]);
    // Descriptor 2: monitor name.
    e[72..77].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
    text(&mut e[77..90], &short_name(name));
    // Descriptor 3: range limits 24–240 Hz vertical, 30–255 kHz horizontal, 2550 MHz.
    e[90..108].copy_from_slice(&[0, 0, 0, 0xFD, 0, 24, 240, 30, 255, 255, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20]);
    // Descriptor 4: dummy.
    e[108..113].copy_from_slice(&[0, 0, 0, 0x10, 0]);
    e[126] = 0; // no extension blocks
    let sum = e[..127].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    e[127] = 0u8.wrapping_sub(sum);
    e
}

/// Descriptor text: up to 13 bytes, terminated by a line feed, padded with spaces.
fn text(dst: &mut [u8], s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(13);
    dst[..n].copy_from_slice(&b[..n]);
    if n < 13 {
        dst[n] = 0x0A;
        for d in &mut dst[n + 1..] {
            *d = 0x20;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit() {
        assert_eq!(short_name("iPad Pro 13-inch (M4)"), "iPad Pro M4");
        assert_eq!(short_name("iPhone 17 Pro Max"), "iPhone 17 PM");
        assert_eq!(short_name("iPad Air 11-inch (M3)"), "iPad Air M3");
        assert!(short_name("Some Extremely Long Device Name").len() <= 13);
    }

    #[test]
    fn checksum_and_name() {
        let e = build("iPad Pro 13-inch (M4)", 27, 20);
        assert_eq!(e.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);
        assert_eq!(&e[77..89], b"iPad Pro M4\n");
    }
}
