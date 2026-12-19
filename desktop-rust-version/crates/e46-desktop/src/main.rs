//! E46 Desktop: read and write the MS43 and GS20 calibration, keep a
//! library of timestamped dumps, and work the body controls (locks,
//! windows, sunroof, wipers, lights), over a K-line cable or a simulated
//! car.

mod protect;
mod vin;
mod worker;

use eframe::egui::{self, Color32, RichText};
use ms4x_ds2::body::{battery_label, DoorAction, Op, Screen, StopFlag, WindowTarget, LAMPS, PANES};
use ms4x_ds2::dump::check_image;
use ms4x_ds2::ecu::{profile, Family};
use ms4x_ds2::store::{Dump, Kind, Meta, Store};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use worker::{Activity, Conn, Event, Job, ModuleInfo, WriteSource, WriteSummary};

const RED: Color32 = Color32::from_rgb(0xE0, 0x4A, 0x3F);
const AMBER: Color32 = Color32::from_rgb(0xE8, 0xA3, 0x17);
const GREEN: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Car,
    ReadWrite,
    Dumps,
    Body,
    Log,
}

struct App {
    jobs: Sender<Job>,
    events: Receiver<Event>,
    stop: StopFlag,
    store: Store,
    dumps: Vec<Dump>,
    selected: Option<String>,
    tab: Tab,

    ports: Vec<String>,
    conn: Conn,
    connected: Option<String>,
    vin: String,
    vin_source: String,
    vin_input: String,
    lookup_vin: bool,
    modules: Vec<ModuleInfo>,

    activity: Activity,
    activity_what: String,
    progress: Option<(String, u64, u64, Instant)>,
    last: Option<(bool, String)>,
    log: Vec<String>,

    voltage: Option<f32>,
    voltage_at: Option<Instant>,
    live_voltage: bool,
    last_poll: Instant,

    read_family: Family,
    read_region: String,
    read_verify: bool,
    read_fast: bool,
    read_note: String,

    write_family: Family,
    write_dump: Option<String>,
    write_path: String,
    write_use_file: bool,
    write_force: bool,
    write_fast: bool,
    write_ready: Option<WriteSummary>,
    confirm_text: String,
    battery_ack: bool,
    write_started: Option<Instant>,

    import_path: String,
    import_family: Family,
    import_region: String,
    export_path: String,
    note_edit: String,
    verify_result: Option<(String, Vec<String>)>,
    confirm_delete: Option<String>,

    lights_preview: bool,
    lights_loop: bool,
    lights_minutes: u32,
    lamp: Option<(String, usize, usize)>,

    close_pending: bool,
    close_warning: bool,
    was_focused: Option<bool>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> anyhow::Result<App> {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        cc.egui_ctx.set_global_style(style);

        let root = match std::env::var_os("E46_DUMPS") {
            Some(p) => PathBuf::from(p),
            None => Store::default_root()?,
        };
        let store = Store::open(&root)?;
        let (job_tx, job_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let stop = StopFlag::new();
        let ctx = cc.egui_ctx.clone();
        worker::spawn(
            Store::open(&root)?,
            stop.clone(),
            ev_tx,
            job_rx,
            Box::new(move || ctx.request_repaint()),
        );

        let simulate = std::env::args().any(|a| a == "--simulator");
        let mut app = App {
            jobs: job_tx,
            events: ev_rx,
            stop,
            dumps: store.list().unwrap_or_default(),
            store,
            selected: None,
            tab: Tab::Car,
            ports: protect::ports(),
            conn: Conn::Simulator,
            connected: None,
            vin: String::new(),
            vin_source: String::new(),
            vin_input: String::new(),
            lookup_vin: true,
            modules: vec![],
            activity: Activity::Idle,
            activity_what: String::new(),
            progress: None,
            last: None,
            log: vec![],
            voltage: None,
            voltage_at: None,
            live_voltage: false,
            last_poll: Instant::now(),
            read_family: Family::Ms43,
            read_region: "cal".into(),
            read_verify: true,
            read_fast: false,
            read_note: String::new(),
            write_family: Family::Ms43,
            write_dump: None,
            write_path: String::new(),
            write_use_file: false,
            write_force: false,
            write_fast: false,
            write_ready: None,
            confirm_text: String::new(),
            battery_ack: false,
            write_started: None,
            import_path: String::new(),
            import_family: Family::Ms43,
            import_region: "cal".into(),
            export_path: std::env::var("HOME")
                .map(|h| format!("{h}/Downloads/"))
                .unwrap_or_default(),
            note_edit: String::new(),
            verify_result: None,
            confirm_delete: None,
            lights_preview: true,
            lights_loop: false,
            lights_minutes: 5,
            lamp: None,
            close_pending: false,
            close_warning: false,
            was_focused: None,
        };
        if let Some(p) = app.ports.first() {
            app.conn = Conn::Serial(p.clone());
        }
        if simulate {
            app.conn = Conn::Simulator;
            app.send(Job::Connect(Conn::Simulator, false));
        }
        Ok(app)
    }

    fn busy(&self) -> bool {
        self.activity != Activity::Idle
    }

    fn send(&mut self, job: Job) {
        if self.busy() && !matches!(job, Job::CancelWrite) {
            return;
        }
        // Show it as running at once; the worker confirms.
        self.activity = match job {
            Job::CommitWrite => Activity::Writing,
            Job::Doors(_)
            | Job::Windows(..)
            | Job::Roof(Some(_))
            | Job::Screen(_)
            | Job::Lights { .. } => Activity::Body,
            _ => Activity::Reading,
        };
        if matches!(job, Job::CommitWrite) {
            self.write_started = Some(Instant::now());
        }
        self.progress = None;
        let _ = self.jobs.send(job);
    }

    fn refresh_dumps(&mut self) {
        self.dumps = self.store.list().unwrap_or_default();
    }

    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(e) = self.events.try_recv() {
            match e {
                Event::Vin(v, source) => {
                    self.vin_input = v.clone();
                    self.vin = v;
                    self.vin_source = source;
                }
                Event::Connected(l) => self.connected = Some(l),
                Event::Disconnected => {
                    self.connected = None;
                    self.vin.clear();
                    self.vin_input.clear();
                    self.vin_source.clear();
                    self.modules.clear();
                    self.voltage = None;
                }
                Event::Log(l) => self.log.push(l),
                Event::Activity(a, what) => {
                    self.activity = a;
                    self.activity_what = what;
                    if a == Activity::Idle {
                        self.progress = None;
                        self.lamp = None;
                    }
                }
                Event::Progress { label, done, total } => {
                    let start = match &self.progress {
                        Some((l, _, _, s)) if *l == label => *s,
                        _ => Instant::now(),
                    };
                    self.progress = Some((label, done, total, start));
                }
                Event::Lamp {
                    name,
                    index,
                    total,
                    on,
                } => {
                    self.lamp = on.then_some((name, index, total));
                }
                Event::Modules(m) => self.modules = m,
                Event::Voltage(v) => {
                    self.voltage = v;
                    self.voltage_at = Some(Instant::now());
                }
                Event::DumpsChanged => self.refresh_dumps(),
                Event::ExitAfterWrite => {
                    self.log.push("A terminating signal was held during the write; closing now that it has finished.".into());
                    self.close_pending = true;
                }
                Event::WriteReady(s) => {
                    self.confirm_text.clear();
                    self.battery_ack = false;
                    self.write_ready = Some(s);
                }
                Event::Done { ok, message } => {
                    if self.write_started.take().is_some() {
                        self.refresh_dumps();
                    }
                    self.last = Some((ok, message));
                    if self.close_pending
                        && !self.write_ready.as_ref().is_some_and(|w| !w.unchanged)
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
    }

    /// Closing the window: never during a write; otherwise stop what is
    /// running first and close once it has released everything.
    fn guard_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        match self.activity {
            Activity::Writing => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_warning = true;
            }
            Activity::Idle if self.write_ready.as_ref().is_some_and(|w| !w.unchanged) => {
                // A prepared write is waiting: cancel it, then close.
                let _ = self.jobs.send(Job::CancelWrite);
                self.write_ready = None;
            }
            Activity::Idle => {}
            _ => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.stop.stop();
                self.close_pending = true;
            }
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("E46 Desktop").size(22.0).strong());
            ui.label(RichText::new("DS2 K-line • MS43 / GS20 / body").weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match self.connected.clone() {
                    Some(c) => {
                        if ui.add_enabled(!self.busy(), egui::Button::new("Disconnect")).clicked() {
                            self.send(Job::Disconnect);
                        }
                        ui.colored_label(GREEN, format!("Connected: {c}"));
                    }
                    None => {
                        let ready = !self.busy();
                        if ui.add_enabled(ready, egui::Button::new(RichText::new("Connect").strong())).clicked() {
                            let c = self.conn.clone();
                            self.send(Job::Connect(c,self.lookup_vin));
                        }
                        if ui.button("Rescan").on_hover_text("Look for cables again").clicked() {
                            self.ports = protect::ports();
                        }
                        egui::ComboBox::from_id_salt("port")
                            .width(300.0)
                            .selected_text(self.conn.label())
                            .show_ui(ui, |ui| {
                                for p in self.ports.clone() {
                                    ui.selectable_value(&mut self.conn, Conn::Serial(p.clone()), p);
                                }
                                ui.selectable_value(&mut self.conn, Conn::Simulator, Conn::Simulator.label());
                            });
                        ui.colored_label(AMBER, "Not connected");
                    }
                }
                ui.separator();
                let v = match (self.voltage, self.voltage_at) {
                    (Some(v), Some(t)) if t.elapsed() < Duration::from_secs(25) => {
                        let c = if v <= 12.0 || v >= 15.0 { RED } else if v <= 12.2 { AMBER } else { GREEN };
                        RichText::new(format!("Battery {}", battery_label(v))).color(c)
                    }
                    (Some(v), _) => RichText::new(format!("Battery {} (old)", battery_label(v))).weak(),
                    _ => RichText::new("Battery — V").weak(),
                };
                ui.label(v).on_hover_text(
                    "GM5 supply (KL30E). The charge estimate assumes a rested battery; ignition and accessories lower it.",
                );
            });
        });
        if let Some(c) = &self.connected {
            if c != &Conn::Simulator.label() {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Vehicle VIN");
                    if self.vin.is_empty() {
                        ui.weak("Unavailable • enter it under Car & modules");
                    } else {
                        ui.monospace(&self.vin);
                        ui.weak(format!("{} • saved with new dumps", self.vin_source));
                    }
                });
            }
        } else if matches!(self.conn, Conn::Serial(_)) {
            ui.checkbox(
                &mut self.lookup_vin,
                "Read VIN on connect (OBD, adds up to 15 seconds)",
            );
        }
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        if self.activity == Activity::Writing {
            egui::Frame::new().fill(Color32::from_rgb(0x5A, 0x12, 0x12)).inner_margin(8.0).show(ui, |ui| {
                ui.label(
                    RichText::new(
                        "WRITING TO THE MODULE — do not close this window, unplug the cable, switch off the ignition or let the computer sleep.",
                    )
                    .color(Color32::WHITE)
                    .strong(),
                );
            });
        }
        ui.horizontal(|ui| match self.activity {
            Activity::Idle => {
                if let Some((ok, m)) = &self.last {
                    let (c, sym) = if *ok { (GREEN, "OK:") } else { (RED, "Error:") };
                    ui.colored_label(c, format!("{sym} {m}"));
                } else {
                    ui.label(RichText::new("Ready").weak());
                }
            }
            a => {
                ui.spinner();
                ui.label(RichText::new(&self.activity_what).strong());
                if let Some((name, i, n)) = &self.lamp {
                    ui.label(format!("• {name} {i}/{n}"));
                }
                let can_stop = a != Activity::Writing;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let stop = egui::Button::new(
                        RichText::new("STOP (Esc)").strong().color(Color32::WHITE),
                    )
                    .fill(RED);
                    if ui.add_enabled(can_stop, stop).clicked() {
                        self.stop.stop();
                    }
                });
            }
        });
        if let Some((label, done, total, start)) = &self.progress {
            let frac = if *total > 0 {
                *done as f32 / *total as f32
            } else {
                0.0
            };
            let secs = start.elapsed().as_secs_f32().max(0.1);
            let rate = *done as f32 / secs;
            let eta = if rate > 0.0 {
                (*total - *done) as f32 / rate
            } else {
                0.0
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!(
                        "{label}  {}/{} KB  {:.0}%  {:.0} B/s  ETA {:.0} s",
                        done / 1024,
                        total / 1024,
                        frac * 100.0,
                        rate,
                        eta
                    ))
                    .animate(true),
            );
        }
        ui.add_space(2.0);
    }

    fn ui_nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        for (t, label) in [
            (Tab::Car, "Car & modules"),
            (Tab::ReadWrite, "Read / Write"),
            (Tab::Dumps, "Dumps"),
            (Tab::Body, "Body controls"),
            (Tab::Log, "Log"),
        ] {
            if ui
                .selectable_label(self.tab == t, RichText::new(label).size(15.0))
                .clicked()
            {
                self.tab = t;
            }
        }
    }

    fn ui_car(&mut self, ui: &mut egui::Ui) {
        ui.heading("Car & modules");
        if self.connected.is_some() && self.conn != Conn::Simulator && self.vin_source != "OBD" {
            ui.horizontal_wrapped(|ui| {
                ui.label("Manual VIN");
                ui.add(
                    egui::TextEdit::singleline(&mut self.vin_input)
                        .desired_width(195.0)
                        .hint_text("17 characters"),
                );
                let v = self.vin_input.trim().to_ascii_uppercase();
                if ui
                    .add_enabled(
                        !self.busy() && vin::valid(&v) && v != self.vin,
                        egui::Button::new("Use for this connection"),
                    )
                    .clicked()
                {
                    self.send(Job::SetVin(v.clone()));
                }
                if !self.vin.is_empty()
                    && ui
                        .add_enabled(!self.busy(), egui::Button::new("Clear VIN"))
                        .clicked()
                {
                    self.send(Job::SetVin(String::new()));
                }
                if !v.is_empty() && !vin::valid(&v) {
                    ui.colored_label(AMBER, "Use 17 letters or digits, excluding I, O and Q.");
                }
            });
        }
        warn_box(
            ui,
            AMBER,
            "Park off the road, engine off, ignition II, parking brake on. Use one diagnostic app at a time on the cable.",
        );
        ui.horizontal(|ui| {
            let connected = self.connected.is_some() && !self.busy();
            if ui
                .add_enabled(connected, egui::Button::new("Scan modules"))
                .clicked()
            {
                self.send(Job::Scan);
            }
            if ui
                .add_enabled(connected, egui::Button::new("Read voltage"))
                .clicked()
            {
                self.send(Job::Voltage);
            }
            ui.checkbox(
                &mut self.live_voltage,
                "Live voltage (every 10 s while idle)",
            );
        });
        ui.add_space(6.0);
        if self.modules.is_empty() {
            ui.label(RichText::new("Connect to list the modules that answer.").weak());
        } else {
            egui::Grid::new("modules")
                .striped(true)
                .num_columns(4)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.strong("Module");
                    ui.strong("Address");
                    ui.strong("Answer");
                    ui.strong("");
                    ui.end_row();
                    for m in &self.modules {
                        ui.label(&m.name);
                        ui.monospace(format!("0x{:02X}", m.address));
                        match &m.answer {
                            Some(a) => ui
                                .monospace(a)
                                .on_hover_text(format!("ident reply: {}", m.raw)),
                            None => ui.label(RichText::new("—").weak()),
                        };
                        let c = if m.note.contains("disabled") || m.note.contains("not ") {
                            AMBER
                        } else {
                            ui.visuals().text_color()
                        };
                        ui.colored_label(c, &m.note);
                        ui.end_row();
                    }
                });
        }
        ui.add_space(10.0);
        ui.separator();
        ui.label(RichText::new("Ident and fault memory").strong());
        ui.horizontal_wrapped(|ui| {
            for f in [
                Family::Ms43,
                Family::Ms42,
                Family::Gs20,
                Family::Gs8604,
                Family::Dsc,
                Family::Ike,
                Family::Gm5,
            ] {
                let p = profile(f);
                ui.group(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(p.label).small());
                        ui.horizontal(|ui| {
                            let ok = self.connected.is_some() && !self.busy();
                            if ui.add_enabled(ok, egui::Button::new("Ident")).clicked() {
                                self.send(Job::Ident(f));
                            }
                            if ui.add_enabled(ok, egui::Button::new("Faults")).clicked() {
                                self.send(Job::Dtc(f));
                            }
                        });
                    });
                });
            }
        });
        ui.label(
            RichText::new(
                "Results appear in the status bar and the Log. Fault codes are shown raw.",
            )
            .weak(),
        );
    }

    fn ui_readwrite(&mut self, ui: &mut egui::Ui) {
        ui.heading("Read / Write");
        warn_box(
            ui,
            AMBER,
            "Ignition II, engine off, battery on a charger, laptop on mains. Don't touch the cable while a transfer runs.",
        );
        let idle = self.connected.is_some() && !self.busy();

        ui.add_space(6.0);
        ui.label(RichText::new("Read from the car").strong().size(16.0));
        egui::Grid::new("read")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Module");
                egui::ComboBox::from_id_salt("rf")
                    .selected_text(profile(self.read_family).label)
                    .show_ui(ui, |ui| {
                        for f in [Family::Ms43, Family::Ms42, Family::Gs20, Family::Gs8604] {
                            if ui
                                .selectable_value(&mut self.read_family, f, profile(f).label)
                                .changed()
                            {
                                self.read_region = "cal".into();
                            }
                        }
                    });
                ui.end_row();
                ui.label("Region");
                let p = profile(self.read_family);
                egui::ComboBox::from_id_salt("rr")
                    .selected_text(&self.read_region)
                    .show_ui(ui, |ui| {
                        for r in p.regions {
                            ui.selectable_value(
                                &mut self.read_region,
                                r.name.to_string(),
                                format!(
                                    "{}  0x{:06X} {} KB  {}",
                                    r.name,
                                    r.start,
                                    r.len / 1024,
                                    r.what
                                ),
                            );
                        }
                    });
                ui.end_row();
                ui.label("Options");
                ui.horizontal(|ui| {
                    if self.read_family == Family::Gs8604 {
                        ui.label("Read twice and verify CRC • 9600 baud • read only");
                    } else {
                        ui.checkbox(&mut self.read_verify, "Read twice and compare");
                    }
                    if p.fast_baud.is_some() {
                        ui.checkbox(&mut self.read_fast, "125000 baud");
                    } else {
                        self.read_fast = false;
                    }
                });
                ui.end_row();
                ui.label("Note");
                ui.add(
                    egui::TextEdit::singleline(&mut self.read_note)
                        .hint_text("optional, e.g. stock before tune")
                        .desired_width(360.0),
                );
                ui.end_row();
            });
        if let Some(r) = profile(self.read_family).region(&self.read_region) {
            let secs = if self.read_family == Family::Gs8604 {
                ui.colored_label(AMBER, profile(self.read_family).caveat.unwrap_or_default());
                if r.name == "full" {
                    ui.colored_label(AMBER,"Full flash includes the loader, service area, program and calibration. Use stable external power throughout. Interrupted reads restart from zero.");
                    105.0 * 60.0
                } else {
                    13.0 * 60.0
                }
            } else {
                r.len as f32 / 120.0 * 0.18 * if self.read_verify { 2.0 } else { 1.0 }
            };
            ui.label(
                RichText::new(format!(
                    "About {:.0} min at 9600 baud. Saved to the Dumps library.",
                    (secs / 60.0).max(1.0)
                ))
                .weak(),
            );
        }
        if ui
            .add_enabled(
                idle,
                egui::Button::new(RichText::new("Read from car").strong()),
            )
            .clicked()
        {
            self.send(Job::Read {
                family: self.read_family,
                region: self.read_region.clone(),
                verify: self.read_verify,
                fast: self.read_fast,
                note: self.read_note.clone(),
            });
        }

        ui.add_space(14.0);
        ui.separator();
        ui.label(
            RichText::new("Write a calibration to the car")
                .strong()
                .size(16.0),
        );
        warn_box(
            ui,
            RED,
            "Writing reprograms the module. The MS43 sequence has only been run against an emulator; the GS20 sequence was verified on a car by BMWeb-Flasher's author, not by this app. A backup is read and saved first, and only the calibration is ever erased.",
        );
        egui::Grid::new("write").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Module");
            egui::ComboBox::from_id_salt("wf").selected_text(profile(self.write_family).label).show_ui(ui, |ui| {
                for f in [Family::Ms43, Family::Gs20] {
                    if ui.selectable_value(&mut self.write_family, f, profile(f).label).changed() {
                        self.write_dump = None;
                    }
                }
            });
            ui.end_row();
            ui.label("Calibration");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.write_use_file, false, "From the Dumps library");
                    ui.radio_value(&mut self.write_use_file, true, "From a file");
                });
                if self.write_use_file {
                    ui.add(egui::TextEdit::singleline(&mut self.write_path).hint_text("/path/to/calibration.bin").desired_width(420.0));
                } else {
                    let name = profile(self.write_family).name();
                    let cands: Vec<Dump> = self
                        .dumps
                        .iter()
                        .filter(|d| d.meta.ecu == name && d.meta.region == "cal")
                        .cloned()
                        .collect();
                    let sel = self
                        .write_dump
                        .as_ref()
                        .and_then(|id| cands.iter().find(|d| &d.id == id))
                        .map(dump_line)
                        .unwrap_or_else(|| "choose a calibration dump…".into());
                    egui::ComboBox::from_id_salt("wd").width(520.0).selected_text(sel).show_ui(ui, |ui| {
                        for d in &cands {
                            ui.selectable_value(&mut self.write_dump, Some(d.id.clone()), dump_line(d));
                        }
                    });
                    if cands.is_empty() {
                        ui.label(RichText::new("No calibration dumps for this module yet: read one first, or import a file in Dumps.").weak());
                    }
                }
            });
            ui.end_row();
            ui.label("Options");
            ui.horizontal(|ui| {
                if profile(self.write_family).fast_baud.is_some() {
                    ui.checkbox(&mut self.write_fast, "125000 baud");
                } else {
                    self.write_fast = false;
                }
                ui.checkbox(&mut self.write_force, "Override low voltage / module checksum")
                    .on_hover_text("Never overrides the ident or part-number checks.");
            });
            ui.end_row();
        });
        let source = if self.write_use_file {
            (!self.write_path.trim().is_empty())
                .then(|| WriteSource::File(PathBuf::from(expand(self.write_path.trim()))))
        } else {
            self.write_dump.clone().map(WriteSource::Dump)
        };
        ui.horizontal(|ui| {
            if ui
                .add_enabled(idle && source.is_some(), egui::Button::new(RichText::new("Check and prepare write…").strong()))
                .on_hover_text("Idents the module, reads and saves a backup, checks checksums. Nothing is written until you confirm.")
                .clicked()
            {
                if let Some(source) = source {
                    self.send(Job::PrepareWrite {
                        family: self.write_family,
                        source,
                        force: self.write_force,
                        fast: self.write_fast,
                    });
                }
            }
        });
    }

    fn ui_dumps(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Dumps");
            ui.label(
                RichText::new(format!(
                    "{} • {}",
                    self.dumps.len(),
                    self.store.root().display()
                ))
                .weak(),
            );
            if ui.button("Refresh").clicked() {
                self.refresh_dumps();
            }
            if ui.button("Open folder").clicked() {
                let _ = std::process::Command::new("xdg-open")
                    .arg(self.store.root())
                    .spawn();
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("dl")
            .max_height(300.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new("dumps")
                    .striped(true)
                    .num_columns(9)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        for h in [
                            "Created",
                            "Module",
                            "Region",
                            "VIN suffix",
                            "Part",
                            "Size",
                            "Kind",
                            "Checks",
                            "Note",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for d in self.dumps.clone() {
                            let sel = self.selected.as_ref() == Some(&d.id);
                            if ui.selectable_label(sel, d.created_local()).clicked() {
                                self.selected = Some(d.id.clone());
                                self.note_edit = d.meta.note.clone();
                                self.verify_result = None;
                            }
                            // Every cell selects the row.
                            let mut hit = false;
                            for cell in [
                                d.meta.ecu.clone(),
                                d.meta.region.clone(),
                                if d.meta.vin.is_empty() {
                                    "—".into()
                                } else {
                                    d.meta.vin.get(10..).unwrap_or("—").into()
                                },
                                d.meta.part.clone(),
                                format!("{} KB", d.len / 1024),
                            ] {
                                hit |= ui.selectable_label(sel, cell).clicked();
                            }
                            if hit {
                                self.selected = Some(d.id.clone());
                                self.note_edit = d.meta.note.clone();
                                self.verify_result = None;
                            }
                            let kc = if d.meta.kind == Kind::Backup {
                                AMBER
                            } else {
                                ui.visuals().text_color()
                            };
                            ui.colored_label(kc, d.meta.kind.as_str());
                            if d.checks_failed() {
                                ui.colored_label(RED, "FAIL");
                            } else if d.meta.checks.iter().any(|c| c.starts_with("WARN")) {
                                ui.colored_label(AMBER, "warn");
                            } else {
                                ui.colored_label(GREEN, "ok");
                            }
                            ui.label(&d.meta.note);
                            ui.end_row();
                        }
                    });
            });
        ui.separator();
        let sel = self
            .selected
            .as_ref()
            .and_then(|id| self.dumps.iter().find(|d| &d.id == id).cloned());
        if let Some(d) = sel {
            ui.label(RichText::new(format!("{}  •  {}", d.created_local(), d.id)).strong());
            egui::Grid::new("detail")
                .num_columns(2)
                .spacing([12.0, 3.0])
                .show(ui, |ui| {
                    for (k, v) in [
                        (
                            "Module",
                            format!("{} at 0x{:06X}, {} bytes", d.meta.ecu, d.meta.start, d.len),
                        ),
                        (
                            "Vehicle VIN",
                            if d.meta.vin.is_empty() {
                                "Not recorded".into()
                            } else {
                                format!("{}  ({})", d.meta.vin, d.meta.vin_source)
                            },
                        ),
                        ("Part / ident", format!("{}  {}", d.meta.part, d.meta.ident)),
                        ("Source", d.meta.source.clone()),
                        ("SHA-256", d.sha256.clone()),
                        ("File", d.image_path().display().to_string()),
                    ] {
                        ui.label(k);
                        ui.monospace(v);
                        ui.end_row();
                    }
                });
            let can_assign = d.meta.vin.is_empty()
                && vin::valid(&self.vin)
                && d.meta.source != Conn::Simulator.label();
            if can_assign && ui.add_enabled(
                !self.busy(),
                egui::Button::new(format!("Assign connected VIN {} to this dump", self.vin)),
            ).on_hover_text("Only use this if you know this dump came from this vehicle. Changes metadata only.").clicked() {
                match self.store.assign_vin(&d.id,&self.vin){
                    Ok(_)=>self.refresh_dumps(),
                    Err(e)=>self.last=Some((false,format!("{e:#}"))),
                }
            }
            if !self.vin.is_empty() && !d.meta.vin.is_empty() && self.vin != d.meta.vin {
                ui.colored_label(AMBER, "This dump’s VIN differs from the connected vehicle.");
            }
            for c in &d.meta.checks {
                ui.colored_label(check_color(c), c);
            }
            ui.horizontal(|ui| {
                ui.label("Note");
                ui.add(egui::TextEdit::singleline(&mut self.note_edit).desired_width(360.0));
                if ui.button("Save note").clicked() {
                    match self.store.set_note(&d.id, &self.note_edit) {
                        Ok(_) => self.refresh_dumps(),
                        Err(e) => self.last = Some((false, format!("{e:#}"))),
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .button("Verify")
                    .on_hover_text("Re-hash the file and re-run the checks")
                    .clicked()
                {
                    self.verify_result = Some(verify_dump(&self.store, &d));
                }
                let writable =
                    matches!(d.meta.ecu.as_str(), "ms43" | "gs20") && d.meta.region == "cal";
                if ui
                    .add_enabled(writable, egui::Button::new("Use for write…"))
                    .clicked()
                {
                    self.write_family = if d.meta.ecu == "gs20" {
                        Family::Gs20
                    } else {
                        Family::Ms43
                    };
                    self.write_use_file = false;
                    self.write_dump = Some(d.id.clone());
                    self.tab = Tab::ReadWrite;
                }
                ui.add(egui::TextEdit::singleline(&mut self.export_path).desired_width(260.0));
                if ui
                    .button("Export")
                    .on_hover_text("Copy the image to this path (a folder or a new file name)")
                    .clicked()
                {
                    let mut dest = PathBuf::from(expand(self.export_path.trim()));
                    if dest.is_dir() {
                        dest = dest.join(format!("{}.bin", d.id));
                    }
                    self.last = Some(match self.store.export(&d.id, &dest) {
                        Ok(()) => (true, format!("exported to {}", dest.display())),
                        Err(e) => (false, format!("{e:#}")),
                    });
                }
                if vin::valid(&d.meta.vin)
                    && ui
                        .button("Export with VIN")
                        .on_hover_text(
                            "Include the full VIN in the filename. Choose a folder above.",
                        )
                        .clicked()
                {
                    let dir = PathBuf::from(expand(self.export_path.trim()));
                    let dest = dir.join(format!("{}_{}.bin", d.meta.vin, d.id));
                    self.last = Some(if !dir.is_dir() {
                        (false, "Choose an existing folder for VIN export.".into())
                    } else {
                        match self.store.export(&d.id, &dest) {
                            Ok(()) => (true, format!("Exported to {}", dest.display())),
                            Err(e) => (false, format!("{e:#}")),
                        }
                    });
                }
                if ui.button(RichText::new("Delete").color(RED)).clicked() {
                    self.confirm_delete = Some(d.id.clone());
                }
            });
            if let Some((head, lines)) = &self.verify_result {
                ui.label(RichText::new(head).strong());
                for l in lines {
                    ui.colored_label(check_color(l), l);
                }
            }
        } else {
            ui.label(RichText::new("Select a dump to see its details.").weak());
        }
        ui.separator();
        ui.label(RichText::new("Import a file").strong());
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.import_path)
                    .hint_text("/path/to/file.bin")
                    .desired_width(320.0),
            );
            egui::ComboBox::from_id_salt("if")
                .selected_text(profile(self.import_family).name())
                .show_ui(ui, |ui| {
                    for f in [Family::Ms43, Family::Ms42, Family::Gs20, Family::Gs8604] {
                        ui.selectable_value(&mut self.import_family, f, profile(f).label);
                    }
                });
            egui::ComboBox::from_id_salt("ir")
                .selected_text(&self.import_region)
                .show_ui(ui, |ui| {
                    for r in profile(self.import_family).regions {
                        ui.selectable_value(&mut self.import_region, r.name.to_string(), r.name);
                    }
                });
            if ui.button("Import").clicked() {
                self.last = Some(
                    match import(
                        &self.store,
                        &expand(self.import_path.trim()),
                        self.import_family,
                        &self.import_region,
                    ) {
                        Ok(d) => {
                            self.selected = Some(d.id.clone());
                            (true, format!("imported as {}", d.id))
                        }
                        Err(e) => (false, format!("{e:#}")),
                    },
                );
                self.refresh_dumps();
            }
        });
    }

    fn ui_body(&mut self, ui: &mut egui::Ui) {
        ui.heading("Body controls");
        warn_box(
            ui,
            RED,
            "Park off the road, apply the parking brake and stay at the car with the physical switches within reach. Keep openings clear: anti-pinch protection is unverified. Stop, Esc, or switching away from this window stops movement.",
        );
        let idle = self.connected.is_some() && !self.busy();
        let mut job = None;

        ui.columns(2, |cols| {
            let ui = &mut cols[0];
            section(ui, "Central locking", |ui| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(idle, egui::Button::new("Status")).clicked() {
                        job = Some(Job::Doors(DoorAction::Status));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Lock")).clicked() {
                        job = Some(Job::Doors(DoorAction::Lock));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Unlock")).clicked() {
                        job = Some(Job::Doors(DoorAction::Unlock));
                    }
                });
                ui.label(RichText::new("Lock needs all doors closed. An issued lock pulse can't be undone by Stop.").weak().small());
            });
            section(ui, "Windows", |ui| {
                egui::Grid::new("win").num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
                    for p in PANES {
                        ui.label(p.name());
                        if ui.add_enabled(idle, egui::Button::new("Open")).clicked() {
                            job = Some(Job::Windows(WindowTarget::One(p), Op::Open));
                        }
                        if ui.add_enabled(idle, egui::Button::new("Close")).clicked() {
                            job = Some(Job::Windows(WindowTarget::One(p), Op::Close));
                        }
                        ui.end_row();
                    }
                    ui.label(RichText::new("All four").strong());
                    if ui.add_enabled(idle, egui::Button::new("Open all")).clicked() {
                        job = Some(Job::Windows(WindowTarget::All, Op::Open));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Close all")).clicked() {
                        job = Some(Job::Windows(WindowTarget::All, Op::Close));
                    }
                    ui.end_row();
                    ui.label(RichText::new("Windows + sunroof").strong());
                    if ui.add_enabled(idle, egui::Button::new("Open everything")).clicked() {
                        job = Some(Job::Windows(WindowTarget::Everything, Op::Open));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Close everything")).clicked() {
                        job = Some(Job::Windows(WindowTarget::Everything, Op::Close));
                    }
                    ui.end_row();
                });
                ui.label(RichText::new("Check passenger glass visually: its closed flag is unreliable on this car.").weak().small());
            });
            section(ui, "Sunroof", |ui| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(idle, egui::Button::new("Status")).clicked() {
                        job = Some(Job::Roof(None));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Open")).clicked() {
                        job = Some(Job::Roof(Some(Op::Open)));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Close")).clicked() {
                        job = Some(Job::Roof(Some(Op::Close)));
                    }
                });
            });

            let ui = &mut cols[1];
            section(ui, "Windscreen", |ui| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(idle, egui::Button::new("Front wipers (10 s)")).clicked() {
                        job = Some(Job::Screen(Screen::Wipe));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Wash")).clicked() {
                        job = Some(Job::Screen(Screen::Wash));
                    }
                });
                ui.label(RichText::new("Only on wet, unobstructed glass with washer fluid and hands clear.").weak().small());
            });
            section(ui, "Lights", |ui| {
                ui.checkbox(&mut self.lights_preview, "Preview only • nothing sent to the car");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.lights_loop, "Loop demo for");
                    ui.add_enabled(self.lights_loop, egui::DragValue::new(&mut self.lights_minutes).range(1..=60));
                    ui.label("min");
                });
                let can = !self.busy() && (self.lights_preview || self.connected.is_some());
                egui::Grid::new("lamps").num_columns(3).spacing([6.0, 6.0]).show(ui, |ui| {
                    for (i, (name, _)) in LAMPS.iter().enumerate() {
                        let lit = self.lamp.as_ref().is_some_and(|(n, _, _)| n == name);
                        let b = if lit {
                            egui::Button::new(RichText::new(*name).color(Color32::BLACK)).fill(Color32::from_rgb(0xF2, 0xD0, 0x4A))
                        } else {
                            egui::Button::new(*name)
                        };
                        if ui.add_enabled(can, b).clicked() {
                            job = Some(Job::Lights { selection: name.to_string(), preview: self.lights_preview, minutes: None });
                        }
                        if i % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
                if ui
                    .add_enabled(can, egui::Button::new(RichText::new(if self.lights_preview { "Run demo" } else { "Run demo on car" }).strong()))
                    .clicked()
                {
                    job = Some(Job::Lights {
                        selection: "Demo".into(),
                        preview: self.lights_preview,
                        minutes: self.lights_loop.then_some(self.lights_minutes),
                    });
                }
                ui.label(RichText::new("Ignition II, engine off, lights off, doors closed. Keep beams away from people and traffic. A module reply can't confirm each bulb: check visually.").weak().small());
            });
        });
        if let Some(j) = job {
            if matches!(j, Job::Lights { preview: true, .. }) {
                // Preview runs without a connection.
                self.activity = Activity::Body;
                let _ = self.jobs.send(j);
            } else {
                self.send(j);
            }
        }
    }

    fn ui_log(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Log");
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(self.log.join("\n"));
            }
            if ui.button("Save to dumps folder").clicked() {
                let p = self.store.root().join(format!(
                    "log-{}.txt",
                    ms4x_ds2::store::local_time(now_ms()).replace([' ', ':'], "-")
                ));
                self.last = Some(match std::fs::write(&p, self.log.join("\n")) {
                    Ok(()) => (true, format!("log saved to {}", p.display())),
                    Err(e) => (false, e.to_string()),
                });
            }
            if ui.button("Clear").clicked() {
                self.log.clear();
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("log")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for l in &self.log {
                    ui.monospace(l);
                }
            });
    }

    fn modals(&mut self, ctx: &egui::Context) {
        if self.close_warning {
            let r = egui::Modal::new(egui::Id::unique("closewarn")).show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(RichText::new("A write is in progress").size(18.0).strong().color(RED));
                ui.label("Closing now would leave the module's calibration erased or half written. The window stays open until the write has finished and been verified.");
                ui.label("Don't unplug the cable, switch off the ignition or let the computer sleep.");
                ui.add_space(6.0);
                ui.button("OK, keep writing").clicked()
            });
            if r.inner || r.should_close() {
                self.close_warning = false;
            }
        }

        if let Some(id) = self.confirm_delete.clone() {
            let r = egui::Modal::new(egui::Id::unique("del")).show(ctx, |ui| {
                ui.label(RichText::new("Move this dump to the trash?").strong());
                ui.monospace(&id);
                ui.label(
                    RichText::new("It moves to .trash in the dumps folder and can be moved back.")
                        .weak(),
                );
                ui.horizontal(|ui| {
                    let del = ui
                        .button(RichText::new("Move to trash").color(RED))
                        .clicked();
                    let cancel = ui.button("Cancel").clicked();
                    (del, cancel)
                })
                .inner
            });
            let (del, cancel) = r.inner;
            if del {
                self.last = Some(match self.store.delete(&id) {
                    Ok(p) => (true, format!("moved to {}", p.display())),
                    Err(e) => (false, format!("{e:#}")),
                });
                self.selected = None;
                self.refresh_dumps();
            }
            if del || cancel || r.should_close() {
                self.confirm_delete = None;
            }
        }

        if let Some(s) = self.write_ready.clone() {
            let mains = protect::on_mains();
            let r = egui::Modal::new(egui::Id::unique("confirmwrite")).show(ctx, |ui| {
                ui.set_max_width(620.0);
                if s.unchanged {
                    ui.label(RichText::new("Nothing to write").size(18.0).strong());
                    ui.label(format!("The {} already holds {}. The backup was still saved: {}.", s.module, s.source, s.backup));
                    return ui.button("Close").clicked().then_some(false);
                }
                ui.label(RichText::new(format!("Write to the {}?", s.module)).size(20.0).strong().color(RED));
                egui::Grid::new("ws").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                    for (k, v) in [
                        ("Module part", s.part.clone()),
                        ("Calibration", s.source.clone()),
                        ("Changes", format!("{} byte(s), first at {}", s.n_diff, s.first_diffs)),
                        ("Backup", s.backup.clone()),
                    ] {
                        ui.label(k);
                        ui.monospace(v);
                        ui.end_row();
                    }
                });
                ui.add_space(4.0);
                for c in &s.checks {
                    ui.colored_label(check_color(c), c);
                }
                match mains {
                    Some(true) => ui.colored_label(GREEN, "ok   laptop on mains power"),
                    Some(false) => ui.colored_label(RED, "WARN laptop is on battery: plug it in"),
                    None => ui.colored_label(ui.visuals().weak_text_color(), "info no mains adapter reported (desktop?)"),
                };
                ui.add_space(6.0);
                warn_box(
                    ui,
                    RED,
                    "While writing: the window can't be closed, Ctrl-C and logout signals are held, and sleep is blocked. Don't unplug the cable or switch off the ignition. If it fails part way, the boot block and program are untouched and you can write again or restore the backup.",
                );
                if mains == Some(false) {
                    ui.checkbox(&mut self.battery_ack, "I accept writing with the laptop on battery");
                }
                ui.horizontal(|ui| {
                    ui.label("Type WRITE to confirm:");
                    ui.add(egui::TextEdit::singleline(&mut self.confirm_text).desired_width(120.0));
                });
                let ready = self.confirm_text.trim() == "WRITE" && (mains != Some(false) || self.battery_ack);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(ready, egui::Button::new(RichText::new("Write now").strong().color(Color32::WHITE)).fill(RED))
                        .clicked()
                    {
                        return Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        return Some(false);
                    }
                    None
                })
                .inner
            });
            match r.inner {
                Some(true) => {
                    self.write_ready = None;
                    self.send(Job::CommitWrite);
                }
                Some(false) => {
                    let unchanged = s.unchanged;
                    self.write_ready = None;
                    if !unchanged {
                        let _ = self.jobs.send(Job::CancelWrite);
                    }
                }
                None => {}
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain(&ctx);
        self.guard_close(&ctx);

        // Esc stops movement and lamp tests; so does leaving the window, as
        // in e46-garage-remote. Neither touches a write.
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        // Losing focus (switching to another window) stops movement, as in
        // e46-garage-remote. Only the change counts: some desktops never
        // report focus at all.
        let focused = ctx.input(|i| i.viewport().focused);
        let lost_focus = self.was_focused == Some(true) && focused == Some(false);
        self.was_focused = focused;
        if self.activity == Activity::Body && (esc || lost_focus) {
            self.stop.stop();
        }
        if esc && self.activity == Activity::Reading {
            self.stop.stop();
        }

        if self.live_voltage
            && self.connected.is_some()
            && !self.busy()
            && self.write_ready.is_none()
            && self.last_poll.elapsed() >= Duration::from_secs(10)
        {
            self.last_poll = Instant::now();
            self.send(Job::Voltage);
        }
        ctx.request_repaint_after(Duration::from_millis(if self.busy() { 100 } else { 1000 }));

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(6.0);
            self.ui_top(ui);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| self.ui_status(ui));
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(190.0)
            .show(ui, |ui| self.ui_nav(ui));
        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("main")
                .auto_shrink([false, false])
                .show(ui, |ui| match self.tab {
                    Tab::Car => self.ui_car(ui),
                    Tab::ReadWrite => self.ui_readwrite(ui),
                    Tab::Dumps => self.ui_dumps(ui),
                    Tab::Body => self.ui_body(ui),
                    Tab::Log => self.ui_log(ui),
                });
        });
        self.modals(&ctx);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn expand(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => p.to_string(),
    }
}

fn dump_line(d: &Dump) -> String {
    format!(
        "{}  {}  {}{}",
        d.created_local(),
        d.meta.kind.as_str(),
        d.meta.part,
        if d.meta.note.is_empty() {
            String::new()
        } else {
            format!("  \"{}\"", d.meta.note)
        }
    )
}

fn check_color(line: &str) -> Color32 {
    if line.starts_with("FAIL") {
        RED
    } else if line.starts_with("WARN") {
        AMBER
    } else if line.starts_with("ok") {
        GREEN
    } else {
        Color32::GRAY
    }
}

fn warn_box(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.5, color))
        .corner_radius(6.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(color));
        });
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().size(16.0));
            add(ui);
        });
    ui.add_space(6.0);
}

fn verify_dump(store: &Store, d: &Dump) -> (String, Vec<String>) {
    match store.load(&d.id) {
        Err(e) => (format!("Error: {e:#}"), vec![]),
        Ok((_, data)) => {
            let fam = [Family::Ms43, Family::Ms42, Family::Gs20, Family::Gs8604]
                .into_iter()
                .find(|f| profile(*f).name() == d.meta.ecu);
            let lines = match fam {
                Some(f) => check_image(profile(f), d.meta.start, &data)
                    .iter()
                    .map(|x| format!("{} {}", level_tag(x.level), x.what))
                    .collect(),
                None => vec![],
            };
            ("OK: SHA-256 matches the recorded value".into(), lines)
        }
    }
}

fn level_tag(l: ms4x_ds2::dump::Level) -> &'static str {
    match l {
        ms4x_ds2::dump::Level::Pass => "ok  ",
        ms4x_ds2::dump::Level::Info => "info",
        ms4x_ds2::dump::Level::Warn => "WARN",
        ms4x_ds2::dump::Level::Fail => "FAIL",
    }
}

fn import(store: &Store, path: &str, family: Family, region: &str) -> anyhow::Result<Dump> {
    let p = profile(family);
    let r = p
        .region(region)
        .ok_or_else(|| anyhow::anyhow!("no region {region}"))?;
    let data = std::fs::read(path).map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?;
    anyhow::ensure!(
        data.len() == r.len as usize,
        "{path} is {} bytes; {} {} is {} bytes",
        data.len(),
        p.label,
        region,
        r.len
    );
    let checks = check_image(p, r.start, &data)
        .iter()
        .map(|x| format!("{} {}", level_tag(x.level), x.what))
        .collect();
    store.import(
        std::path::Path::new(path),
        Meta {
            ecu: p.name().into(),
            region: region.into(),
            start: r.start,
            kind: Kind::Import,
            vin: String::new(),
            vin_source: String::new(),
            part: String::new(),
            ident: String::new(),
            source: String::new(),
            checks,
            note: String::new(),
        },
    )
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("E46 Desktop")
            .with_app_id("e46-desktop")
            .with_inner_size([1180.0, 820.0])
            .with_min_inner_size([900.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "E46 Desktop",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc).map_err(|e| format!("{e:#}"))?))),
    )
}
