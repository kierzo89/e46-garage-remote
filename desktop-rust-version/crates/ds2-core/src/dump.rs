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
        if data.len() < n as usize {
            bail!("read at 0x{at:06X} returned {} of {n} bytes", data.len());
        }
        out.extend_from_slice(&data[..n as usize]);
        at += n;
        progress(at - start);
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
    if let Some(v) = at(base, 8) {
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
