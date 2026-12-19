//! MS43 calibration checksums.
//!
//! From BMWeb's ms43-checksum (GPL-3.0). The calibration (64 KB at chip
//! 0x70000) carries two values:
//!
//! - a 32-bit sum of little-endian 16-bit words, stored at cal+0x2FFC. Its
//!   seed and two address ranges (end exclusive) are defined by 40 bytes of
//!   the *program* at chip 0x6FDB8: seed = u32 at +0, ranges at +22.
//! - a CRC-16 (reflected, polynomial 0xA001) stored at cal+0x3FE0, with its
//!   range count at +0x3FE2 and up to eight inclusive ranges after it, seeded
//!   by the u16 at cal+0x0C. It is computed after the sum is in place.
//!
//! Ranges are CPU addresses; 0x090000-0x0EFFFF is the program window onto
//! chip 0x10000-0x6FFFF. Everything is little-endian.
//!
//! These have not been checked against a car by this tool's author. A
//! write therefore requires the calibration currently in the car to pass
//! them first: if it doesn't, the layout differs and nothing is written.

pub const CAL_START: u32 = 0x70000;
pub const CAL_LEN: usize = 0x10000;
/// Where the program keeps the calibration word-sum definition (chip offset).
pub const SUM_REF_AT: u32 = 0x6FDB8;
pub const SUM_REF_LEN: usize = 40;

const SUM_AT: usize = 0x2FFC;
const CRC_AT: usize = 0x3FE0;
const CRC_SEED_AT: usize = 0x000C;

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A CPU address as an index into an image that starts at chip `base`.
fn index(addr: u32, base: u32, len: usize) -> Option<usize> {
    let chip = if (0x90000..0xF0000).contains(&addr) {
        addr - 0x80000
    } else {
        addr
    };
    let i = chip.checked_sub(base)? as usize;
    (i < len).then_some(i)
}

fn crc_step(mut crc: u16, b: u8) -> u16 {
    crc ^= b as u16;
    for _ in 0..8 {
        crc = if crc & 1 != 0 {
            (crc >> 1) ^ 0xA001
        } else {
            crc >> 1
        };
    }
    crc
}

/// CRC-16 over the inclusive range list stored at `store`.
fn crc_over_ranges(img: &[u8], base: u32, store: usize, seed: u16) -> Option<u16> {
    let n = u16le(img, store + 2)? as usize;
    if !(1..=8).contains(&n) {
        return None;
    }
    let mut crc = seed;
    for i in 0..n {
        let a = index(u32le(img, store + 4 + 8 * i)?, base, img.len())?;
        let z = index(u32le(img, store + 8 + 8 * i)?, base, img.len())?;
        // A range may not cover the stored CRC itself.
        if z < a || (a <= store + 1 && z >= store) {
            return None;
        }
        crc = img[a..=z].iter().fold(crc, |c, &b| crc_step(c, b));
    }
    Some(crc)
}

/// 32-bit word sum over the two ranges defined at `defs[at..]`.
fn sum_over_ranges(
    img: &[u8],
    base: u32,
    store: usize,
    seed: u32,
    defs: &[u8],
    at: usize,
) -> Option<u32> {
    let mut sum = seed;
    for k in [0, 8] {
        let sa = u32le(defs, at + k)?;
        let ea = u32le(defs, at + k + 4)?;
        if sa % 2 != 0 || ea % 2 != 0 || ea < sa {
            return None;
        }
        if sa == ea {
            continue;
        }
        let a = index(sa, base, img.len())?;
        let z = index(ea - 2, base, img.len())?;
        // A range may not cover the stored sum itself.
        if z < a || (a < store + 4 && z + 2 > store) {
            return None;
        }
        for j in (a..=z).step_by(2) {
            sum = sum.wrapping_add(u16le(img, j)? as u32);
        }
    }
    Some(sum)
}

/// The word sum and CRC a calibration should carry, or None if its layout
/// (or the program's sum definition) is not one this code recognises.
pub fn cal_wanted(cal: &[u8], sum_ref: &[u8]) -> Option<(u32, u16)> {
    if cal.len() != CAL_LEN || sum_ref.len() < SUM_REF_LEN {
        return None;
    }
    let sum = sum_over_ranges(cal, CAL_START, SUM_AT, u32le(sum_ref, 0)?, sum_ref, 22)?;
    let mut img = cal.to_vec();
    img[SUM_AT..SUM_AT + 4].copy_from_slice(&sum.to_le_bytes());
    let crc = crc_over_ranges(&img, CAL_START, CRC_AT, u16le(&img, CRC_SEED_AT)?)?;
    Some((sum, crc))
}

/// Some(true) when both stored values match, None if the layout is unknown.
pub fn cal_valid(cal: &[u8], sum_ref: &[u8]) -> Option<bool> {
    let (sum, crc) = cal_wanted(cal, sum_ref)?;
    Some(u32le(cal, SUM_AT)? == sum && u16le(cal, CRC_AT)? == crc)
}

/// A copy with both values set.
pub fn fix_cal(cal: &[u8], sum_ref: &[u8]) -> Option<Vec<u8>> {
    let (sum, crc) = cal_wanted(cal, sum_ref)?;
    let mut out = cal.to_vec();
    out[SUM_AT..SUM_AT + 4].copy_from_slice(&sum.to_le_bytes());
    out[CRC_AT..CRC_AT + 2].copy_from_slice(&crc.to_le_bytes());
    Some(out)
}

/// Builds a calibration and program sum definition with a valid layout,
/// for the simulator and tests. Not a real MS43 calibration.
pub fn synthetic_cal(fill: impl Fn(usize) -> u8) -> (Vec<u8>, [u8; SUM_REF_LEN]) {
    let mut cal: Vec<u8> = (0..CAL_LEN).map(fill).collect();
    let mut sum_ref = [0u8; SUM_REF_LEN];
    sum_ref[0..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    // Word sum: cal 0x70000..0x72FFC and 0x73000..0x73FE0 (end exclusive),
    // clear of both stored values.
    for (i, v) in [0x70000u32, 0x72FFC, 0x73000, 0x73FE0].iter().enumerate() {
        sum_ref[22 + 4 * i..26 + 4 * i].copy_from_slice(&v.to_le_bytes());
    }
    // CRC: two inclusive ranges around its own store and range list.
    cal[CRC_SEED_AT..CRC_SEED_AT + 2].copy_from_slice(&0xBEEFu16.to_le_bytes());
    cal[CRC_AT + 2..CRC_AT + 4].copy_from_slice(&2u16.to_le_bytes());
    for (i, v) in [0x70000u32, 0x73FDF, 0x74000, 0x7FFDF].iter().enumerate() {
        let at = CRC_AT + 4 + 4 * i;
        cal[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let cal = fix_cal(&cal, &sum_ref).expect("synthetic layout is valid");
    (cal, sum_ref)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_step_is_crc16_arc() {
        let crc = b"123456789".iter().fold(0u16, |c, &b| crc_step(c, b));
        assert_eq!(crc, 0xBB3D);
    }

    #[test]
    fn synthetic_cal_validates_and_detects_changes() {
        let (cal, r) = synthetic_cal(|i| (i * 7 % 251) as u8);
        assert_eq!(cal_valid(&cal, &r), Some(true));

        // A change inside the summed range breaks it; fixing restores it.
        let mut edited = cal.clone();
        edited[0x100] ^= 0x55;
        assert_eq!(cal_valid(&edited, &r), Some(false));
        let fixed = fix_cal(&edited, &r).unwrap();
        assert_eq!(cal_valid(&fixed, &r), Some(true));
        assert_eq!(fixed[0x100], edited[0x100]);

        // A change covered only by the CRC is caught too.
        let mut edited = cal.clone();
        edited[0x8000] ^= 0x01;
        assert_eq!(cal_valid(&edited, &r), Some(false));
    }

    #[test]
    fn unrecognised_layouts_are_refused() {
        let (cal, r) = synthetic_cal(|i| i as u8);
        let mut bad = cal.clone();
        bad[CRC_AT + 2] = 0; // zero CRC ranges
        assert_eq!(cal_valid(&bad, &r), None);

        let mut bad_ref = r;
        bad_ref[22] = 1; // odd start address
        assert_eq!(cal_valid(&cal, &bad_ref), None);

        assert_eq!(cal_valid(&cal[..100], &r), None);
    }

    #[test]
    fn program_window_addresses_map_to_chip() {
        assert_eq!(index(0x090000, 0, 0x80000), Some(0x10000));
        assert_eq!(index(0x070010, CAL_START, CAL_LEN), Some(0x10));
        assert_eq!(index(0x06FFFF, CAL_START, CAL_LEN), None);
    }
}
