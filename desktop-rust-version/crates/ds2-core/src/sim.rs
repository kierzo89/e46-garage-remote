//! A small DS2 simulator, for testing without a car.
//!
//! It models an MS43 DME or a stock GS20 transmission: ident (0x00), fault
//! memory (0x04), the stock memory read (0x06), the baud switch (0x91, GS20)
//! and the calibration programming conversation (seed/key, flash status,
//! erase, program, commit, and the MS43 checksum self-test).
//!
//! It enforces the limits the client is meant to respect (chunk size, page
//! boundaries, address window, readable range, unlock before flash commands,
//! erase before programming, only the calibration may be erased), so a
//! client bug shows up as a refusal instead of silently passing. It models
//! the protocol, not the module: its images are synthetic.

use crate::ecu::{DME_ADDRESS, TCU_ADDRESS};
use crate::frame::{build, checksum, Status};
use crate::link::Port;
use crate::{gs20, ms43};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Ms43,
    Gs20,
}

pub struct Sim {
    pub model: Model,
    pub address: u8,
    /// Module address of `image[0]`.
    pub image_base: u32,
    pub image: Vec<u8>,
    pub ident: Vec<u8>,
    pub faults: Vec<u8>,
    /// Telegrams answered so far.
    pub served: usize,
    /// The line rate the module is listening at.
    pub baud: u32,
    /// Raw supply-voltage byte in the 0B 03 status block (x0.10196 V).
    pub volts_raw: u8,
    /// Unlock requests to answer BUSY first (the MS43 does after power-on).
    pub busy_unlocks: u32,
    /// Flash-status polls to answer BUSY after an erase.
    pub busy_after_erase: u32,
    /// Counts of the programming commands seen, for tests.
    pub erases: usize,
    pub writes: usize,
    session_open: bool,
    unlocked: bool,
    challenge: Option<(Vec<u8>, u8)>,
    busy_polls: u32,
    saved_tail: Vec<u8>,
}

/// A position-dependent pattern, so a shifted or misplaced read is detectable.
fn pattern(len: usize, salt: u32) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u32 ^ salt).wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect()
}

/// Where the MS43 info block (0D) says the write block length lives, and
/// the value there (block length + 9).
const MS43_BLOCK_LEN_AT: usize = 0x101;
const MS43_BLOCK_LEN: u8 = 0x70;

impl Sim {
    fn base(model: Model, address: u8, image_base: u32, image: Vec<u8>, ident: &[u8]) -> Self {
        Sim {
            model,
            address,
            image_base,
            image,
            ident: ident.to_vec(),
            faults: vec![],
            served: 0,
            baud: 9600,
            volts_raw: 124, // 12.6 V
            busy_unlocks: 0,
            busy_after_erase: 2,
            erases: 0,
            writes: 0,
            session_open: false,
            unlocked: false,
            challenge: None,
            busy_polls: 0,
            saved_tail: vec![],
        }
    }

    /// An MS43 with the structure the checks look for and a calibration
    /// whose checksums are valid under the program's sum definition.
    pub fn ms43() -> Self {
        let mut image = pattern(0x80000, 0);
        for v in (0..0x200).step_by(4) {
            image[v] = 0xFA;
        }
        let (cal, sum_ref) = ms43::synthetic_cal(|i| (i as u32).wrapping_mul(40_503) as u8 ^ 0x3C);
        image[0x70000..0x80000].copy_from_slice(&cal);
        let r = ms43::SUM_REF_AT as usize;
        image[r..r + ms43::SUM_REF_LEN].copy_from_slice(&sum_ref);
        image[0x6FFF0..0x6FFF4].copy_from_slice(&[0x90, 0x48, 0x24, 0x42]);
        image[0x7FFF0..0x7FFF4].copy_from_slice(&[0x42, 0x24, 0x48, 0x90]);
        image[MS43_BLOCK_LEN_AT] = MS43_BLOCK_LEN + 9;
        // The protected area reads as the FF mask in a full backup.
        image[0xE000..0x10000].fill(0xFF);
        let mut s = Self::base(Model::Ms43, DME_ADDRESS, 0, image, b"755161519SIMULATOR");
        s.faults = vec![0x64, 0x6F, 0x92, 0x93, 0x30];
        s.busy_unlocks = 2;
        s
    }

    /// A stock GS20: only the 64 KB calibration at 0x090000 is readable.
    /// The calibration carries a version string and a valid checksum.
    pub fn gs20() -> Self {
        let mut cal = pattern(gs20::CAL_LEN, 0x5A5A);
        cal[0xF000..].fill(0xFF); // a blank tail, as real calibrations have
        cal[0xFFD0..0xFFE0].copy_from_slice(b"G2210_0090C0ER10");
        let c = gs20::compute(&cal).expect("full-size calibration");
        cal[gs20::STORED_AT..gs20::STORED_AT + 2].copy_from_slice(&c);
        Self::base(Model::Gs20, TCU_ADDRESS, 0x090000, cal, b"7552700SIMULATOR")
    }

    /// Replaces the image; it must be the same size as the model's.
    pub fn with_image(mut self, image: Vec<u8>) -> Result<Self, String> {
        if image.len() != self.image.len() {
            return Err(format!(
                "the {:?} simulator needs a {} byte image, not {}",
                self.model,
                self.image.len(),
                image.len()
            ));
        }
        self.image = image;
        Ok(self)
    }

    /// The calibration as currently held (64 KB).
    pub fn cal(&self) -> &[u8] {
        match self.model {
            Model::Ms43 => &self.image[0x70000..0x80000],
            Model::Gs20 => &self.image,
        }
    }

    fn reply(&self, status: Status, data: &[u8]) -> Vec<u8> {
        let mut payload = vec![status.byte()];
        payload.extend_from_slice(data);
        build(self.address, &payload).expect("sim replies fit in a telegram")
    }

    /// Where in `image` a 0x06 read of `n` bytes at `raw` lands, or the
    /// status the module answers instead.
    fn resolve(&self, raw: u32, n: u32) -> Result<usize, Status> {
        let (addr, chunk, page) = match self.model {
            Model::Ms43 => {
                // Boot block up to the protected area, calibration, and the
                // program through its 0x090000 window, as a real MS43 answers.
                let addr = match raw {
                    0..=0xDFFF | 0x70000..=0x7FFFF => raw,
                    0x090000..=0x0EFFFF => raw - 0x080000,
                    _ => return Err(Status::Error),
                };
                if addr < 0xE000 && addr + n > 0xE000 {
                    return Err(Status::Error);
                }
                (addr, 123, 0x10_0000)
            }
            Model::Gs20 => {
                // Stock firmware: reads outside the calibration come back B0.
                if !(0x090000..0x0A0000).contains(&raw) {
                    return Err(Status::Error);
                }
                // The real module wraps a read that crosses a 16 KB page and
                // returns wrong bytes; refusing makes that client bug loud.
                (raw, 123, 0x4000)
            }
        };
        if !(1..=chunk).contains(&n) || (addr % page) + n > page {
            return Err(Status::Refused);
        }
        let start = addr.checked_sub(self.image_base).ok_or(Status::Refused)? as usize;
        if start + n as usize > self.image.len() {
            return Err(Status::Refused);
        }
        Ok(start)
    }

    /// The calibration's programming address and its range in `image`.
    fn cal_window(&self) -> (u32, std::ops::Range<usize>) {
        match self.model {
            Model::Ms43 => (0x070000, 0x70000..0x80000),
            Model::Gs20 => (0x090000, 0..0x10000),
        }
    }

    fn flash_reply(&self, sub_cmd: u8, a: [u8; 3], extra: u8, sub: u8) -> Vec<u8> {
        self.reply(Status::Ok, &[sub_cmd, a[0], a[1], a[2], extra, sub])
    }

    fn unlock_request(&mut self, payload: &[u8]) -> Vec<u8> {
        if self.model == Model::Gs20 && !self.session_open {
            return self.reply(Status::Refused, &[]);
        }
        if let Some((challenge, seed)) = self.challenge.take() {
            let want = crate::flash::unlock_key(&challenge, seed).expect("46-byte challenge");
            return if payload[1..] == want {
                self.unlocked = true;
                self.reply(Status::Ok, &[0x00])
            } else {
                self.reply(Status::Refused, &[])
            };
        }
        if self.busy_unlocks > 0 {
            self.busy_unlocks -= 1;
            return self.reply(Status::Busy, &[]);
        }
        if payload[1..4] != [0x42, 0x4D, 0x57] {
            return self.reply(Status::Refused, &[]);
        }
        if self.unlocked {
            return self.reply(Status::Ok, &[0x00]);
        }
        // 42 data bytes make the 46-byte challenge telegram.
        let data: Vec<u8> = (0..42u32).map(|i| (0x30 + (i * 7) % 43) as u8).collect();
        let challenge = self.reply(Status::Ok, &data);
        self.challenge = Some((challenge.clone(), payload[4]));
        challenge
    }

    fn flash_command(&mut self, payload: &[u8]) -> Vec<u8> {
        if !self.unlocked {
            return self.reply(Status::Refused, &[]);
        }
        let (cal_addr, window) = self.cal_window();
        let a = [payload[2], payload[3], payload[4]];
        let addr = u32::from_be_bytes([0, a[0], a[1], a[2]]);
        match payload[1] {
            0x0F => {
                if self.busy_polls > 0 {
                    self.busy_polls -= 1;
                    return self.reply(Status::Busy, &[]);
                }
                if self.model == Model::Ms43 && !self.saved_tail.is_empty() {
                    // The DME finishes the calibration's tail itself.
                    let tail = std::mem::take(&mut self.saved_tail);
                    let end = window.end;
                    self.image[end - tail.len()..end].copy_from_slice(&tail);
                }
                self.flash_reply(0x0F, a, 0, 1)
            }
            0x06 if payload.len() == 6 => {
                if addr != cal_addr {
                    // Only the calibration may be erased here.
                    return self.reply(Status::Refused, &[]);
                }
                if self.model == Model::Ms43 {
                    let w = window.end - 0x11..window.end;
                    self.saved_tail = self.image[w].to_vec();
                }
                self.image[window].fill(0xFF);
                self.erases += 1;
                self.busy_polls = self.busy_after_erase;
                self.flash_reply(0x06, a, 0, 1)
            }
            0x02 if payload.len() > 6 => {
                let n = payload[5] as usize;
                let data = &payload[6..];
                let Some(i) = addr
                    .checked_sub(cal_addr)
                    .map(|o| window.start + o as usize)
                else {
                    return self.reply(Status::Refused, &[]);
                };
                if n == 0 || n != data.len() || n > 118 || i + n > window.end {
                    return self.reply(Status::Refused, &[]);
                }
                if self.image[i..i + n].iter().any(|&b| b != 0xFF) {
                    return self.flash_reply(0x02, a, n as u8, 3); // not blank
                }
                self.image[i..i + n].copy_from_slice(data);
                self.writes += 1;
                let next = (addr + n as u32).to_be_bytes();
                self.flash_reply(0x02, [next[1], next[2], next[3]], n as u8, 1)
            }
            _ => self.reply(Status::Refused, &[]),
        }
    }

    /// Answers one complete telegram; None if the module would stay silent.
    pub fn handle(&mut self, telegram: &[u8]) -> Option<Vec<u8>> {
        if telegram.len() < 4
            || telegram[1] as usize != telegram.len()
            || checksum(telegram) != 0
            || telegram[0] != self.address
        {
            return None;
        }
        self.served += 1;
        let payload = &telegram[2..telegram.len() - 1];
        Some(match (self.model, payload) {
            (_, [0x00]) => {
                // An ident also takes a GS20 out of programming mode.
                if self.model == Model::Gs20 {
                    self.session_open = false;
                    self.unlocked = false;
                }
                self.reply(Status::Ok, &self.ident)
            }
            (_, [0x04]) | (_, [0x04, 0x01]) => self.reply(Status::Ok, &self.faults),
            (_, &[0x06, a3, a2, a1, a0, n]) => {
                let raw = u32::from_be_bytes([a3, a2, a1, a0]);
                match self.resolve(raw, n as u32) {
                    Ok(i) => self.reply(Status::Ok, &self.image[i..i + n as usize]),
                    Err(status) => self.reply(status, &[]),
                }
            }
            (_, [0x0B, 0x03]) => {
                let mut block = vec![0u8; 48];
                block[7] = self.volts_raw; // reply offset 10
                self.reply(Status::Ok, &block)
            }
            (Model::Gs20, [0x05]) => {
                if self.session_open {
                    self.reply(Status::Refused, &[])
                } else {
                    self.session_open = true;
                    self.reply(Status::Ok, &[])
                }
            }
            (Model::Gs20, &[0x91, b2, b1, b0, _flag]) => {
                let rate = u32::from_be_bytes([0, b2, b1, b0]);
                if [9600, 10400, 19200, 38400, 57600, 115_200, 125_000].contains(&rate) {
                    let r = self.reply(Status::Ok, &[]);
                    self.baud = rate; // acknowledged at the old rate, then switch
                    r
                } else {
                    self.reply(Status::Refused, &[])
                }
            }
            (Model::Ms43, [0x0D]) => {
                // Info block: reply bytes 0x42-0x44 point at the block length.
                let mut info = vec![0u8; 0x50];
                let at = (MS43_BLOCK_LEN_AT as u32).to_be_bytes();
                info[0x42 - 3..0x45 - 3].copy_from_slice(&at[1..]);
                self.reply(Status::Ok, &info)
            }
            (Model::Ms43, [0x0A]) => {
                let r = ms43::SUM_REF_AT as usize;
                let sum_ref = self.image[r..r + ms43::SUM_REF_LEN].to_vec();
                let ok = ms43::cal_valid(self.cal(), &sum_ref) == Some(true);
                self.reply(Status::Ok, &[if ok { 0 } else { 1 }])
            }
            (_, [0x90, _, _, _, _]) => self.unlock_request(payload),
            (_, [0x07, ..]) if payload.len() >= 6 => self.flash_command(payload),
            _ => self.reply(Status::NotSupported, &[]),
        })
    }
}

/// Serves the simulator on a byte stream (e.g. a pty master) forever.
/// With `echo`, every received byte is sent back first, like a K line.
///
/// A pty master reports an error while no client has the other side open,
/// so read and write errors are treated as "no client" and waited out
/// rather than ending the simulator.
/// Something that answers telegrams on a simulated K line.
pub trait Responder {
    fn respond(&mut self, telegram: &[u8]) -> Option<Vec<u8>>;
}

impl Responder for Sim {
    fn respond(&mut self, telegram: &[u8]) -> Option<Vec<u8>> {
        self.handle(telegram)
    }
}

/// A whole car on one K line: the DME, optionally a GS20, and optionally
/// the body modules. Each telegram goes to the module it is addressed to.
pub struct Car {
    pub dme: Sim,
    pub tcu: Option<Sim>,
    pub body: Option<crate::sim_body::BodySim>,
}

impl Car {
    /// MS43 + GS20 + GM5/SHD/LSZ: the original car, as far as the models go.
    pub fn e46() -> Self {
        Car {
            dme: Sim::ms43(),
            tcu: Some(Sim::gs20()),
            body: Some(crate::sim_body::BodySim::new()),
        }
    }

    /// The rate the line is at: a module that switched rate sets it.
    pub fn baud(&self) -> u32 {
        match &self.tcu {
            Some(t) if t.baud != 9600 => t.baud,
            _ => self.dme.baud,
        }
    }
}

impl Responder for Car {
    fn respond(&mut self, telegram: &[u8]) -> Option<Vec<u8>> {
        let addr = *telegram.first()?;
        if addr == self.dme.address {
            return self.dme.handle(telegram);
        }
        if let Some(t) = self.tcu.as_mut().filter(|t| t.address == addr) {
            return t.handle(telegram);
        }
        self.body
            .as_mut()
            .filter(|b| b.handles(addr))?
            .handle(telegram)
    }
}

pub fn serve<S: Read + Write, R: Responder>(
    stream: &mut S,
    sim: &mut R,
    echo: bool,
) -> io::Result<()> {
    let idle = || std::thread::sleep(Duration::from_millis(20));
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => {
                idle();
                continue;
            }
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(_) => {
                buf.clear();
                idle();
                continue;
            }
        };
        if echo && stream.write_all(&chunk[..n]).is_err() {
            buf.clear();
            continue;
        }
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= 2 {
            let len = buf[1] as usize;
            if len < 3 {
                buf.remove(0); // not a telegram start; resync
                continue;
            }
            if buf.len() < len {
                break;
            }
            let telegram: Vec<u8> = buf.drain(..len).collect();
            if let Some(reply) = sim.respond(&telegram) {
                let _ = stream.write_all(&reply);
            }
            let _ = stream.flush();
        }
    }
}

/// An in-memory K line for unit tests: whatever is written is answered by
/// the simulator, with echo, and faults can be injected.
pub struct SimPort {
    pub sim: Sim,
    /// A second module on the line (a GS20 next to the DME).
    pub tcu: Option<Sim>,
    /// The body modules (GM5, SHD, LSZ).
    pub body: Option<crate::sim_body::BodySim>,
    pub echo: bool,
    /// Drop the reply to every Nth telegram (1-based count), to test retries.
    pub drop_every: Option<usize>,
    /// Corrupt the checksum of every Nth reply.
    pub corrupt_every: Option<usize>,
    /// Drop the reply to the next telegram whose command byte is this one.
    pub drop_once_cmd: Option<u8>,
    /// The rate this end of the line is set to; bytes sent at a rate the
    /// module is not listening at are lost.
    pub port_baud: u32,
    pending: Vec<u8>,
    rx: VecDeque<u8>,
    seen: usize,
}

impl SimPort {
    /// The whole simulated car on one line.
    pub fn car() -> Self {
        let mut p = SimPort::new(Sim::ms43());
        p.tcu = Some(Sim::gs20());
        p.body = Some(crate::sim_body::BodySim::new());
        p
    }

    pub fn body_only() -> Self {
        let mut p = SimPort::new(Sim::ms43());
        p.body = Some(crate::sim_body::BodySim::new());
        p
    }

    pub fn new(sim: Sim) -> Self {
        SimPort {
            sim,
            tcu: None,
            body: None,
            echo: true,
            drop_every: None,
            corrupt_every: None,
            drop_once_cmd: None,
            port_baud: 9600,
            pending: Vec::new(),
            rx: VecDeque::new(),
            seen: 0,
        }
    }
}

impl Read for SimPort {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.rx.is_empty() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no data"));
        }
        let n = buf.len().min(self.rx.len());
        for b in buf.iter_mut().take(n) {
            *b = self.rx.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Write for SimPort {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.echo {
            self.rx.extend(data);
        }
        let line_baud = match &self.tcu {
            Some(t) if t.baud != 9600 => t.baud,
            _ => self.sim.baud,
        };
        if self.port_baud != line_baud {
            self.pending.clear();
            return Ok(data.len());
        }
        self.pending.extend_from_slice(data);
        while self.pending.len() >= 2 && self.pending.len() >= self.pending[1] as usize {
            let len = (self.pending[1] as usize).max(1);
            let telegram: Vec<u8> = self.pending.drain(..len).collect();
            self.seen += 1;
            if self.drop_every.is_some_and(|k| self.seen % k == 0) {
                continue;
            }
            let dropped = telegram.len() > 2 && self.drop_once_cmd == Some(telegram[2]);
            let addr = telegram[0];
            let reply = if addr == self.sim.address {
                self.sim.handle(&telegram)
            } else if let Some(t) = self.tcu.as_mut().filter(|t| t.address == addr) {
                t.handle(&telegram)
            } else if let Some(b) = self.body.as_mut().filter(|b| b.handles(addr)) {
                b.handle(&telegram)
            } else {
                None
            };
            if dropped {
                self.drop_once_cmd = None;
                continue;
            }
            if let Some(mut reply) = reply {
                if self.corrupt_every.is_some_and(|k| self.seen % k == 0) {
                    *reply.last_mut().unwrap() ^= 0x55;
                }
                self.rx.extend(reply);
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Port for SimPort {
    fn set_read_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
        Ok(())
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.rx.clear();
        Ok(())
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        self.port_baud = baud;
        Ok(())
    }
}
