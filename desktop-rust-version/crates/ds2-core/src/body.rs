//! E46 body controls: central locking, windows, sunroof, windscreen wipers
//! and washer, exterior and interior lights, and the GM5 supply voltage.
//!
//! Ported from e46-garage-remote (kierzo89/e46-garage-remote, e46.py at
//! a87205e), whose logic was worked out and checked on the original car.
//! The behaviour is kept as it was:
//!
//! - Every control drives a module *switch input* (DS2 `0C <input> 01`) and
//!   leaves the module in charge of motors, relays and the pump. Inputs are
//!   always released (`0C <input> 00`), also after an error.
//! - Each session first checks the module's exact identity reply. These
//!   identities are the original car's: another car's modules are refused,
//!   and controls stay disabled until the tables here are checked for it.
//! - Movement is watched through the module's status block and stops on
//!   anything unexpected, on Stop, or at a time limit. Window and sunroof
//!   inputs are renewed every 1.4 s because the modules drop a diagnostic
//!   switch after about 2.7 s.
//!
//! Anti-pinch protection is unverified. Use only while parked, with the
//! parking brake on, someone at the car and openings clear.

use crate::frame::{build, hex, Status};
use crate::link::{Link, Port};
use anyhow::{anyhow, bail, ensure, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// GM5 general module (ZKE5): locks, windows, wipers, interior light.
pub const GM5: u8 = 0x00;
/// SHD sunroof module.
pub const SHD: u8 = 0x08;
/// LSZ light switch centre.
pub const LSZ: u8 = 0xD0;

/// Identity replies of the original car's modules (e46.py GM_ID, LSZ_ID and
/// the SHD identity).
pub const GM5_ID: [u8; 16] = [
    0x00, 0x10, 0xA0, 0x83, 0x45, 0x46, 0x07, 0x32, 0x06, 0x46, 0x13, 0x43, 0x18, 0x01, 0x45, 0x49,
];
pub const LSZ_ID: [u8; 16] = [
    0xD0, 0x10, 0xA0, 0x06, 0x93, 0x68, 0x32, 0x24, 0x35, 0x30, 0x14, 0x48, 0x03, 0x09, 0x36, 0xEE,
];
pub const SHD_ID: [u8; 16] = [
    0x08, 0x10, 0xA0, 0x86, 0x92, 0x87, 0x56, 0xB4, 0x04, 0x04, 0x78, 0x48, 0x03, 0x25, 0x19, 0xC6,
];

/// Pause before every body request, as e46.py keeps.
const PACE: Duration = Duration::from_millis(150);
/// Reply deadline for body requests.
const REPLY: Duration = Duration::from_millis(550);
/// How often a held window or sunroof input is renewed.
const RENEW: Duration = Duration::from_millis(1400);

// ---- cancellation ----

/// Whether an operation should stop. Stop, Escape, the window losing focus
/// and closing the window all set it.
pub trait Cancel {
    fn stopped(&self) -> bool;

    /// Waits up to `d`, returning early (true) once stopped.
    fn wait(&self, d: Duration) -> bool {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if self.stopped() {
                return true;
            }
            sleep((until - Instant::now()).min(Duration::from_millis(20)));
        }
        self.stopped()
    }
}

/// A shared stop flag, set from the UI thread.
#[derive(Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Cancel for StopFlag {
    fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Never stops (for operations e46.py runs to completion).
pub struct Never;
impl Cancel for Never {
    fn stopped(&self) -> bool {
        false
    }
}

/// Stops at a deadline as well (the timed lighting demo).
struct Until<'a> {
    inner: &'a dyn Cancel,
    deadline: Instant,
}
impl Cancel for Until<'_> {
    fn stopped(&self) -> bool {
        self.inner.stopped() || Instant::now() >= self.deadline
    }
}

/// Bit `n` of a status block, least significant bit first in each byte.
pub fn flag(data: &[u8], n: usize) -> bool {
    data.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

// ---- tables ----

/// GM5 inputs for one pane: (name, open switch, motor down, motor up,
/// closed flag). The close switch is `open switch + 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Driver,
    Passenger,
    RearDriver,
    RearPassenger,
}

pub const PANES: [Pane; 4] = [
    Pane::Driver,
    Pane::Passenger,
    Pane::RearDriver,
    Pane::RearPassenger,
];

impl Pane {
    pub fn table(self) -> (&'static str, u8, usize, usize, usize) {
        match self {
            Pane::Driver => ("Driver front", 10, 82, 83, 124),
            Pane::Passenger => ("Passenger front", 12, 84, 85, 125),
            Pane::RearDriver => ("Driver rear", 32, 65, 66, 126),
            Pane::RearPassenger => ("Passenger rear", 34, 68, 67, 127),
        }
    }
    pub fn name(self) -> &'static str {
        self.table().0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Open,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowTarget {
    One(Pane),
    All,
    /// All windows, then the sunroof.
    Everything,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoorAction {
    Status,
    Lock,
    Unlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Front wipers: the stalk input for up to 10 s.
    Wipe,
    /// One short wash request (0.5 s).
    Wash,
}

impl Screen {
    fn cell_and_time(self) -> (u8, Duration) {
        match self {
            Screen::Wipe => (43, Duration::from_secs(10)),
            Screen::Wash => (42, Duration::from_millis(500)),
        }
    }
}

/// E46 LSZ STEUERN_IO output bytes 4..6 per lamp group; `None` is the
/// interior light, driven through GM5 input 96.
pub const LAMPS: [(&str, Option<[u8; 3]>); 11] = [
    ("Parking lights", Some([0x02, 0x48, 0x08])),
    ("Low beams", Some([0x00, 0x06, 0x00])),
    ("High beams", Some([0x00, 0x30, 0x00])),
    ("Front fog lights", Some([0x00, 0x00, 0x01])),
    ("Rear fog lights", Some([0x00, 0x00, 0x10])),
    ("Left indicators", Some([0x20, 0x00, 0x24])),
    ("Right indicators", Some([0xC0, 0x00, 0x80])),
    ("Hazards", Some([0xE0, 0x00, 0xA4])),
    ("Brake lights", Some([0x19, 0x00, 0x00])),
    ("Number plate", Some([0x00, 0x00, 0x02])),
    ("Interior lights", None),
];

/// This LSZ reports the visually verified low-beam command on different bits.
fn lamp_feedback(name: &str, request: [u8; 3]) -> [u8; 3] {
    if name == "Low beams" {
        [0x00, 0x30, 0x00]
    } else {
        request
    }
}

fn blinking(name: &str) -> bool {
    matches!(name, "Left indicators" | "Right indicators" | "Hazards")
}

pub fn lamp(name: &str) -> Option<Option<[u8; 3]>> {
    LAMPS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    Secured,
    Locked,
    SelectivelyUnlocked,
    Unlocked,
}

impl LockState {
    pub fn label(self) -> &'static str {
        match self {
            LockState::Secured => "Secured",
            LockState::Locked => "Locked",
            LockState::SelectivelyUnlocked => "Selectively unlocked",
            LockState::Unlocked => "Unlocked",
        }
    }
}

/// Estimated charge from a resting 12 V lead-acid chart (GM5 reports tenths).
pub fn battery_label(v: f32) -> String {
    const CHART: [(f32, f32); 5] = [
        (11.80, 0.0),
        (12.09, 25.0),
        (12.39, 50.0),
        (12.64, 75.0),
        (12.88, 100.0),
    ];
    let prefix = format!("{v:.1} V  ·  ");
    if v >= 13.0 {
        return prefix + "Est. unavailable";
    }
    if v < 11.8 {
        return prefix + "Below chart";
    }
    for w in CHART.windows(2) {
        let ((lo, a), (hi, b)) = (w[0], w[1]);
        if v <= hi {
            let est = a + (b - a) * (v - lo) / (hi - lo);
            return prefix + &format!("≈{}%", 5 * (est / 5.0).round() as i32);
        }
    }
    prefix + "≈100%"
}

pub fn roof_position(data: &[u8]) -> u16 {
    u16::from_be_bytes([data[5], data[6]])
}

pub fn describe_roof(data: &[u8]) -> String {
    let pos = roof_position(data);
    let label = if pos == 0xD87 {
        "Open reference"
    } else if (0x8C2..=0x8C5).contains(&pos) {
        "Closed range"
    } else if pos > 0x8C5 {
        "Slide position"
    } else {
        "Outside slide range"
    };
    format!("{label} • {pos:04X}")
}

// ---- the controller ----

pub struct Body<'a, P: Port> {
    link: &'a mut Link<P>,
    log: &'a mut dyn FnMut(&str),
}

impl<'a, P: Port> Body<'a, P> {
    pub fn new(link: &'a mut Link<P>, log: &'a mut dyn FnMut(&str)) -> Self {
        Body { link, log }
    }

    /// One DS2 request to a body module, as e46.py's body_request: a pause,
    /// then the request unless `held` says stop (None is returned). Anything
    /// but status A0 is an error. Returns the whole reply telegram.
    fn request(
        &mut self,
        addr: u8,
        data: &[u8],
        held: Option<&dyn Cancel>,
    ) -> Result<Option<Vec<u8>>> {
        sleep(PACE);
        if held.is_some_and(|h| h.stopped()) {
            return Ok(None);
        }
        let req = build(addr, data)?;
        let reply = self
            .link
            .transfer_timeout(addr, data, REPLY)
            .map_err(|e| anyhow!("no valid reply from module {addr:02X}: {e:#}"))?;
        (self.log)(&format!("TX  {}   RX  {}", hex(&req), hex(reply.bytes())));
        if reply.status() != Status::Ok {
            bail!(
                "Module {addr:02X} declined request • status {}",
                hex(&reply.bytes()[2..])
            );
        }
        Ok(Some(reply.bytes().to_vec()))
    }

    fn ask(&mut self, addr: u8, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self.request(addr, data, None)?.expect("not cancellable"))
    }

    /// The status block (reply without header, status and checksum).
    fn block(&mut self, addr: u8, data: &[u8], len: usize, what: &str) -> Result<Vec<u8>> {
        let r = self.ask(addr, data)?;
        let body = r[3..r.len() - 1].to_vec();
        ensure!(body.len() == len, "{what}");
        Ok(body)
    }

    fn press(&mut self, addr: u8, cell: u8, held: Option<&dyn Cancel>) -> Result<bool> {
        Ok(self.request(addr, &[0x0C, cell, 1], held)?.is_some())
    }

    fn release(&mut self, addr: u8, cell: u8) -> Result<()> {
        self.request(addr, &[0x0C, cell, 0], None)
            .map(|_| ())
            .map_err(|e| e.context("Switch release unconfirmed. Check vehicle immediately."))
    }

    /// Releases after a step that failed; a failed release is the more
    /// urgent error and wins, as in e46.py.
    fn release_then<T>(&mut self, addr: u8, cell: u8, result: Result<T>) -> Result<T> {
        let rel = self.release(addr, cell);
        match (result, rel) {
            (_, Err(r)) => Err(r),
            (r, Ok(())) => r,
        }
    }

    /// Checks the GM5 is the original car's.
    pub fn verify_gm5(&mut self) -> Result<()> {
        let id = self.ask(GM5, &[0x00])?;
        ensure!(
            id == GM5_ID,
            "Different body module detected. Body controls disabled."
        );
        Ok(())
    }

    /// GM5 STATUS_ANALOG: KL30E supply in tenths of a volt.
    pub fn supply_volts(&mut self) -> Result<f32> {
        let data = self.block(GM5, &[0x0B, 0x01], 21, "Invalid GM5 supply reading")?;
        ensure!(data[0] != 0 && data[0] != 255, "Invalid GM5 supply reading");
        Ok(data[0] as f32 / 10.0)
    }

    pub fn gm5_status(&mut self) -> Result<Vec<u8>> {
        self.block(GM5, &[0x0B, 0x00], 29, "Unexpected GM5 status length")
    }

    pub fn lock_status(&mut self) -> Result<(LockState, Vec<u8>)> {
        let data = self.gm5_status()?;
        let state = if data[14] & 0x80 != 0 {
            LockState::Secured
        } else if data[14] & 0x40 != 0 {
            LockState::Locked
        } else if data[15] & 1 != 0 {
            LockState::SelectivelyUnlocked
        } else {
            LockState::Unlocked
        };
        (self.log)(&format!(
            "GM5 • {} • door contact mask {:01X}",
            state.label(),
            data[6] & 15
        ));
        Ok((state, data))
    }

    /// Central locking. Lock needs all doors closed and an unlocked car;
    /// one switch pulse, then the state is read again.
    pub fn doors(&mut self, action: DoorAction) -> Result<String> {
        self.verify_gm5()?;
        let (state, data) = self.lock_status()?;
        let cell = match action {
            DoorAction::Status => return Ok(format!("Central locking • {}", state.label())),
            DoorAction::Lock => {
                ensure!(data[6] & 15 == 0, "Close all doors first");
                if state != LockState::Unlocked {
                    return Ok(format!("No action • {}", state.label()));
                }
                52
            }
            DoorAction::Unlock => {
                if state == LockState::Unlocked {
                    return Ok("Already unlocked".into());
                }
                53
            }
        };
        // e46.py switch_pulse: press, then release whatever happened.
        let pressed = self.press(GM5, cell, None);
        let pressed = self.release_then(GM5, cell, pressed)?;
        if !pressed {
            return Ok("Cancelled".into());
        }
        sleep(Duration::from_millis(650));
        let (actual, _) = self.lock_status()?;
        Ok(format!(
            "Central locking • {}{}",
            actual.label(),
            if actual == state { " (unchanged)" } else { "" }
        ))
    }

    /// Windows: one pane, all four, or all four then the sunroof.
    pub fn windows(&mut self, target: WindowTarget, op: Op, stop: &dyn Cancel) -> Result<String> {
        self.verify_gm5()?;
        if stop.stopped() {
            return Ok("Cancelled".into());
        }
        let panes: Vec<Pane> = match target {
            WindowTarget::One(p) => vec![p],
            _ => PANES.to_vec(),
        };
        let (mut uncertain, mut verify) = (Vec::new(), Vec::new());
        for p in panes {
            if stop.stopped() {
                return Ok("Stopped".into());
            }
            match self.window_travel(p, op, stop)? {
                None => verify.push(p.name()),
                Some(false) => uncertain.push(p.name()),
                Some(true) => {}
            }
        }
        if stop.stopped() {
            return Ok("Stopped".into());
        }
        let mut summary = if op == Op::Open {
            "Check window openings".to_string()
        } else {
            "Window closed flags confirmed".to_string()
        };
        if !verify.is_empty() {
            summary = format!("Motor stopped • verify closure: {}", verify.join(", "));
        }
        if !uncertain.is_empty() {
            summary = format!(
                "No motion detected • {}{}",
                uncertain.join(", "),
                if verify.is_empty() {
                    String::new()
                } else {
                    format!(" • verify closure: {}", verify.join(", "))
                }
            );
        }
        if target == WindowTarget::Everything && !stop.stopped() {
            (self.log)(&summary);
            let roof = self.roof(Some(op), stop)?;
            return Ok(format!("{summary} • {roof}"));
        }
        Ok(summary)
    }

    /// One pane, e46.py window_travel. Some(true): moved as asked;
    /// Some(false): no motion or cancelled; None: moved, position unverified.
    pub fn window_travel(&mut self, pane: Pane, op: Op, stop: &dyn Cancel) -> Result<Option<bool>> {
        let (name, base, down, up, limit) = pane.table();
        let base_n = base as usize;
        let opening = op == Op::Open;
        let switch = base + if opening { 0 } else { 1 };
        let (expected, opposite) = if opening { (down, up) } else { (up, down) };
        let current = self.block(GM5, &[0x0B, 0x00], 29, "Invalid window status")?;
        // The passenger closed flag stayed high during a confirmed open/close.
        let reliable = pane != Pane::Passenger;
        if reliable && !opening && flag(&current, limit) {
            (self.log)(&format!("{name} • already closed"));
            return Ok(Some(true));
        }
        if [down, up, base_n, base_n + 1]
            .iter()
            .any(|&i| flag(&current, i))
        {
            bail!("{name} • window already active");
        }
        (self.log)(&format!(
            "{name} • {}",
            if opening { "opening" } else { "closing" }
        ));

        let pressed = self.press(GM5, switch, Some(stop));
        let pressed = match pressed {
            Ok(p) => p,
            Err(e) => return self.release_then(GM5, switch, Err(e)),
        };
        if !pressed {
            return Ok(Some(false));
        }
        let travel = self.window_loop(pane, op, switch, expected, opposite, stop);
        let (active, timed_out) = self.release_then(GM5, switch, travel)?;

        if stop.stopped() {
            return Ok(Some(false));
        }
        sleep(Duration::from_millis(250));
        let mut fin = self.block(GM5, &[0x0B, 0x00], 29, "Invalid window status")?;
        if timed_out && (flag(&fin, expected) || (reliable && !opening && !flag(&fin, limit))) {
            sleep(Duration::from_millis(400));
            fin = self.block(GM5, &[0x0B, 0x00], 29, "Invalid window status")?;
        }
        let quiet = |d: &[u8], extra: &[usize]| {
            [up, down, base_n, base_n + 1]
                .iter()
                .chain(extra)
                .all(|&i| !flag(d, i))
        };
        // A rear motor may report active until the virtual switch is released.
        if timed_out && opening && active && quiet(&fin, &[limit]) {
            (self.log)(&format!(
                "{name} • stopped on release at travel limit, verify opening"
            ));
            return Ok(Some(true));
        }
        if timed_out
            && pane == Pane::RearPassenger
            && !opening
            && active
            && !flag(&fin, limit)
            && quiet(&fin, &[])
        {
            (self.log)(&format!(
                "{name} • stopped after switch release at 8 s, visually verify closure"
            ));
            return Ok(None);
        }
        if timed_out && !(reliable && !opening && flag(&fin, limit)) {
            bail!("{name} • timed out, check glass");
        }
        if flag(&fin, up) || flag(&fin, down) {
            bail!("{name} • still moving");
        }
        if !opening && active && (!reliable || !flag(&fin, limit)) {
            if flag(&fin, base_n) || flag(&fin, base_n + 1) {
                bail!("{name} • switch still active");
            }
            (self.log)(&format!("{name} • motor stopped, visually verify closure"));
            return Ok(None);
        }
        if !reliable {
            (self.log)(&format!(
                "{name} • {}",
                if active {
                    "motor stopped, check glass"
                } else {
                    "no motor activity detected"
                }
            ));
            return Ok(Some(active));
        }
        if flag(&fin, limit) == opening {
            bail!("{name} • requested position not confirmed");
        }
        (self.log)(&format!(
            "{name} • {}",
            if opening {
                "motor stopped, check opening"
            } else {
                "closed flag set"
            }
        ));
        Ok(Some(active || !opening))
    }

    /// The watched part of window_travel; returns (motor seen, timed out).
    fn window_loop(
        &mut self,
        pane: Pane,
        op: Op,
        switch: u8,
        expected: usize,
        opposite: usize,
        stop: &dyn Cancel,
    ) -> Result<(bool, bool)> {
        let (name, base, _, _, limit) = pane.table();
        let opening = op == Op::Open;
        let reliable = pane != Pane::Passenger;
        let (mut active, mut timed_out) = (false, false);
        let start = Instant::now();
        let mut renewed = start;
        while !stop.stopped() {
            let data = self.block(GM5, &[0x0B, 0x00], 29, "Invalid window status")?;
            let now = Instant::now();
            let other = base as usize + usize::from(opening);
            if flag(&data, opposite) || (flag(&data, other) && !flag(&data, switch as usize)) {
                bail!("{name} • opposite direction detected");
            }
            if reliable && !opening && flag(&data, limit) {
                break;
            }
            if now - start >= Duration::from_secs(8) {
                timed_out = true;
                break;
            }
            if !flag(&data, expected) {
                if active || now - start >= Duration::from_millis(650) {
                    break;
                }
                continue;
            }
            active = true;
            if now - renewed >= RENEW {
                if !self.press(GM5, switch, Some(stop))? {
                    break;
                }
                renewed = Instant::now();
            }
        }
        Ok((active, timed_out))
    }

    fn read_roof(&mut self) -> Result<Vec<u8>> {
        let snap = self.block(SHD, &[0x0B], 8, "Unrecognized sunroof data")?;
        (self.log)(&format!("SHD status • {}", hex(&snap)));
        Ok(snap)
    }

    /// Sunroof status (`op` None) or travel to open or closed.
    pub fn roof(&mut self, op: Option<Op>, stop: &dyn Cancel) -> Result<String> {
        self.verify_gm5()?;
        let id = self.ask(SHD, &[0x00])?;
        ensure!(id.len() >= 8, "Missing sunroof identification");
        let before = self.read_roof()?;
        let Some(op) = op else {
            return Ok(describe_roof(&before));
        };
        ensure!(id == SHD_ID, "Unexpected SHD identity");
        self.roof_travel(op, &before, stop)
    }

    /// e46.py travel: one switch activation per request, never restarted
    /// after no movement.
    fn roof_travel(&mut self, op: Op, before: &[u8], stop: &dyn Cancel) -> Result<String> {
        let opening = op == Op::Open;
        let cell = if opening { 4 } else { 2 };
        let mut previous = roof_position(before);
        if stop.stopped() {
            return Ok("Cancelled".into());
        }
        if opening && previous == 0xD87 {
            return Ok("Already at open reference".into());
        }
        if previous < 0x8C2 || previous == 0xFFFF {
            return Ok("Outside known slide range • use physical switch".into());
        }
        if !opening && previous <= 0x8C5 {
            return Ok("Already in closed range".into());
        }
        if before[0] & 0x15 != 0 || before[3] != 0 || before[2] & 0x80 == 0 {
            return Ok("Roof busy or uninitialized • use physical switch".into());
        }

        let pressed = match self.press(SHD, cell, Some(stop)) {
            Ok(p) => p,
            Err(e) => return self.release_then(SHD, cell, Err(e)),
        };
        if !pressed {
            return Ok("Cancelled".into());
        }
        let mut reason = "Travel time limit reached".to_string();
        let watched = (|| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut refreshed = Instant::now();
            while !stop.stopped() && Instant::now() < deadline {
                let data = self.read_roof()?;
                let pos = roof_position(&data);
                if stop.stopped() {
                    break;
                }
                if data[2] & 0x80 == 0 || data[0] & (if opening { 0x05 } else { 0x11 }) != 0 {
                    reason = "Input changed".into();
                    break;
                }
                let change = (pos as i32 - previous as i32) * if opening { 1 } else { -1 };
                if change < 0 || pos == 0xFFFF {
                    reason = "Unexpected position change".into();
                    break;
                }
                if !opening && pos <= 0x8C5 {
                    reason = "Closing stopped".into();
                    break;
                }
                if change == 0 {
                    reason = "Travel stopped • check position".into();
                    break;
                }
                // The SHD releases a diagnostic switch after about 2.7 s.
                // Renew only while the module still reports the movement.
                if refreshed.elapsed() >= RENEW {
                    if data[3] != if opening { 0x10 } else { 0x04 } {
                        reason = "Module ended movement".into();
                        break;
                    }
                    if !self.press(SHD, cell, Some(stop))? {
                        break;
                    }
                    refreshed = Instant::now();
                }
                previous = pos;
            }
            Ok(())
        })();
        self.release_then(SHD, cell, watched)?;
        if stop.stopped() {
            reason = "Stopped".into();
        }
        sleep(Duration::from_millis(350));
        let fin = self.read_roof()?;
        let pos = roof_position(&fin);
        if (!opening && (0x8C2..=0x8C5).contains(&pos)) || (opening && pos == 0xD87) {
            return Ok(describe_roof(&fin));
        }
        Ok(format!("{reason} • {}", describe_roof(&fin)))
    }

    /// Front wipers (stalk input, up to 10 s) or one short wash request.
    pub fn windscreen(&mut self, action: Screen, stop: &dyn Cancel) -> Result<String> {
        self.verify_gm5()?;
        let (cell, duration) = action.cell_and_time();
        let before = self.block(GM5, &[0x0B, 0x00], 29, "Invalid GM5 wiper status")?;
        if [14, 42, 43, 73, 74, 98].iter().any(|&n| flag(&before, n)) {
            bail!("Wipers or washer active • check stalk and wait for blades to park");
        }
        if stop.stopped() {
            return Ok("Cancelled".into());
        }
        let wash = action == Screen::Wash;
        (self.log)(if wash {
            "Screen wash requested"
        } else {
            "Front wipers requested"
        });
        let start = Instant::now();
        let pressed = match self.press(GM5, cell, Some(stop)) {
            Ok(p) => p,
            Err(e) => return self.release_then(GM5, cell, Err(e)),
        };
        if !pressed {
            return Ok("Cancelled".into());
        }
        let mut observed = false;
        let watched = (|| -> Result<()> {
            while !stop.stopped() && start.elapsed() < duration {
                if wash {
                    sleep(Duration::from_millis(25));
                    continue;
                }
                let state = self.block(GM5, &[0x0B, 0x00], 29, "Invalid GM5 wiper status")?;
                if flag(&state, 14) || flag(&state, 42) {
                    break;
                }
                observed |= flag(&state, 73) || flag(&state, 74);
                if !flag(&state, cell as usize) {
                    break;
                }
                sleep(Duration::from_millis(50));
            }
            Ok(())
        })();
        self.release_then(GM5, cell, watched)?;
        let fin = self.block(GM5, &[0x0B, 0x00], 29, "Invalid GM5 wiper status")?;
        if flag(&fin, cell as usize) {
            bail!("Stalk input still active • check vehicle immediately");
        }
        if stop.stopped() {
            return Ok("Stopped • check blade position".into());
        }
        if wash {
            return Ok("Wash request released • check spray and blades".into());
        }
        Ok(format!(
            "{} • switch released",
            if observed {
                "Wiper activity detected"
            } else {
                "Wiper activity unconfirmed"
            }
        ))
    }

    fn exterior(&mut self) -> Result<Vec<u8>> {
        self.block(LSZ, &[0x0B], 32, "Unexpected LSZ status length")
    }

    /// Lamp test: one group (10 s, or 10 flashes) or "Demo" (every group in
    /// turn). With `preview`, nothing is sent to the car. `deadline` repeats
    /// the demo until then. `show(name, index, total, on)` follows each step.
    pub fn lights(
        &mut self,
        selection: &str,
        stop: &dyn Cancel,
        show: &mut dyn FnMut(&str, usize, usize, bool),
        preview: bool,
        deadline: Option<Instant>,
    ) -> Result<String> {
        let Some(deadline) = deadline.filter(|_| selection == "Demo") else {
            return self.light_cycle(selection, stop, show, preview);
        };
        let clock = Until {
            inner: stop,
            deadline,
        };
        let mut lap = 0;
        while !clock.stopped() {
            lap += 1;
            (self.log)(&format!("Demo cycle {lap}"));
            self.light_cycle(selection, &clock, show, preview)?;
        }
        Ok(format!(
            "{}{}",
            if stop.stopped() {
                "Stopped"
            } else {
                "Timer finished"
            },
            if preview {
                " • preview only"
            } else {
                " • verify lamps visually"
            }
        ))
    }

    fn light_cycle(
        &mut self,
        selection: &str,
        stop: &dyn Cancel,
        show: &mut dyn FnMut(&str, usize, usize, bool),
        preview: bool,
    ) -> Result<String> {
        let mut steps: Vec<&str> = if selection == "Demo" {
            LAMPS.iter().map(|(n, _)| *n).collect()
        } else {
            vec![selection]
        };
        ensure!(steps.iter().all(|n| lamp(n).is_some()), "Unknown light");
        let mut neutral = vec![0u8; 32];
        if !preview {
            ensure!(
                self.ask(GM5, &[0x00])? == GM5_ID,
                "Unrecognized body module"
            );
            if steps.iter().any(|n| lamp(n).flatten().is_some()) {
                ensure!(
                    self.ask(LSZ, &[0x00])? == LSZ_ID,
                    "Unexpected lighting module"
                );
                let base = self.exterior()?;
                if base[4..7].iter().any(|&b| b != 0)
                    || base[0] & 0x20 != 0
                    || base[1] & 0x1F != 0
                    || !(base[2..4] == [0xFF, 0xFF] || base[2..4] == [0xFE, 0xFE])
                {
                    bail!("Exterior lamps or switches active. Park, turn lights off and release the brake pedal.");
                }
                // Keep analog values; stalk inputs neutral and output masks clear.
                neutral = base;
                neutral[..9]
                    .copy_from_slice(&[0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00]);
                neutral[15..17].copy_from_slice(&[0xFF, 0xFF]);
            }
            if steps.contains(&"Interior lights") {
                let data = self.block(GM5, &[0x0B, 0x00], 29, "Unexpected body status")?;
                if data[12] & 1 != 0 {
                    ensure!(
                        steps.len() > 1,
                        "Interior lights already on. Close doors and let them fade first."
                    );
                    steps.retain(|n| *n != "Interior lights");
                    (self.log)("Interior already on • skipped");
                }
            }
        }
        let total = steps.len();
        for (index, name) in steps.iter().enumerate().map(|(i, n)| (i + 1, *n)) {
            if stop.stopped() {
                break;
            }
            let flash = blinking(name);
            let count = if flash {
                if total > 1 {
                    3
                } else {
                    10
                }
            } else {
                1
            };
            let outputs = lamp(name).flatten();
            for _ in 0..count {
                if stop.stopped() {
                    break;
                }
                let on = self.lamp_output(name, outputs, &neutral, true, stop, preview);
                let activated = match on {
                    Ok(a) => a,
                    Err(e) => {
                        let off = self.lamp_output(name, outputs, &neutral, false, stop, preview);
                        show(name, index, total, false);
                        off.map_err(|r| {
                            r.context(
                                "Release unconfirmed. Check lights and switches before driving.",
                            )
                        })?;
                        return Err(e);
                    }
                };
                if !activated {
                    show(name, index, total, false);
                    break;
                }
                show(name, index, total, true);
                let held = (|| -> Result<()> {
                    let mut hold = if flash {
                        Duration::from_millis(420)
                    } else if total > 1 {
                        Duration::from_secs(2)
                    } else {
                        Duration::from_secs(10)
                    };
                    if let (false, false, Some(req)) = (preview, flash, outputs) {
                        let end = Instant::now() + hold;
                        if !stop.wait(Duration::from_millis(300)) {
                            let actual = self.exterior()?;
                            let actual = [actual[4], actual[5], actual[6]];
                            (self.log)(&format!(
                                "{name} • requested {} • reported {}",
                                hex(&req),
                                hex(&actual)
                            ));
                            if actual != lamp_feedback(name, req) {
                                bail!("{name} • output not confirmed by lighting module");
                            }
                        }
                        hold = end.saturating_duration_since(Instant::now());
                    }
                    stop.wait(hold);
                    Ok(())
                })();
                let off = self.lamp_output(name, outputs, &neutral, false, stop, preview);
                show(name, index, total, false);
                off.map_err(|r| {
                    r.context("Release unconfirmed. Check lights and switches before driving.")
                })?;
                held?;
                if stop.wait(Duration::from_millis(if flash { 350 } else { 450 })) {
                    break;
                }
            }
            if !preview && !stop.stopped() && outputs.is_some() {
                let ext = self.exterior()?;
                if ext[4..7].iter().any(|&b| b != 0) {
                    bail!("Exterior outputs still active. Check the lights before continuing.");
                }
            }
        }
        Ok(format!(
            "{}{}",
            if stop.stopped() {
                "Stopped"
            } else {
                "Finished"
            },
            if preview {
                " • preview only"
            } else {
                " • verify lamps visually"
            }
        ))
    }

    /// Switches one lamp group. Returns false when a switch-on was cancelled.
    fn lamp_output(
        &mut self,
        name: &str,
        outputs: Option<[u8; 3]>,
        neutral: &[u8],
        on: bool,
        stop: &dyn Cancel,
        preview: bool,
    ) -> Result<bool> {
        if preview {
            return Ok(true);
        }
        let held: Option<&dyn Cancel> = if on { Some(stop) } else { None };
        debug_assert!(lamp(name).is_some());
        match outputs {
            None => Ok(self
                .request(GM5, &[0x0C, 96, u8::from(on)], held)?
                .is_some()),
            Some(bytes) => {
                let mut packet = vec![0x0C];
                packet.extend_from_slice(neutral);
                if on {
                    packet[5..8].copy_from_slice(&bytes);
                }
                Ok(self.request(LSZ, &packet, held)?.is_some())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_chart() {
        assert_eq!(battery_label(12.6), "12.6 V  ·  ≈70%");
        assert_eq!(battery_label(11.5), "11.5 V  ·  Below chart");
        assert_eq!(battery_label(13.2), "13.2 V  ·  Est. unavailable");
        assert_eq!(battery_label(12.9), "12.9 V  ·  ≈100%");
    }

    #[test]
    fn roof_labels() {
        let mut d = [0u8; 8];
        d[5..7].copy_from_slice(&0x8C3u16.to_be_bytes());
        assert_eq!(describe_roof(&d), "Closed range • 08C3");
        d[5..7].copy_from_slice(&0xD87u16.to_be_bytes());
        assert_eq!(describe_roof(&d), "Open reference • 0D87");
    }

    #[test]
    fn flags_are_lsb_first() {
        let mut d = [0u8; 29];
        d[15] = 0x10;
        assert!(flag(&d, 124));
        assert!(!flag(&d, 125));
        assert!(!flag(&d, 500));
    }

    #[test]
    fn identity_telegrams_are_valid_frames() {
        for id in [GM5_ID, LSZ_ID, SHD_ID] {
            assert_eq!(id[1] as usize, id.len());
            assert_eq!(crate::frame::checksum(&id), 0, "{}", hex(&id));
        }
    }
}
