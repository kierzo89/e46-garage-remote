//! The background thread that owns the K-line connection. The UI sends it
//! jobs and draws from the events it sends back, so the window stays
//! responsive while a read, a write or a movement runs.

use crate::protect::Inhibitor;
use anyhow::{anyhow, bail, Context, Result};
use ms4x_ds2::body::{self, Body, DoorAction, Op, Screen, StopFlag, WindowTarget};
use ms4x_ds2::dump::{check_image, read_flash_cancellable, Finding, Level};
use ms4x_ds2::ecu::{parse_ident, profile, Family, DME_ADDRESS};
use ms4x_ds2::flash::{Callbacks, WriteState};
use ms4x_ds2::frame::hex;
use ms4x_ds2::guard::{Interrupted, WriteGuard};
use ms4x_ds2::link::{Link, LinkOptions, Port};
use ms4x_ds2::sim::SimPort;
use ms4x_ds2::store::{Kind, Meta, Store};
use ms4x_ds2::writeflow::{self, Prepared};
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

/// A serial cable or the built-in simulated car.
pub enum AnyPort {
    Serial(Box<dyn SerialPort>),
    Sim(Box<SimPort>),
}

impl Read for AnyPort {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            AnyPort::Serial(p) => p.read(buf),
            AnyPort::Sim(p) => p.read(buf),
        }
    }
}

impl Write for AnyPort {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            AnyPort::Serial(p) => p.write(buf),
            AnyPort::Sim(p) => p.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            AnyPort::Serial(p) => p.flush(),
            AnyPort::Sim(p) => p.flush(),
        }
    }
}

impl Port for AnyPort {
    fn set_read_timeout(&mut self, t: Duration) -> io::Result<()> {
        match self {
            AnyPort::Serial(p) => p.set_read_timeout(t),
            AnyPort::Sim(p) => p.set_read_timeout(t),
        }
    }
    fn discard_input(&mut self) -> io::Result<()> {
        match self {
            AnyPort::Serial(p) => p.discard_input(),
            AnyPort::Sim(p) => p.discard_input(),
        }
    }
    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        match self {
            AnyPort::Serial(p) => p.set_baud(baud),
            AnyPort::Sim(p) => p.set_baud(baud),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conn {
    Serial(String),
    Simulator,
}

impl Conn {
    pub fn label(&self) -> String {
        match self {
            Conn::Serial(p) => p.clone(),
            Conn::Simulator => "Simulator (no car)".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum WriteSource {
    Dump(String),
    File(PathBuf),
}

#[derive(Clone, Debug)]
pub enum Job {
    Connect(Conn, bool),
    SetVin(String),
    Disconnect,
    Scan,
    Ident(Family),
    Dtc(Family),
    Read {
        family: Family,
        region: String,
        verify: bool,
        fast: bool,
        note: String,
    },
    PrepareWrite {
        family: Family,
        source: WriteSource,
        force: bool,
        fast: bool,
    },
    CommitWrite,
    CancelWrite,
    Voltage,
    Doors(DoorAction),
    Windows(WindowTarget, Op),
    Roof(Option<Op>),
    Screen(Screen),
    Lights {
        selection: String,
        preview: bool,
        minutes: Option<u32>,
    },
}

/// What a running job is, for close protection and the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    /// Talking to the car, safe to cancel (scan, ident, read, prepare).
    Reading,
    /// Moving glass, roof, wipers or switching lights: Stop releases.
    Body,
    /// Writing to a module's flash: must not be interrupted.
    Writing,
}

#[derive(Clone, Debug)]
pub struct ModuleInfo {
    pub name: String,
    pub address: u8,
    /// Short summary of the ident, or None when nothing answered.
    pub answer: Option<String>,
    /// The whole ident reply, hex.
    pub raw: String,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct WriteSummary {
    pub module: String,
    pub part: String,
    pub source: String,
    pub n_diff: usize,
    pub first_diffs: String,
    pub backup: String,
    pub checks: Vec<String>,
    pub unchanged: bool,
}

pub enum Event {
    Connected(String),
    Vin(String, String),
    Disconnected,
    Log(String),
    Activity(Activity, String),
    Progress {
        label: String,
        done: u64,
        total: u64,
    },
    Lamp {
        name: String,
        index: usize,
        total: usize,
        on: bool,
    },
    Modules(Vec<ModuleInfo>),
    Voltage(Option<f32>),
    DumpsChanged,
    WriteReady(WriteSummary),
    /// A terminating signal (logout, shutdown, kill) arrived during a write
    /// and was held: close once the write has finished.
    ExitAfterWrite,
    Done {
        ok: bool,
        message: String,
    },
}

pub struct Worker {
    events: Sender<Event>,
    repaint: Box<dyn Fn() + Send>,
    link: Option<Link<AnyPort>>,
    source: String,
    vin: String,
    vin_source: String,
    store: Store,
    stop: StopFlag,
    prepared: Option<(Prepared, bool)>,
}

fn open_serial(path: &str) -> Result<AnyPort> {
    let mut port = serialport::new(path, 9600)
        .data_bits(DataBits::Eight)
        .parity(Parity::Even)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(100))
        .open()
        .with_context(|| format!("opening {path} (is your user in the dialout group?)"))?;
    let _ = port.write_data_terminal_ready(true);
    let _ = port.write_request_to_send(true);
    Ok(AnyPort::Serial(port))
}

fn summary_line(f: &Finding) -> String {
    let tag = match f.level {
        Level::Pass => "ok  ",
        Level::Info => "info",
        Level::Warn => "WARN",
        Level::Fail => "FAIL",
    };
    format!("{tag} {}", f.what)
}

pub fn spawn(
    store: Store,
    stop: StopFlag,
    events: Sender<Event>,
    jobs: Receiver<Job>,
    repaint: Box<dyn Fn() + Send>,
) {
    std::thread::Builder::new()
        .name("k-line".into())
        .spawn(move || {
            let mut w = Worker {
                events,
                repaint,
                link: None,
                source: String::new(),
                vin: String::new(),
                vin_source: String::new(),
                store,
                stop,
                prepared: None,
            };
            for job in jobs {
                w.run(job);
            }
        })
        .expect("starting the worker thread");
}

impl Worker {
    fn send(&self, e: Event) {
        let _ = self.events.send(e);
        (self.repaint)();
    }

    fn log(&self, s: impl Into<String>) {
        self.send(Event::Log(s.into()));
    }

    fn link(&mut self) -> Result<&mut Link<AnyPort>> {
        self.link.as_mut().ok_or_else(|| {
            anyhow!("not connected: choose the cable or the simulator and press Connect")
        })
    }

    fn run(&mut self, job: Job) {
        self.stop.reset();
        let (activity, what) = match &job {
            Job::CommitWrite => (Activity::Writing, "Writing calibration".to_string()),
            Job::Doors(_)
            | Job::Windows(..)
            | Job::Roof(Some(_))
            | Job::Screen(_)
            | Job::Lights { .. } => (Activity::Body, describe(&job)),
            _ => (Activity::Reading, describe(&job)),
        };
        self.send(Event::Activity(activity, what.clone()));
        let started = Instant::now();
        let result = self.dispatch(job);
        let (ok, message) = match result {
            Ok(m) => (true, m),
            Err(e) => (false, format!("{e:#}")),
        };
        self.log(format!(
            "{} {what}: {message} ({:.1} s)",
            if ok { "OK" } else { "FAILED" },
            started.elapsed().as_secs_f32()
        ));
        self.send(Event::Activity(Activity::Idle, String::new()));
        self.send(Event::Done { ok, message });
    }

    fn dispatch(&mut self, job: Job) -> Result<String> {
        match job {
            Job::Connect(conn, lookup) => self.connect(conn, lookup),
            Job::SetVin(v) => {
                if self.link.is_none()
                    || self.source == Conn::Simulator.label()
                    || self.vin_source == "OBD"
                    || (!v.is_empty() && !crate::vin::valid(&v))
                {
                    bail!("Invalid VIN or connection")
                }
                self.vin = v;
                self.vin_source = if self.vin.is_empty() {
                    String::new()
                } else {
                    "Manual".into()
                };
                self.send(Event::Vin(self.vin.clone(), self.vin_source.clone()));
                Ok("Vehicle VIN updated for this connection".into())
            }
            Job::Disconnect => {
                self.vin.clear();
                self.vin_source.clear();
                self.link = None;
                self.prepared = None;
                self.send(Event::Disconnected);
                Ok("disconnected".into())
            }
            Job::Scan => self.scan(),
            Job::Ident(f) => self.ident(f),
            Job::Dtc(f) => self.dtc(f),
            Job::Read {
                family,
                region,
                verify,
                fast,
                note,
            } => self.read(family, &region, verify, fast, note),
            Job::PrepareWrite {
                family,
                source,
                force,
                fast,
            } => self.prepare_write(family, source, force, fast),
            Job::CommitWrite => self.commit_write(),
            Job::CancelWrite => {
                self.prepared = None;
                Ok("write cancelled; nothing was sent to the flash".into())
            }
            Job::Voltage => {
                let v = self.voltage();
                self.send(Event::Voltage(v));
                match v {
                    Some(v) => Ok(body::battery_label(v)),
                    None => Err(anyhow!(
                        "no reading: check ignition and the cable (GM5 at 0x00)"
                    )),
                }
            }
            Job::Doors(a) => self.body(|b, _| b.doors(a)),
            Job::Windows(t, op) => self.body(|b, stop| b.windows(t, op, stop)),
            Job::Roof(op) => self.body(|b, stop| b.roof(op, stop)),
            Job::Screen(s) => self.body(|b, stop| b.windscreen(s, stop)),
            Job::Lights {
                selection,
                preview,
                minutes,
            } => self.lights(&selection, preview, minutes),
        }
    }

    fn connect(&mut self, conn: Conn, lookup: bool) -> Result<String> {
        self.link = None;
        self.prepared = None;
        self.vin.clear();
        self.vin_source.clear();
        if let Conn::Serial(path) = &conn {
            if lookup {
                self.send(Event::Activity(
                    Activity::Reading,
                    "Reading VIN via OBD (up to 15 seconds)".into(),
                ));
                if let Some(v) = crate::vin::read(path) {
                    self.vin = v;
                    self.vin_source = "OBD".into();
                }
                self.send(Event::Activity(
                    Activity::Reading,
                    "Scanning modules".into(),
                ));
            }
        }
        let port = match &conn {
            Conn::Serial(path) => open_serial(path)?,
            Conn::Simulator => AnyPort::Sim(Box::new(SimPort::car())),
        };
        let gap = Duration::from_millis(30);
        self.link = Some(Link::new(
            port,
            LinkOptions {
                gap,
                ..LinkOptions::default()
            },
        ));
        self.source = conn.label();
        self.send(Event::Connected(conn.label()));
        self.send(Event::Vin(self.vin.clone(), self.vin_source.clone()));
        self.scan()
            .map(|s| format!("connected to {} • {s}", conn.label()))
    }

    /// Idents every module the app knows, briefly, and reports who answers.
    fn scan(&mut self) -> Result<String> {
        let link = self.link()?;
        let mut found = vec![];
        let targets: [(&str, u8); 7] = [
            ("DME (MS42/MS43)", 0x12),
            ("Gearbox (GS20/GS8.60)", 0x32),
            ("GM5 body module", 0x00),
            ("Sunroof (SHD)", 0x08),
            ("Lights (LSZ)", 0xD0),
            ("Instrument cluster (IKE)", 0x80),
            ("Stability control (DSC)", 0x56),
        ];
        for (name, address) in targets {
            let r = link.transfer_timeout(address, &[0x00], Duration::from_millis(400));
            let (answer, raw, note) = match r {
                Ok(reply) if reply.status() == ms4x_ds2::frame::Status::Ok => {
                    let id = parse_ident(reply.data());
                    let bytes = reply.bytes().to_vec();
                    let note = match address {
                        0x12 => match ms4x_ds2::ecu::dme_family_from_hw(&id.hw_nr) {
                            Some(f) => format!("{} (hardware no. {})", profile(f).label, id.hw_nr),
                            None => format!("hardware no. {}: type not known", id.hw_nr),
                        },
                        0x32 => {
                            if id.bmw_nr == "7522980" && id.hw_nr == "2H" {
                                "GS8.60.4 • 20C0 calibration and full flash backup (read only)"
                                    .into()
                            } else if profile(Family::Gs20)
                                .known_parts
                                .contains(&id.bmw_nr.as_str())
                            {
                                "GS20 part number: reads, writes and 125000 baud available".into()
                            } else {
                                "not a validated GS20 part: ident and fault memory only".into()
                            }
                        }
                        0x00 => {
                            if bytes == body::GM5_ID {
                                "matches the original car: body controls enabled".into()
                            } else {
                                "different GM5: body controls disabled".into()
                            }
                        }
                        0x08 if bytes == body::SHD_ID => "matches the original car".into(),
                        0xD0 if bytes == body::LSZ_ID => "matches the original car".into(),
                        0x08 | 0xD0 => "different module: its controls are disabled".into(),
                        _ => String::new(),
                    };
                    let summary = match address {
                        0x12 | 0x32 => format!("part {} • hw {}", id.bmw_nr, id.hw_nr),
                        _ => format!("{} bytes", bytes.len()),
                    };
                    (Some(summary), hex(&bytes), note)
                }
                Ok(reply) => (
                    None,
                    hex(reply.bytes()),
                    format!("answered {}", reply.status()),
                ),
                Err(_) => (None, String::new(), "no answer".into()),
            };
            found.push(ModuleInfo {
                name: name.into(),
                address,
                answer,
                raw,
                note,
            });
        }
        let n = found.iter().filter(|m| m.answer.is_some()).count();
        self.send(Event::Modules(found));
        Ok(format!("{n} module(s) answered"))
    }

    fn ident(&mut self, f: Family) -> Result<String> {
        let p = profile(f);
        let link = self.link()?;
        let reply = link.request(p.address, &[0x00])?;
        let id = parse_ident(reply.data());
        Ok(format!(
            "{} ident: part {} • hardware {} • {} • raw {}",
            p.label,
            id.bmw_nr,
            id.hw_nr,
            id.rest,
            hex(reply.bytes())
        ))
    }

    fn dtc(&mut self, f: Family) -> Result<String> {
        let p = profile(f);
        let link = self.link()?;
        let reply = link.request(p.address, &[0x04])?;
        let data = reply.data();
        Ok(format!(
            "{} fault memory: {} byte(s): {} (raw, decode against the module's fault table)",
            p.label,
            data.len(),
            if data.is_empty() {
                "(empty)".into()
            } else {
                hex(data)
            }
        ))
    }

    fn read(
        &mut self,
        family: Family,
        region: &str,
        verify: bool,
        fast: bool,
        note: String,
    ) -> Result<String> {
        let p = profile(family);
        let r = p
            .region(region)
            .with_context(|| format!("{} has no region {region}", p.label))?;
        let verify = verify || family == Family::Gs8604;
        let (start, len) = (r.start, r.len);
        let source = self.source.clone();
        let events = self.events.clone();
        let stop = self.stop.clone();
        let link = self.link()?;
        let reply = link.request(p.address, &[0x00]).context("reading ident")?;
        let id = parse_ident(reply.data());
        let ident_hex = hex(reply.bytes());
        if p.address == DME_ADDRESS {
            if let Some(got) = ms4x_ds2::ecu::dme_family_from_hw(&id.hw_nr) {
                if got != family {
                    bail!(
                        "the DME identifies as {}, not {}",
                        profile(got).label,
                        p.label
                    );
                }
            }
        }
        if fast && p.fast_baud.is_some() && !p.known_parts.contains(&id.bmw_nr.as_str()) {
            bail!(
                "fast transfers are only sent to validated {} part numbers; this one is {}",
                p.label,
                id.bmw_nr
            );
        }
        let mut note_fn = |m: &str| {
            let _ = events.send(Event::Log(m.to_string()));
        };
        let image = writeflow::with_fast(link, p, fast, &mut note_fn, |link| {
            let send_progress = |label: &str, done: u32| {
                let _ = events.send(Event::Progress {
                    label: label.into(),
                    done: done as u64,
                    total: len as u64,
                });
            };
            let cancelled = || ms4x_ds2::body::Cancel::stopped(&stop);
            let image = read_flash_cancellable(
                link,
                p,
                start,
                len,
                |d| send_progress("Reading", d),
                &cancelled,
            )?;
            if verify {
                let again = read_flash_cancellable(
                    link,
                    p,
                    start,
                    len,
                    |d| send_progress("Verifying", d),
                    &cancelled,
                )?;
                let (n, first) = writeflow::first_diffs(&image, &again, start);
                if n > 0 {
                    bail!("the two reads differ in {n} byte(s), first at {first}; the link is unreliable, nothing was saved");
                }
            }
            Ok(image)
        })?;
        let findings = check_image(p, start, &image);
        let checks: Vec<String> = findings.iter().map(summary_line).collect();
        let failed = findings.iter().any(|f| f.level == Level::Fail);
        if failed && family == Family::Gs8604 {
            bail!(
                "GS8.60.4 validation failed. Nothing saved. {}",
                checks.join(", ")
            );
        }
        let dump = self.store.save(
            &image,
            Meta {
                ecu: p.name().into(),
                region: region.into(),
                start,
                kind: Kind::Read,
                vin: self.vin.clone(),
                vin_source: self.vin_source.clone(),
                part: id.bmw_nr.clone(),
                ident: ident_hex,
                source,
                checks,
                note,
            },
        )?;
        self.send(Event::DumpsChanged);
        if failed {
            bail!(
                "saved as {} but it failed a check; treat it as suspect",
                dump.id
            );
        }
        Ok(format!(
            "{} KB {} saved{} as {}",
            image.len() / 1024,
            region,
            if verify {
                " (read twice, identical)"
            } else {
                ""
            },
            dump.id
        ))
    }

    fn voltage(&mut self) -> Option<f32> {
        let link = self.link.as_mut()?;
        let mut quiet = |_: &str| {};
        Body::new(link, &mut quiet).supply_volts().ok()
    }

    fn body(
        &mut self,
        f: impl FnOnce(&mut Body<AnyPort>, &StopFlag) -> Result<String>,
    ) -> Result<String> {
        let events = self.events.clone();
        let stop = self.stop.clone();
        let link = self.link()?;
        let mut log = |s: &str| {
            let _ = events.send(Event::Log(s.to_string()));
        };
        let mut b = Body::new(link, &mut log);
        f(&mut b, &stop)
    }

    fn lights(&mut self, selection: &str, preview: bool, minutes: Option<u32>) -> Result<String> {
        let events = self.events.clone();
        let stop = self.stop.clone();
        let deadline = minutes.map(|m| Instant::now() + Duration::from_secs(60 * m as u64));
        let mut log = |s: &str| {
            let _ = events.send(Event::Log(s.to_string()));
        };
        let ev2 = self.events.clone();
        let mut show = |name: &str, index: usize, total: usize, on: bool| {
            let _ = ev2.send(Event::Lamp {
                name: name.into(),
                index,
                total,
                on,
            });
        };
        if preview {
            // Preview needs no connection at all.
            let mut dummy = Link::new(
                AnyPort::Sim(Box::new(SimPort::body_only())),
                LinkOptions::default(),
            );
            let mut b = Body::new(&mut dummy, &mut log);
            return b.lights(selection, &stop, &mut show, true, deadline);
        }
        let link = self.link.as_mut().ok_or_else(|| anyhow!("not connected"))?;
        let mut b = Body::new(link, &mut log);
        b.lights(selection, &stop, &mut show, false, deadline)
    }

    fn load_source(&self, source: &WriteSource) -> Result<(Vec<u8>, String)> {
        match source {
            WriteSource::Dump(id) => {
                let (d, data) = self.store.load(id)?;
                Ok((data, format!("dump {} ({})", d.id, d.created_local())))
            }
            WriteSource::File(p) => Ok((
                std::fs::read(p).with_context(|| format!("reading {}", p.display()))?,
                p.display().to_string(),
            )),
        }
    }

    fn prepare_write(
        &mut self,
        family: Family,
        source: WriteSource,
        force: bool,
        fast: bool,
    ) -> Result<String> {
        self.prepared = None;
        let (new, source_label) = self.load_source(&source)?;
        let events = self.events.clone();
        let stop = self.stop.clone();
        let link_source = self.source.clone();
        let store_root = self.store.root().to_path_buf();
        let link = self.link.as_mut().ok_or_else(|| anyhow!("not connected"))?;
        // Ident at the normal rate before anything else: a GS8.60 also
        // answers at 0x32 and must never get the baud switch.
        let (p, id, _) = writeflow::identify_for_write(link, family)?;
        let _inhibit = Inhibitor::start("Reading the calibration before a write");
        let mut note = |m: &str| {
            let _ = events.send(Event::Log(m.to_string()));
        };
        let ev = events.clone();
        let prep = writeflow::with_fast(link, p, fast, &mut note, |link| {
            let mut progress = |done: u32, total: u32| {
                let _ = ev.send(Event::Progress {
                    label: "Backing up".into(),
                    done: done as u64,
                    total: total as u64,
                });
            };
            let cancelled = || ms4x_ds2::body::Cancel::stopped(&stop);
            let store = Store::open(&store_root)?;
            let mut save = |cur: &[u8], id: &ms4x_ds2::ecu::Ident, raw: &[u8]| -> Result<String> {
                let r = p.region("cal").expect("cal");
                let checks = check_image(p, r.start, cur)
                    .iter()
                    .map(summary_line)
                    .collect();
                let d = store.save(
                    cur,
                    Meta {
                        ecu: p.name().into(),
                        region: "cal".into(),
                        start: r.start,
                        kind: Kind::Backup,
                        vin: self.vin.clone(),
                        vin_source: self.vin_source.clone(),
                        part: id.bmw_nr.clone(),
                        ident: hex(raw),
                        source: link_source.clone(),
                        checks,
                        note: format!("before writing {source_label}"),
                    },
                )?;
                let _ = ev.send(Event::DumpsChanged);
                Ok(d.id)
            };
            let mut quiet_note = |m: &str| {
                let _ = ev.send(Event::Log(m.to_string()));
            };
            writeflow::prepare_write(
                link,
                family,
                &new,
                force,
                &mut quiet_note,
                &mut progress,
                &cancelled,
                &mut save,
            )
        })?;
        let summary = WriteSummary {
            module: p.label.into(),
            part: id.bmw_nr.clone(),
            source: source_label,
            n_diff: prep.n_diff,
            first_diffs: prep.first_diffs.clone(),
            backup: prep.backup.clone(),
            checks: prep.checks.clone(),
            unchanged: prep.unchanged(),
        };
        let unchanged = prep.unchanged();
        if !unchanged {
            self.prepared = Some((prep, fast));
        }
        self.send(Event::WriteReady(summary));
        Ok(if unchanged {
            "the module already holds this calibration; nothing to write".into()
        } else {
            "checks passed; waiting for your confirmation".into()
        })
    }

    fn commit_write(&mut self) -> Result<String> {
        let (prep, fast) = self
            .prepared
            .take()
            .ok_or_else(|| anyhow!("no prepared write; prepare it again"))?;
        let events = self.events.clone();
        let link = self.link.as_mut().ok_or_else(|| anyhow!("not connected"))?;
        let inhibit = Inhibitor::start("Writing an ECU calibration");
        if !inhibit.active() {
            let _ = events.send(Event::Log(
                "WARNING: could not block sleep (no systemd-inhibit); keep the computer awake yourself".into(),
            ));
        }
        // Terminal signals are caught for the whole write; the window's own
        // close button is held off by the UI.
        let guard = WriteGuard::install().context("installing the interrupt guard")?;
        let mut note = |m: &str| {
            let _ = events.send(Event::Log(m.to_string()));
        };
        let ev = events.clone();
        let p = prep.profile;
        let result = writeflow::with_fast(link, p, fast, &mut note, |link| {
            let mut before_erase = || -> Result<()> {
                if guard.interrupted() {
                    return Err(anyhow::Error::new(Interrupted)
                        .context("stopped before the first flash command"));
                }
                guard.protect();
                Ok(())
            };
            let mut state = WriteState::default();
            let ev2 = ev.clone();
            let mut wnote = move |m: &str| {
                let _ = ev2.send(Event::Log(format!("  {m}")));
            };
            let ev3 = ev.clone();
            let mut progress = move |d: usize, t: usize| {
                let _ = ev3.send(Event::Progress {
                    label: "Writing".into(),
                    done: d as u64,
                    total: t as u64,
                });
            };
            let mut cb = Callbacks {
                note: &mut wnote,
                progress: &mut progress,
                before_erase: &mut before_erase,
            };
            let written = writeflow::commit_write(link, &prep, &mut state, &mut cb);
            if let Err(e) = written {
                let hint = if state.erase_started {
                    format!(
                        "the calibration may be erased and incomplete. The boot block and program were not touched, so the module can still be written: write again, or write the backup {}",
                        prep.backup
                    )
                } else {
                    "nothing was sent to the flash; the module is as it was".into()
                };
                return Err(e.context(hint));
            }
            let ev4 = ev.clone();
            let mut rp = move |d: u32, t: u32| {
                let _ = ev4.send(Event::Progress {
                    label: "Verifying".into(),
                    done: d as u64,
                    total: t as u64,
                });
            };
            writeflow::verify_write(link, &prep, &mut rp, &|| false)?;
            Ok(())
        });
        let held = guard.count();
        drop(guard);
        if held > 0 {
            self.send(Event::ExitAfterWrite);
        }
        result?;
        Ok(format!(
            "written and verified: the {} calibration matches the file{}",
            p.label,
            if held > 0 {
                " (an interrupt was held until it finished)"
            } else {
                ""
            }
        ))
    }
}

fn describe(job: &Job) -> String {
    match job {
        Job::SetVin(_) => "Setting VIN".into(),
        Job::Connect(c, _) => format!("Connecting to {}", c.label()),
        Job::Disconnect => "Disconnecting".into(),
        Job::Scan => "Scanning modules".into(),
        Job::Ident(f) => format!("Ident {}", profile(*f).label),
        Job::Dtc(f) => format!("Fault memory {}", profile(*f).label),
        Job::Read { family, region, .. } => format!("Reading {} {region}", profile(*family).label),
        Job::PrepareWrite { family, .. } => format!("Preparing {} write", profile(*family).label),
        Job::CommitWrite => "Writing calibration".into(),
        Job::CancelWrite => "Cancelling write".into(),
        Job::Voltage => "Reading supply voltage".into(),
        Job::Doors(a) => match a {
            DoorAction::Status => "Central locking status".into(),
            DoorAction::Lock => "Locking".into(),
            DoorAction::Unlock => "Unlocking".into(),
        },
        Job::Windows(t, op) => {
            let verb = if *op == Op::Open {
                "Opening"
            } else {
                "Closing"
            };
            match t {
                WindowTarget::One(p) => format!("{verb} {} window", p.name().to_lowercase()),
                WindowTarget::All => format!("{verb} all windows"),
                WindowTarget::Everything => format!("{verb} all windows and the sunroof"),
            }
        }
        Job::Roof(op) => match op {
            Some(Op::Open) => "Opening the sunroof".into(),
            Some(Op::Close) => "Closing the sunroof".into(),
            None => "Sunroof status".into(),
        },
        Job::Screen(s) => match s {
            Screen::Wipe => "Front wipers".into(),
            Screen::Wash => "Screen wash".into(),
        },
        Job::Lights {
            selection, preview, ..
        } => {
            format!(
                "Lights: {selection}{}",
                if *preview { " (preview)" } else { "" }
            )
        }
    }
}
