//! GS20 calibration checksum and version string.
//!
//! From BMWeb / BMWeb-Flasher (GPL-3.0), which recovered it from a car and
//! validated it on eight calibrations of software 7552700 and 7544721:
//! CRC-16/ARC (reflected, polynomial 0xA001, initial value 0) over
//! calibration offsets [0x2A, 0xFFC8), stored byte-swapped (the running
//! value's low byte first) at offsets 0x0D-0x0E. The calibration names its
//! version, e.g. "G2210_0090C0ER10", in the block after the checksummed range.

/// Size of a GS20 calibration image.
pub const CAL_LEN: usize = 0x10000;
/// Offset of the stored checksum (two bytes).
pub const STORED_AT: usize = 0x0D;
const RANGE: std::ops::Range<usize> = 0x2A..0xFFC8;

/// CRC-16/ARC: reflected, polynomial 0xA001, initial value 0, no final XOR.
pub fn crc16_arc(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// The checksum that belongs in the image, as stored (bytes 0x0D, 0x0E).
pub fn compute(cal: &[u8]) -> Option<[u8; 2]> {
    let crc = crc16_arc(cal.get(RANGE)?);
    Some(crc.to_le_bytes())
}

/// The checksum the image carries.
pub fn stored(cal: &[u8]) -> Option<[u8; 2]> {
    Some([*cal.get(STORED_AT)?, *cal.get(STORED_AT + 1)?])
}

/// The calibration's version string, if it has a readable one.
pub fn version(cal: &[u8]) -> Option<String> {
    let tail = cal.get(RANGE.end..)?;
    let text: String = tail
        .iter()
        .skip_while(|b| !(0x20..0x7F).contains(*b))
        .take_while(|b| (0x20..0x7F).contains(*b))
        .map(|&b| b as char)
        .collect();
    let text = text.trim();
    (text.len() >= 8).then(|| text.chars().take(16).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_arc_check_value() {
        // The standard CRC catalogue check value for CRC-16/ARC.
        assert_eq!(crc16_arc(b"123456789"), 0xBB3D);
    }

    #[test]
    fn stored_byte_order() {
        let mut cal = vec![0u8; CAL_LEN];
        cal[0x2A] = 0x31;
        let want = crc16_arc(&cal[0x2A..0xFFC8]);
        let c = compute(&cal).unwrap();
        // High byte of the stored value is the running CRC's low byte.
        assert_eq!(c, [(want & 0xFF) as u8, (want >> 8) as u8]);
        cal[STORED_AT..STORED_AT + 2].copy_from_slice(&c);
        assert_eq!(stored(&cal), compute(&cal));
        // The stored bytes sit outside the checksummed range.
        cal[0x2A] ^= 1;
        assert_ne!(stored(&cal), compute(&cal));
    }

    #[test]
    fn version_string() {
        let mut cal = vec![0xFFu8; CAL_LEN];
        cal[0xFFD0..0xFFE0].copy_from_slice(b"G2210_0090C0ER10");
        assert_eq!(version(&cal).as_deref(), Some("G2210_0090C0ER10"));
        assert_eq!(version(&vec![0xFFu8; CAL_LEN]), None);
        assert_eq!(version(&[0u8; 4]), None);
    }
}
