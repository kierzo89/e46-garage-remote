//! Calibration writes over raw DS2, for the GS20 and the MS43.
//!
//! Both follow the same programming conversation (from BMWeb-Flasher's
//! Gs20CalWriter and BMWeb's ms43-stock, GPL-3.0):
//!
//! - unlock: `90 42 4D 57 <seed>` answers either a 5-byte "already open"
//!   reply or a 46-byte challenge. The key is four bytes, each the sum of the
//!   challenge byte the seed points at and those at offsets 18 and 41;
//!   `90 <key>` must then get the 5-byte reply.
//! - `07 0F <addr24> 00` flash status, `07 06 <addr24> 00` erase,
//!   `07 02 <addr24> <n> <data>` program. Their sub-status is reply byte 8:
//!   1 means done.
//!
//! The GS20 sequence was verified on a car by BMWeb-Flasher's author (the
//! read-back matched). The MS43 sequence has only been run against an
//! emulator. Only the calibration is ever addressed, never the boot block
//! or the program, so an interrupted write leaves the module answering and
//! re-flashable.

use crate::ecu::{DME_ADDRESS, TCU_ADDRESS};
use crate::frame::{hex_limit, Reply, Status};
use crate::link::{Accept, Link, Port};
use anyhow::{bail, ensure, Context, Result};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NORMAL: Duration = Duration::from_millis(1000);
const ERASE: Duration = Duration::from_secs(60);
const BUSY_POLL: Duration = Duration::from_millis(100);
const BUSY_LIMIT: Duration = Duration::from_secs(60);

/// Length byte of the "open" reply and of the unlock challenge.
const OPEN_REPLY: u8 = 5;
const CHALLENGE_REPLY: u8 = 46;

pub const GS20_CAL: u32 = 0x090000;
/// Data bytes per GS20 write telegram (127-byte telegram).
pub const GS20_WRITE_CHUNK: usize = 118;

/// The MS43 calibration as the programming server addresses it. The last
/// 0x11 bytes (0x7FFEF-0x7FFFF) are left to the DME, as BMW's tool does.
pub const MS43_CAL_RAW: u32 = 0x070000;
pub const MS43_CAL_WRITE_LEN: usize = 0xFFEF;
const MS43_BLOCK_MAX: usize = 118;
/// Sub-statuses that mean the flash is unusable before an erase.
const MS43_PRECHECK_FAULTS: [u8; 6] = [2, 3, 4, 5, 6, 9];

/// The 4-byte key for a 46-byte unlock challenge (the full reply telegram).
pub fn unlock_key(challenge: &[u8], seed: u8) -> Result<[u8; 4]> {
    ensure!(
        challenge.len() == CHALLENGE_REPLY as usize,
        "unlock challenge is {} bytes, expected {CHALLENGE_REPLY}",
        challenge.len()
    );
    let n = challenge.len();
    Ok(std::array::from_fn(|i| {
        challenge[(seed as usize + i) % n]
            .wrapping_add(challenge[18 + i])
            .wrapping_add(challenge[41 + i])
    }))
}

/// Flash sub-status (reply byte 8), if the reply has one.
pub fn sub_status(r: &Reply) -> Option<u8> {
    r.bytes().get(8).copied()
}

pub fn describe_sub(sub: Option<u8>) -> String {
    match sub {
        None => "no sub-status".into(),
        Some(1) => "complete".into(),
        Some(2) => "flash fault 2 (write rejected)".into(),
        Some(3) => "flash fault 3 (not programmed: flash not blank)".into(),
        Some(8) => "flash fault 8 (erase refused)".into(),
        Some(14) => "flash fault 14 (written but not accepted by the boot block)".into(),
        Some(s) => format!("flash fault {s} (0x{s:02X})"),
    }
}

fn addr_cmd(sub: u8, addr: u32) -> [u8; 6] {
    let [_, a2, a1, a0] = addr.to_be_bytes();
    [0x07, sub, a2, a1, a0, 0x00]
}

fn time_seed(modulo: u32) -> u8 {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() ^ d.as_secs() as u32)
        .unwrap_or(7);
    (n % modulo) as u8
}

/// Sends a telegram, repeating it while the module answers BUSY.
fn ask_busy<P: Port>(
    link: &mut Link<P>,
    address: u8,
    payload: &[u8],
    timeout: Duration,
    busy_for: Duration,
    what: &str,
) -> Result<Reply> {
    let until = Instant::now() + busy_for;
    loop {
        let r = link.exchange(
            address,
            payload,
            timeout,
            Accept {
                busy: true,
                refused: false,
            },
            what,
        )?;
        if r.status() != Status::Busy {
            return Ok(r);
        }
        if Instant::now() >= until {
            bail!("the module stayed BUSY for the {what} request");
        }
        sleep(BUSY_POLL);
    }
}

/// Seed/key unlock. Returns once the module reports itself open.
fn unlock<P: Port>(link: &mut Link<P>, address: u8, seed: u8, busy_for: Duration) -> Result<()> {
    let r = ask_busy(
        link,
        address,
        &[0x90, 0x42, 0x4D, 0x57, seed],
        NORMAL,
        busy_for,
        "unlock seed",
    )?;
    let b = r.bytes();
    if b[1] == OPEN_REPLY {
        return Ok(()); // already open
    }
    ensure!(
        b[1] == CHALLENGE_REPLY,
        "unexpected reply to the unlock request: {}",
        hex_limit(b, 16)
    );
    let key = unlock_key(b, seed)?;
    let k = ask_busy(
        link,
        address,
        &[0x90, key[0], key[1], key[2], key[3]],
        NORMAL,
        BUSY_LIMIT,
        "unlock key",
    )?;
    ensure!(
        k.bytes()[1] == OPEN_REPLY,
        "the module did not accept the unlock key: {}",
        hex_limit(k.bytes(), 16)
    );
    Ok(())
}

/// Where a write got to, so a failure can say what state the module is in.
#[derive(Debug, Default)]
pub struct WriteState {
    pub erase_started: bool,
}

pub struct Callbacks<'a> {
    pub note: &'a mut dyn FnMut(&str),
    pub progress: &'a mut dyn FnMut(usize, usize),
    /// Called just before the first flash (07) command: the last point a
    /// write can stop with the module certainly untouched. An error here
    /// aborts the write.
    pub before_erase: &'a mut dyn FnMut() -> Result<()>,
}

/// GS20 supply voltage from the 0B 03 status block (offset 10, x0.10196).
pub fn gs20_battery_volts<P: Port>(link: &mut Link<P>) -> Result<f32> {
    let r = link.exchange(
        TCU_ADDRESS,
        &[0x0B, 0x03],
        NORMAL,
        Accept::default(),
        "battery",
    )?;
    let raw = *r
        .bytes()
        .get(10)
        .context("the status block is too short to hold the voltage")?;
    Ok(raw as f32 * 0.101_960_78)
}

/// Writes a 64 KB GS20 calibration whose checksum is already correct.
pub fn gs20_write_cal<P: Port>(
    link: &mut Link<P>,
    image: &[u8],
    state: &mut WriteState,
    cb: &mut Callbacks,
) -> Result<()> {
    ensure!(
        image.len() == crate::gs20::CAL_LEN,
        "a GS20 calibration is 64 KB"
    );
    ensure!(
        crate::gs20::stored(image) == crate::gs20::compute(image),
        "refusing to send a calibration whose checksum is wrong"
    );
    let a = TCU_ADDRESS;

    (cb.note)("open programming session");
    let r = link.exchange(
        a,
        &[0x05],
        NORMAL,
        Accept {
            busy: false,
            refused: true,
        },
        "session open",
    )?;
    if r.status() == Status::Refused {
        (cb.note)("session open refused (A2): already in programming mode, continuing");
    }

    (cb.note)("unlock");
    unlock(link, a, time_seed(23) + 1, NORMAL)?;

    // From the first 07 command on, the calibration is treated as possibly
    // erased. BMWeb reads 07 0F as a status query; another reconstruction
    // reads it as a sector erase. Both only ever name the calibration
    // address here, but a failure past this point must not claim the
    // module is untouched.
    (cb.before_erase)()?;
    state.erase_started = true;
    link.exchange(
        a,
        &addr_cmd(0x0F, GS20_CAL),
        NORMAL,
        Accept {
            busy: true,
            refused: false,
        },
        "flash status",
    )
    .context("the transmission refused the first flash command")?;

    (cb.note)("erase calibration");
    link.exchange(
        a,
        &addr_cmd(0x06, GS20_CAL),
        ERASE,
        Accept::default(),
        "erase",
    )?;
    ask_busy(
        link,
        a,
        &addr_cmd(0x0F, GS20_CAL),
        ERASE,
        BUSY_LIMIT,
        "erase status",
    )?;

    (cb.note)("write calibration");
    let total = image.len();
    let mut off = 0;
    while off < total {
        // Blank (FF FF) pairs are stepped over, not programmed.
        while off + 1 < total && image[off] == 0xFF && image[off + 1] == 0xFF {
            off += 2;
        }
        if off >= total {
            break;
        }
        let mut n = GS20_WRITE_CHUNK.min(total - off);
        while n > 2 && image[off + n - 2] == 0xFF && image[off + n - 1] == 0xFF {
            n -= 2;
        }
        let addr = GS20_CAL + off as u32;
        let [_, a2, a1, a0] = addr.to_be_bytes();
        let mut payload = vec![0x07, 0x02, a2, a1, a0, n as u8];
        payload.extend_from_slice(&image[off..off + n]);
        let r = link.exchange(a, &payload, NORMAL, Accept::default(), "write")?;
        let sub = sub_status(&r);
        if sub.is_some_and(|s| s != 1) {
            bail!("write rejected at 0x{addr:06X}: {}", describe_sub(sub));
        }
        off += n;
        (cb.progress)(off, total);
    }

    (cb.progress)(total, total);

    (cb.note)("commit");
    let r = ask_busy(
        link,
        a,
        &addr_cmd(0x0F, GS20_CAL),
        ERASE,
        BUSY_LIMIT,
        "commit",
    )?;
    let sub = sub_status(&r);
    ensure!(
        sub == Some(1),
        "the transmission did not confirm the write: {}",
        describe_sub(sub)
    );

    // Leave programming mode: a TCU left in it holds the line against the
    // DME. An ident settles it; failing here is not worth an error.
    let _ = link.transfer(a, &[0x00]);
    Ok(())
}

/// Data bytes per MS43 write, as the DME reports it (info block 0D points
/// at the value); 118 when it can't be read.
fn ms43_block_len<P: Port>(link: &mut Link<P>) -> usize {
    let read = |link: &mut Link<P>| -> Result<usize> {
        let info = ask_busy(link, DME_ADDRESS, &[0x0D], NORMAL, BUSY_LIMIT, "info block")?;
        let b = info.bytes();
        ensure!(b.len() > 0x44, "info block too short");
        let r = ask_busy(
            link,
            DME_ADDRESS,
            &[0x06, 0x00, b[0x42], b[0x43], b[0x44], 0x01],
            NORMAL,
            BUSY_LIMIT,
            "block length",
        )?;
        let v = *r.bytes().get(3).context("short reply")? as usize;
        Ok(if v > 9 { v - 9 } else { v })
    };
    match read(link) {
        Ok(n) if n > 0 && n < MS43_BLOCK_MAX => n,
        _ => MS43_BLOCK_MAX,
    }
}

fn ms43_ok(sub: Option<u8>) -> bool {
    matches!(sub, Some(s) if s == 1 || s >= 0x80)
}

/// Writes a 64 KB MS43 calibration whose checksums are already correct.
/// Only the first 0xFFEF bytes are sent.
pub fn ms43_write_cal<P: Port>(
    link: &mut Link<P>,
    image: &[u8],
    state: &mut WriteState,
    cb: &mut Callbacks,
) -> Result<()> {
    ensure!(
        image.len() == crate::ms43::CAL_LEN,
        "an MS43 calibration is 64 KB"
    );
    let a = DME_ADDRESS;

    (cb.note)("unlock (the DME answers BUSY for its first seconds after power-on)");
    unlock(
        link,
        a,
        time_seed(CHALLENGE_REPLY as u32),
        Duration::from_secs(20),
    )?;

    let block = ms43_block_len(link);
    (cb.note)(&format!("write blocks of {block} bytes"));

    // See gs20_write_cal: from the first 07 command on, treat the
    // calibration as possibly erased.
    (cb.before_erase)()?;
    state.erase_started = true;
    let r = ask_busy(
        link,
        a,
        &addr_cmd(0x0F, MS43_CAL_RAW),
        NORMAL,
        BUSY_LIMIT,
        "flash status",
    )?;
    let sub = sub_status(&r);
    if sub.is_some_and(|s| MS43_PRECHECK_FAULTS.contains(&s)) {
        bail!(
            "the DME reports a flash fault ({}) before the erase",
            describe_sub(sub)
        );
    }

    (cb.note)("erase calibration");
    let r = ask_busy(
        link,
        a,
        &addr_cmd(0x06, MS43_CAL_RAW),
        ERASE,
        BUSY_LIMIT,
        "erase",
    )?;
    ensure!(
        ms43_ok(sub_status(&r)),
        "the DME did not erase: {}",
        describe_sub(sub_status(&r))
    );

    (cb.note)("write calibration");
    let total = MS43_CAL_WRITE_LEN;
    let mut off = 0;
    while off < total {
        let n = block.min(total - off);
        let data = &image[off..off + n];
        if data.iter().any(|&b| b != 0xFF) {
            let addr = MS43_CAL_RAW + off as u32;
            let [_, a2, a1, a0] = addr.to_be_bytes();
            let mut payload = vec![0x07, 0x02, a2, a1, a0, n as u8];
            payload.extend_from_slice(data);
            let r = ask_busy(link, a, &payload, NORMAL, BUSY_LIMIT, "write")?;
            if !ms43_ok(sub_status(&r)) || r.bytes().get(7) != Some(&(n as u8)) {
                bail!(
                    "write rejected at 0x{addr:06X}: {}",
                    describe_sub(sub_status(&r))
                );
            }
        }
        off += n;
        (cb.progress)(off, total);
    }

    (cb.progress)(total, total);

    (cb.note)("finish");
    let r = ask_busy(
        link,
        a,
        &addr_cmd(0x0F, MS43_CAL_RAW),
        ERASE,
        BUSY_LIMIT,
        "finish check",
    )?;
    ensure!(
        sub_status(&r) == Some(1),
        "the DME did not confirm the calibration: {}",
        describe_sub(sub_status(&r))
    );

    (cb.note)("DME checksum self-test");
    let r = ask_busy(link, a, &[0x0A], NORMAL, BUSY_LIMIT, "checksum check")?;
    let result = r.bytes().get(3).copied();
    ensure!(
        result == Some(0),
        "the DME reports its checksum wrong (result {result:?})"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_formula() {
        let mut c = vec![0u8; 46];
        for (i, b) in c.iter_mut().enumerate() {
            *b = i as u8;
        }
        // key[i] = c[(seed+i)%46] + c[18+i] + c[41+i]
        assert_eq!(
            unlock_key(&c, 5).unwrap(),
            [5 + 18 + 41, 6 + 19 + 42, 7 + 20 + 43, 8 + 21 + 44]
        );
        // (45 + 1) % 46 wraps to index 0.
        assert_eq!(unlock_key(&c, 45).unwrap()[1], 19 + 42);
        assert!(unlock_key(&c[..10], 1).is_err());
    }

    #[test]
    fn address_command_layout() {
        assert_eq!(
            addr_cmd(0x06, 0x090000),
            [0x07, 0x06, 0x09, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            addr_cmd(0x0F, 0x070000),
            [0x07, 0x0F, 0x07, 0x00, 0x00, 0x00]
        );
    }
}
