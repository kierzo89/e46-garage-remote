//! Simulated E46 body modules (GM5, SHD sunroof, LSZ lights) for tests and
//! the desktop app's simulator mode.
//!
//! The model follows the status layouts e46-garage-remote reads: GM5 `0B 00`
//! (29-byte bit block), `0B 01` (21-byte analog block, supply in tenths of a
//! volt), SHD `0B` (8 bytes, position big-endian at 5..7), LSZ `0B`
//! (32 bytes, outputs at 4..7). Diagnostic switch inputs are dropped by the
//! modules after about 2.7 s unless renewed, as the real ones do.
//! Windows and the sunroof move in real time at `speed`.

use crate::body::{flag, GM5, GM5_ID, LSZ, LSZ_ID, SHD, SHD_ID};
use crate::frame::{build, checksum, Status};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const SWITCH_TIMEOUT: Duration = Duration::from_millis(2700);
/// Window table: (open switch, motor down, motor up, closed flag).
const WINDOWS: [(usize, usize, usize, usize); 4] = [
    (10, 82, 83, 124),
    (12, 84, 85, 125),
    (32, 65, 66, 126),
    (34, 68, 67, 127),
];
const ROOF_CLOSED: f32 = 0x8C3 as f32;
const ROOF_OPEN: f32 = 0xD87 as f32;

pub struct BodySim {
    pub gm5_id: Vec<u8>,
    pub lsz_id: Vec<u8>,
    pub shd_id: Vec<u8>,
    /// GM5 0B 00 status bits (inputs, motors, flags, lock state).
    pub gm5: [u8; 29],
    /// LSZ 0B status block.
    pub lsz: [u8; 32],
    /// Window positions: 0.0 open .. 1.0 closed.
    pub windows: [f32; 4],
    /// Sunroof position in SHD units (0x8C3 closed .. 0xD87 open).
    pub roof: f32,
    /// Fraction of a full window travel per second.
    pub window_speed: f32,
    /// SHD units per second.
    pub roof_speed: f32,
    /// The passenger closed flag stays high, as on the original car.
    pub passenger_flag_stuck: bool,
    /// Supply in tenths of a volt.
    pub supply: u8,
    /// Every 0C command seen: (address, payload).
    pub commands: Vec<(u8, Vec<u8>)>,
    /// Pending lock change from a lock/unlock pulse: (locked, when it lands).
    lock_change: Option<(bool, Instant)>,
    held: HashMap<(u8, u8), Instant>,
    roof_dir: i8,
    last: Instant,
}

impl Default for BodySim {
    fn default() -> Self {
        Self::new()
    }
}

impl BodySim {
    /// Unlocked, doors closed, windows closed, roof closed, lights off.
    pub fn new() -> Self {
        let mut lsz = [0x55u8; 32];
        lsz[..7].copy_from_slice(&[0x10, 0x40, 0xFE, 0xFE, 0, 0, 0]);
        let mut s = BodySim {
            gm5_id: GM5_ID.to_vec(),
            lsz_id: LSZ_ID.to_vec(),
            shd_id: SHD_ID.to_vec(),
            gm5: [0; 29],
            lsz,
            windows: [1.0; 4],
            roof: ROOF_CLOSED,
            window_speed: 0.8,
            roof_speed: 450.0,
            passenger_flag_stuck: true,
            supply: 126,
            commands: vec![],
            lock_change: None,
            held: HashMap::new(),
            roof_dir: 0,
            last: Instant::now(),
        };
        s.tick();
        s
    }

    pub fn handles(&self, addr: u8) -> bool {
        matches!(addr, GM5 | SHD | LSZ)
    }

    fn set(&mut self, n: usize, on: bool) {
        if on {
            self.gm5[n / 8] |= 1 << (n % 8);
        } else {
            self.gm5[n / 8] &= !(1 << (n % 8));
        }
    }

    pub fn bit(&self, n: usize) -> bool {
        flag(&self.gm5, n)
    }

    pub fn locked(&self) -> bool {
        self.gm5[14] & 0x40 != 0
    }

    pub fn roof_position(&self) -> u16 {
        self.roof.round() as u16
    }

    fn is_held(&self, addr: u8, cell: u8) -> bool {
        self.held.contains_key(&(addr, cell))
    }

    /// Advances motors and timers to now.
    pub fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32();
        self.last = now;
        // Window and sunroof modules drop a diagnostic switch input after
        // about 2.7 s (why e46.py renews them every 1.4 s). Stalk inputs
        // (wipers, washer) and the interior light are held until released.
        self.held.retain(|&(addr, cell), t| {
            let drops = addr == SHD || [10, 11, 12, 13, 32, 33, 34, 35].contains(&cell);
            !drops || now - *t < SWITCH_TIMEOUT
        });

        for (i, &(base, down, up, limit)) in WINDOWS.iter().enumerate() {
            let opening = self.is_held(GM5, base as u8);
            let closing = self.is_held(GM5, base as u8 + 1);
            self.set(base, opening);
            self.set(base + 1, closing);
            let mut moving_down = false;
            let mut moving_up = false;
            if opening && self.windows[i] > 0.0 {
                self.windows[i] = (self.windows[i] - dt * self.window_speed).max(0.0);
                moving_down = self.windows[i] > 0.0;
            } else if closing && self.windows[i] < 1.0 {
                self.windows[i] = (self.windows[i] + dt * self.window_speed).min(1.0);
                moving_up = self.windows[i] < 1.0;
            }
            self.set(down, moving_down);
            self.set(up, moving_up);
            let closed = self.windows[i] >= 1.0 || (i == 1 && self.passenger_flag_stuck);
            self.set(limit, closed);
        }

        // Wipers and washer follow their stalk inputs.
        let wipe = self.is_held(GM5, 43);
        let wash = self.is_held(GM5, 42);
        self.set(43, wipe);
        self.set(73, wipe);
        self.set(42, wash);
        self.set(98, wash);
        // Interior light.
        let interior = self.is_held(GM5, 96);
        self.set(96, interior);

        if let Some((locked, at)) = self.lock_change {
            if now >= at {
                if locked {
                    self.gm5[14] |= 0x40;
                } else {
                    self.gm5[14] &= !0xC0;
                }
                self.lock_change = None;
            }
        }

        let open = self.is_held(SHD, 4);
        let close = self.is_held(SHD, 2);
        self.roof_dir = 0;
        if open && self.roof < ROOF_OPEN {
            self.roof = (self.roof + dt * self.roof_speed).min(ROOF_OPEN);
            self.roof_dir = if self.roof < ROOF_OPEN { 1 } else { 0 };
        } else if close && self.roof > ROOF_CLOSED {
            self.roof = (self.roof - dt * self.roof_speed).max(ROOF_CLOSED);
            self.roof_dir = if self.roof > ROOF_CLOSED { -1 } else { 0 };
        }
    }

    fn reply(addr: u8, status: Status, data: &[u8]) -> Vec<u8> {
        let mut p = vec![status.byte()];
        p.extend_from_slice(data);
        build(addr, &p).expect("fits")
    }

    fn shd_status(&self) -> [u8; 8] {
        let pos = self.roof_position().to_be_bytes();
        let dir = match self.roof_dir {
            1 => 0x10,
            -1 => 0x04,
            _ => 0x00,
        };
        [0x00, 0x00, 0x80, dir, 0x00, pos[0], pos[1], 0x00]
    }

    fn switch(&mut self, addr: u8, cell: u8, on: bool) {
        if on {
            self.held.insert((addr, cell), Instant::now());
        } else {
            self.held.remove(&(addr, cell));
        }
        if addr == GM5 && !on {
            match cell {
                52 => self.lock_change = Some((true, Instant::now() + Duration::from_millis(300))),
                53 => self.lock_change = Some((false, Instant::now() + Duration::from_millis(300))),
                _ => {}
            }
        }
    }

    /// Answers one complete telegram for GM5, SHD or LSZ.
    pub fn handle(&mut self, telegram: &[u8]) -> Option<Vec<u8>> {
        if telegram.len() < 4
            || telegram[1] as usize != telegram.len()
            || checksum(telegram) != 0
            || !self.handles(telegram[0])
        {
            return None;
        }
        self.tick();
        let addr = telegram[0];
        let payload = &telegram[2..telegram.len() - 1];
        if payload.first() == Some(&0x0C) {
            self.commands.push((addr, payload.to_vec()));
        }
        let r = match (addr, payload) {
            (GM5, [0x00]) => self.gm5_id.clone(),
            (SHD, [0x00]) => self.shd_id.clone(),
            (LSZ, [0x00]) => self.lsz_id.clone(),
            (GM5, [0x0B, 0x00]) => Self::reply(GM5, Status::Ok, &self.gm5),
            (GM5, [0x0B, 0x01]) => {
                let mut analog = [0u8; 21];
                analog[0] = self.supply;
                Self::reply(GM5, Status::Ok, &analog)
            }
            (GM5, &[0x0C, cell, v]) if v <= 1 => {
                self.switch(GM5, cell, v == 1);
                self.tick();
                Self::reply(GM5, Status::Ok, &[])
            }
            (SHD, [0x0B]) => Self::reply(SHD, Status::Ok, &self.shd_status()),
            (SHD, &[0x0C, cell, v]) if (cell == 2 || cell == 4) && v <= 1 => {
                self.switch(SHD, cell, v == 1);
                self.tick();
                Self::reply(SHD, Status::Ok, &[])
            }
            (LSZ, [0x0B]) => Self::reply(LSZ, Status::Ok, &self.lsz),
            (LSZ, [0x0C, rest @ ..]) if rest.len() == 32 => {
                // This LSZ reports the low-beam request (00 06 00) as 00 30 00.
                let req = [rest[4], rest[5], rest[6]];
                let shown = if req == [0x00, 0x06, 0x00] {
                    [0x00, 0x30, 0x00]
                } else {
                    req
                };
                self.lsz[4..7].copy_from_slice(&shown);
                Self::reply(LSZ, Status::Ok, &[])
            }
            _ => Self::reply(addr, Status::NotSupported, &[]),
        };
        Some(r)
    }
}
