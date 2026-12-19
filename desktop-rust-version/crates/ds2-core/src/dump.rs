//! Reading flash with the stock DS2 memory read, and sanity checks on images.

use crate::ecu::{Family, Profile};
use crate::frame::hex;
use crate::gs20;
use crate::link::{Link, Port};
use anyhow::{bail, ensure, Context, Result};

/// The page size the zero-page check works in.
const CHECK_PAGE: usize = 0x1000;

/// Reads `len` bytes starting at `start` in the module's address space.
/// `progress` is called with the number of bytes done so far. Ranges the
/// profile marks as masked are not requested; they come back as 0xFF.
pub fn read_flash<P: Port>(
    link: &mut Link<P>,
    profile: &Profile,
    start: u32,
    len: u32,
    progress: impl FnMut(u32),
) -> Result<Vec<u8>> {
    read_flash_cancellable(link, profile, start, len, progress, &|| false)
}

/// As `read_flash`, stopping between telegrams when `cancelled` says so.
/// A read can always be stopped safely: nothing in the module changes.
pub fn read_flash_cancellable<P: Port>(
    link: &mut Link<P>,
    profile: &Profile,
    start: u32,
    len: u32,
    mut progress: impl FnMut(u32),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    ensure!(len > 0, "nothing to read: length is 0");
    ensure!(
        profile.contains(start, len),
        "0x{start:06X}+0x{len:X} is outside the {} flash (0x{:06X}-0x{:06X})",
        profile.label,
        profile.base,
        profile.base as u64 + profile.flash_len as u64 - 1
    );
    if profile.family == Family::Gs8604 {
        ensure!(
            profile
                .regions
                .iter()
                .any(|r| r.start == start && r.len == len)
                && link.baud() == 9600,
            "GS8.60.4 requires cal or full at 9600 baud"
        );
        ensure!(!cancelled(), "read cancelled");
        let reply = link.request(profile.address, &[0])?;
        let id = crate::ecu::parse_ident(reply.data());
        ensure!(
            profile.known_parts.contains(&id.bmw_nr.as_str())
                && profile.hw_nr == Some(id.hw_nr.as_str()),
            "Expected GS8.60.4 7522980 / 2H, got {} / {}",
            id.bmw_nr,
            id.hw_nr
        );
        let label = link.request(profile.address, &profile.read_payload(0x7ffce, 16))?;
        ensure!(
            label.data().len() == 16 && label.data().starts_with(GS_LABEL),
            "Unsupported GS8.60.4 calibration label (expected B223K_0520C0)"
        );
        if start == 0 {
            ensure!(!cancelled(), "read cancelled");
            let program = link.request(profile.address, &profile.read_payload(0x6ff7c, 16))?;
            ensure!(
                program.data().len() == 16 && program.data().starts_with(GS_LABEL),
                "Unsupported GS8.60.4 program label (expected B223K_0520C0)"
            );
        }
    }
    let end = start + len;

    let mut out = Vec::with_capacity(len as usize);
    let mut at = start;
    while at < end {
        if cancelled() {
            bail!("read cancelled at 0x{at:06X}; nothing was saved");
        }
        if let Some((m_start, m_len, _)) = profile.masked_at(at) {
            let stop = (m_start + m_len).min(end);
            out.resize(out.len() + (stop - at) as usize, 0xFF);
            at = stop;
            progress(at - start);
            continue;
        }
        let page_left = profile.page - (at % profile.page);
        let mut n = profile.chunk.min(end - at).min(page_left);
        // Stop short of the next masked range.
        if let Some((m_start, _, _)) = profile
            .masked
            .iter()
            .copied()
            .find(|(s, _, _)| *s > at && *s < at + n)
        {
            n = m_start - at;
        }
        let payload = profile.read_payload(at, n);
        let reply = link
            .request(profile.address, &payload)
            .with_context(|| format!("reading 0x{n:02X} bytes at 0x{at:06X}"))?;
        let data = reply.data();
        if profile.family == Family::Gs8604 {
            ensure!(
                data.len() == n as usize,
                "Unexpected GS8.60.4 response size at 0x{at:06X}"
            );
        }
        if data.len() < n as usize {
            bail!("read at 0x{at:06X} returned {} of {n} bytes", data.len());
        }
        out.extend_from_slice(&data[..n as usize]);
        at += n;
        progress(at - start);
    }
    // Stop before a long second pass if the first full image is invalid.
    if profile.family == Family::Gs8604 && start == 0 {
        if let Some(f) = check_image(profile, start, &out)
            .into_iter()
            .find(|f| f.level == Level::Fail)
        {
            bail!("{}; nothing saved", f.what);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Pass,
    Info,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub level: Level,
    pub what: String,
}

fn finding(level: Level, what: impl Into<String>) -> Finding {
    Finding {
        level,
        what: what.into(),
    }
}

/// Checks on an image that starts at `start` in the module's address space.
/// The structural ones catch a wrong address mapping, a dead link or a blank
/// part without proving the image correct; the GS20 calibration checksum is
/// a real integrity check.
pub fn check_image(profile: &Profile, start: u32, image: &[u8]) -> Vec<Finding> {
    let mut out = Vec::new();
    let end = start as u64 + image.len() as u64;
    let at = |addr: u32, n: usize| -> Option<&[u8]> {
        if addr as u64 >= start as u64 && addr as u64 + n as u64 <= end {
            let i = (addr - start) as usize;
            Some(&image[i..i + n])
        } else {
            None
        }
    };

    let Some(&first) = image.first() else {
        out.push(finding(Level::Fail, "image is empty"));
        return out;
    };
    if image.iter().all(|&b| b == first) {
        out.push(finding(
            Level::Fail,
            format!("every byte is 0x{first:02X} (blank or not really read)"),
        ));
    }

    // A C167 vector table is a JMPS (0xFA) every four bytes.
    let base = profile.base;
    if let Some(v) = at(base, 8).filter(|_| profile.family != Family::Gs8604) {
        if v[0] == 0xFA && v[4] == 0xFA {
            out.push(finding(
                Level::Pass,
                format!("C167 vector table (JMPS) at 0x{base:06X}"),
            ));
        } else {
            out.push(finding(
                Level::Fail,
                format!(
                    "no C167 vector table at 0x{base:06X} (expected FA at +0 and +4, got {:02X} and {:02X})",
                    v[0], v[4]
                ),
            ));
        }
    }

    for (addr, mark, what) in profile.marks {
        if let Some(got) = at(*addr, mark.len()) {
            if got == mark {
                out.push(finding(Level::Pass, format!("{what} at 0x{addr:06X}")));
            } else {
                out.push(finding(
                    Level::Warn,
                    format!(
                        "{what} at 0x{addr:06X} is {} (stock images carry {})",
                        hex(got),
                        hex(mark)
                    ),
                ));
            }
        }
    }

    for (m_start, m_len, why) in profile.masked {
        if let Some(m) = at(*m_start, *m_len as usize) {
            let end = m_start + m_len - 1;
            if m.iter().all(|&b| b == 0xFF) {
                out.push(finding(
                    Level::Info,
                    format!("0x{m_start:06X}-0x{end:06X} filled with FF ({why})"),
                ));
            } else {
                out.push(finding(
                    Level::Info,
                    format!("0x{m_start:06X}-0x{end:06X} holds data, not the FF mask ({why}); from another tool?"),
                ));
            }
        }
    }

    if profile.family == Family::Ms43 {
        let r = crate::ms43::SUM_REF_AT;
        let sum_ref = at(r, crate::ms43::SUM_REF_LEN);
        let cal = at(crate::ms43::CAL_START, crate::ms43::CAL_LEN);
        if let (Some(sum_ref), Some(cal)) = (sum_ref, cal) {
            out.push(match crate::ms43::cal_valid(cal, sum_ref) {
                Some(true) => finding(Level::Pass, "calibration word sum and CRC match the data"),
                Some(false) => finding(
                    Level::Fail,
                    "calibration word sum or CRC does not match the data",
                ),
                None => finding(Level::Warn, "calibration checksum layout not recognised"),
            });
        }
    }

    if profile.family == Family::Gs8604 {
        let cal = match (start, image.len()) {
            (0x70000, 0x10000) => image,
            (0, 0x80000) => {
                if !image[0x6ff7c..].starts_with(GS_LABEL) {
                    out.push(finding(Level::Fail, "GS8.60.4 program label mismatch"));
                }
                for (name, begin, end, stored) in [
                    ("loader", 0, 0x4400, 0x5ffe),
                    ("program", 0x8000, 0x6ff7c, 0x6fffe),
                ] {
                    let expected = u16::from_be_bytes([image[stored], image[stored + 1]]);
                    let region = &image[begin..end];
                    if region.iter().all(|b| *b == region[0]) || xmodem(region) != expected {
                        out.push(finding(
                            Level::Fail,
                            format!("GS8.60.4 {name} blank or CRC mismatch"),
                        ));
                    } else {
                        out.push(finding(
                            Level::Pass,
                            format!("GS8.60.4 {name} CRC matches ({expected:04X})"),
                        ));
                    }
                }
                &image[0x70000..]
            }
            _ => {
                out.push(finding(
                    Level::Fail,
                    "GS8.60.4 invalid image size or start address",
                ));
                return out;
            }
        };
        if cal[0xffce..].starts_with(GS_LABEL)
            && xmodem(&cal[..0xffce]) == u16::from_be_bytes([cal[0xfffe], cal[0xffff]])
        {
            out.push(finding(
                Level::Pass,
                format!(
                    "GS8.60.4 {} calibration CRC matches",
                    String::from_utf8_lossy(&cal[0xffce..0xffde])
                ),
            ));
        } else {
            out.push(finding(
                Level::Fail,
                "GS8.60.4 calibration label or CRC mismatch",
            ));
        }
    }
    if profile.family == Family::Gs20 {
        if let Some(cal) = profile
            .region("cal")
            .and_then(|r| at(r.start, r.len as usize))
        {
            check_gs20_cal(cal, &mut out);
        }
    }

    // Unused flash is 0xFF; a whole 4 KB page of 0x00 often means a failed read.
    let zero_pages = image
        .chunks(CHECK_PAGE)
        .filter(|p| p.len() == CHECK_PAGE && p.iter().all(|&b| b == 0))
        .count();
    if zero_pages > 0 {
        out.push(finding(
            Level::Warn,
            format!("{zero_pages} whole 4 KB page(s) are all 0x00"),
        ));
    }

    out
}

fn check_gs20_cal(cal: &[u8], out: &mut Vec<Finding>) {
    match (gs20::stored(cal), gs20::compute(cal)) {
        (Some(s), Some(c)) if s == c => out.push(finding(
            Level::Pass,
            format!("calibration checksum {} matches the data", hex(&s)),
        )),
        (Some(s), Some(c)) => out.push(finding(
            Level::Fail,
            format!(
                "calibration checksum is {} but the data gives {} (bad read, or not a 7552700/7544721-family calibration)",
                hex(&s),
                hex(&c)
            ),
        )),
        _ => out.push(finding(Level::Fail, "calibration too short to check")),
    }
    match gs20::version(cal) {
        Some(v) => out.push(finding(Level::Info, format!("calibration version {v}"))),
        None => out.push(finding(Level::Warn, "no calibration version string found")),
    }
}

// 20C0 layout: therudywolf/gs860-5hp19 docs/en/11-gs8604-20c0.md §1.
// CRC excludes the label and trailer, which the second read still compares.
const GS_LABEL: &[u8] = b"B223K_0520C0";
fn xmodem(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[test]
fn gs8604_checks() {
    assert_eq!(xmodem(b"123456789"), 0x31c3);
    let mut cal = vec![0x42; 65536];
    cal[0xffce..0xffde].copy_from_slice(b"B223K_0520C03S23");
    let crc = xmodem(&cal[..0xffce]);
    cal[0xfffe..].copy_from_slice(&crc.to_be_bytes());
    let valid = |b: &[u8]| {
        !check_image(crate::ecu::profile(Family::Gs8604), 0x70000, b)
            .iter()
            .any(|x| x.level == Level::Fail)
    };
    assert!(valid(&cal));
    assert!(!valid(&cal[..65535]));
    cal[0xffce] ^= 1;
    assert!(!valid(&cal));
    cal[0xffce] ^= 1;
    cal[123] ^= 1;
    assert!(!valid(&cal));
}
