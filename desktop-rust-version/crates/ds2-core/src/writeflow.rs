//! The calibration write, as one flow shared by the CLI and the desktop
//! app: prepare (identify, check the supply, back up, check the module's
//! own checksums, correct the file's), then commit (the programming
//! sequence), then verify (read back and compare).
//!
//! Callers confirm with the user between prepare and commit, and protect
//! the commit (signal guard, close protection, sleep inhibit).

use crate::body::Body;
use crate::dump::read_flash_cancellable;
use crate::ecu::{dme_family_from_hw, parse_ident, profile, Family, Ident, Profile};
use crate::flash::{self, Callbacks, WriteState};
use crate::frame::hex;
use crate::link::{Link, Port};
use crate::{gs20, ms43};
use anyhow::{bail, ensure, Context, Result};

/// Stores the current calibration before a write: (image, ident, raw ident
/// reply) -> where it was saved.
pub type SaveBackup<'a> = dyn FnMut(&[u8], &Ident, &[u8]) -> Result<String> + 'a;

/// Everything checked and ready, waiting for the user's confirmation.
pub struct Prepared {
    pub profile: &'static Profile,
    pub ident: Ident,
    /// The calibration in the module now (already saved as the backup).
    pub current: Vec<u8>,
    /// What will be written: the file with its checksums corrected.
    pub image: Vec<u8>,
    /// Where the backup went (store id or file path).
    pub backup: String,
    /// Bytes compared after the write (the MS43 leaves its last 0x11 bytes
    /// to the DME).
    pub compare_len: usize,
    pub n_diff: usize,
    pub first_diffs: String,
    /// Supply voltage, if it could be read.
    pub volts: Option<f32>,
    /// Plain-language results of every check, for the confirmation.
    pub checks: Vec<String>,
}

impl Prepared {
    pub fn unchanged(&self) -> bool {
        self.n_diff == 0
    }
}

pub fn first_diffs(a: &[u8], b: &[u8], start: u32) -> (usize, String) {
    let diffs: Vec<usize> = a
        .iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect();
    let first: Vec<String> = diffs
        .iter()
        .take(8)
        .map(|i| format!("0x{:06X}", start as usize + i))
        .collect();
    (diffs.len(), first.join(", "))
}

pub fn writable(family: Family) -> bool {
    matches!(family, Family::Gs20 | Family::Ms43)
}

/// Runs `f` at the module's fast line rate when asked and the module is
/// one it is known for, and always tries to put the line back afterwards.
pub fn with_fast<P: Port, T>(
    link: &mut Link<P>,
    p: &Profile,
    fast: bool,
    note: &mut dyn FnMut(&str),
    f: impl FnOnce(&mut Link<P>) -> Result<T>,
) -> Result<T> {
    let Some((rate, flag)) = p.fast_baud.filter(|_| fast) else {
        return f(link);
    };
    let start = link.baud();
    link.switch_baud(p.address, rate, flag)
        .with_context(|| format!("switching {} to {rate} baud", p.label))?;
    note(&format!("line rate now {rate} baud"));
    let result = f(link);
    let back = link.switch_baud(p.address, start, flag);
    match (result, back) {
        (Ok(v), Ok(())) => {
            note(&format!("line rate back to {start} baud"));
            Ok(v)
        }
        (Ok(_), Err(e)) => Err(e.context(format!(
            "the transfer finished, but the module did not return to {start} baud; cycle the ignition"
        ))),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(b)) => Err(e.context(format!(
            "and the module did not return to {start} baud ({b:#}); cycle the ignition"
        ))),
    }
}

/// Idents the module for a write. The ident must agree with `family`; for
/// the GS20 the part number must be one the write was validated on. Neither
/// can be overridden.
pub fn identify_for_write<P: Port>(
    link: &mut Link<P>,
    family: Family,
) -> Result<(&'static Profile, Ident, Vec<u8>)> {
    let p = profile(family);
    ensure!(
        writable(family),
        "writing is only supported for the GS20 and MS43 calibration, not {}",
        p.label
    );
    let reply = link.request(p.address, &[0x00]).context("reading ident")?;
    let id = parse_ident(reply.data());
    if p.address == crate::ecu::DME_ADDRESS {
        if let Some(got) = dme_family_from_hw(&id.hw_nr) {
            ensure!(
                got == family,
                "the ident says {got:?}, not {family:?}; nothing was sent"
            );
        }
    }
    // A GS8.60 also answers at 0x32, and its documentation says never to
    // send it these programming commands.
    if !p.known_parts.is_empty() && !p.known_parts.contains(&id.bmw_nr.as_str()) {
        bail!(
            "part number {} is not one the {} write was validated on ({}); nothing was sent",
            id.bmw_nr,
            p.label,
            p.known_parts.join(", ")
        );
    }
    Ok((p, id, reply.bytes().to_vec()))
}

/// Supply voltage: from the GS20's status block, or for the DME from the
/// GM5 body module when one answers. None when nothing could be read.
pub fn supply_volts<P: Port>(link: &mut Link<P>, family: Family) -> Option<f32> {
    match family {
        Family::Gs20 => flash::gs20_battery_volts(link).ok(),
        _ => {
            let mut quiet = |_: &str| {};
            let mut body = Body::new(link, &mut quiet);
            // Only if a GM5 answers at all; its identity is not needed to
            // read a voltage.
            body.supply_volts().ok()
        }
    }
}

/// Steps 1-6 of a write. Nothing in the module is changed here.
/// `save_backup` must store the current calibration and say where.
#[allow(clippy::too_many_arguments)]
pub fn prepare_write<P: Port>(
    link: &mut Link<P>,
    family: Family,
    new: &[u8],
    force: bool,
    note: &mut dyn FnMut(&str),
    progress: &mut dyn FnMut(u32, u32),
    cancelled: &dyn Fn() -> bool,
    save_backup: &mut SaveBackup,
) -> Result<Prepared> {
    let p = profile(family);
    let region = p.region("cal").context("no calibration region")?;
    ensure!(
        new.len() == region.len as usize,
        "the file is {} bytes; a {} calibration is {} bytes",
        new.len(),
        p.label,
        region.len
    );
    let mut checks = vec![];
    let (p, id, ident_raw) = identify_for_write(link, family)?;
    checks.push(format!("ok   ident {} matches {}", id.bmw_nr, p.label));

    let volts = supply_volts(link, family);
    match volts {
        Some(v) if v < 12.0 && !force => {
            bail!("supply voltage {v:.2} V is below 12.0 V; put the battery on a charger")
        }
        Some(v) if v < 12.0 => checks.push(format!("WARN supply {v:.2} V is low (overridden)")),
        Some(v) => checks.push(format!("ok   supply {v:.2} V")),
        None => checks.push("WARN supply voltage could not be read; use a charger".into()),
    }

    let (start, len) = (region.start, region.len);
    note("reading the current calibration for the backup");
    let current = read_flash_cancellable(link, p, start, len, |d| progress(d, len), cancelled)?;
    let backup = save_backup(&current, &id, &ident_raw)?;
    checks.push(format!("ok   backup saved: {backup}"));

    // The module's own calibration must pass the checksums: if it doesn't,
    // this code does not understand its layout.
    let image = match family {
        Family::Gs20 => {
            if gs20::stored(&current) != gs20::compute(&current) {
                ensure!(force, "the calibration in the module fails its checksum, so its layout may differ from what this tool knows; nothing was written");
                checks.push(
                    "WARN module's current calibration fails its checksum (overridden)".into(),
                );
            } else {
                checks.push("ok   module's calibration passes its CRC".into());
            }
            let mut img = new.to_vec();
            let c = gs20::compute(&img).context("calibration too short")?;
            if gs20::stored(&img) != Some(c) {
                checks.push(format!(
                    "ok   file checksum corrected {} -> {}",
                    hex(&img[gs20::STORED_AT..gs20::STORED_AT + 2]),
                    hex(&c)
                ));
                img[gs20::STORED_AT..gs20::STORED_AT + 2].copy_from_slice(&c);
            } else {
                checks.push("ok   file checksum already correct".into());
            }
            img
        }
        Family::Ms43 => {
            let sum_ref = read_flash_cancellable(
                link,
                p,
                ms43::SUM_REF_AT,
                ms43::SUM_REF_LEN as u32,
                |_| {},
                cancelled,
            )
            .context("reading the program's checksum definition")?;
            match ms43::cal_valid(&current, &sum_ref) {
                Some(true) => checks.push("ok   module's calibration passes its word sum and CRC".into()),
                Some(false) if force => checks.push("WARN module's current calibration fails its checksums (overridden)".into()),
                Some(false) => bail!("the calibration in the module fails its checksums; nothing was written"),
                None => bail!("this DME's checksum layout is not one this tool recognises; nothing was written"),
            }
            let img = ms43::fix_cal(new, &sum_ref)
                .context("the new file's checksum layout is not recognised; nothing was written")?;
            checks.push(if img != new {
                "ok   file word sum and CRC corrected".into()
            } else {
                "ok   file checksums already correct".into()
            });
            img
        }
        _ => unreachable!("checked in identify_for_write"),
    };

    let compare_len = if family == Family::Ms43 {
        flash::MS43_CAL_WRITE_LEN
    } else {
        image.len()
    };
    let (n_diff, first) = first_diffs(&current[..compare_len], &image[..compare_len], start);
    Ok(Prepared {
        profile: p,
        ident: id,
        current,
        image,
        backup,
        compare_len,
        n_diff,
        first_diffs: first,
        volts,
        checks,
    })
}

/// The programming sequence. Protect this call from interruption.
pub fn commit_write<P: Port>(
    link: &mut Link<P>,
    prep: &Prepared,
    state: &mut WriteState,
    cb: &mut Callbacks,
) -> Result<()> {
    match prep.profile.family {
        Family::Gs20 => flash::gs20_write_cal(link, &prep.image, state, cb),
        Family::Ms43 => flash::ms43_write_cal(link, &prep.image, state, cb),
        _ => bail!("not writable"),
    }
}

/// Reads the calibration back and compares it with what was written.
pub fn verify_write<P: Port>(
    link: &mut Link<P>,
    prep: &Prepared,
    progress: &mut dyn FnMut(u32, u32),
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let p = prep.profile;
    let region = p.region("cal").context("no calibration region")?;
    let back = read_flash_cancellable(
        link,
        p,
        region.start,
        region.len,
        |d| progress(d, region.len),
        cancelled,
    )?;
    let n = prep.compare_len;
    let (diffs, first) = first_diffs(&back[..n], &prep.image[..n], region.start);
    ensure!(
        diffs == 0,
        "read-back differs from what was written in {diffs} byte(s), first at {first}; write again or restore the backup ({})",
        prep.backup
    );
    Ok(())
}
