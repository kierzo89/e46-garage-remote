use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use ms4x_ds2::dump::{check_image, read_flash, Finding, Level};
use ms4x_ds2::ecu::{
    dme_family_from_hw, parse_ident, profile, Family, Ident, Profile, ALL_FAMILIES, DME_ADDRESS,
    TCU_ADDRESS,
};
use ms4x_ds2::flash::{Callbacks, WriteState};
use ms4x_ds2::frame::{hex, Reply};
use ms4x_ds2::guard::{Interrupted, WriteGuard};
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::writeflow;
use ms4x_ds2::READ_ONLY_COMMANDS;

use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Read-only DS2 (BMW K-line) tool for Siemens MS42/MS43 DMEs and the GS20
/// transmission.
///
/// Nothing in this tool writes, erases or codes a module.
#[derive(Parser)]
#[command(version, about, long_about)]
struct Cli {
    #[command(flatten)]
    link: LinkArgs,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct LinkArgs {
    /// Serial device of the K-line cable, e.g. /dev/ttyUSB0.
    #[arg(short, long, global = true, env = "DS2_PORT")]
    port: Option<String>,
    /// Line rate. DS2 starts at 9600 baud, 8E1.
    #[arg(long, global = true, default_value_t = 9600)]
    baud: u32,
    /// The interface does not echo our own bytes back.
    #[arg(long, global = true)]
    no_echo: bool,
    /// Deadline for one exchange, in milliseconds.
    #[arg(long, global = true, default_value_t = 3000)]
    timeout_ms: u64,
    /// Pause between telegrams, in milliseconds.
    #[arg(long, global = true, default_value_t = 30)]
    gap_ms: u64,
    /// Retries after a timeout, bad checksum or BUSY.
    #[arg(long, global = true, default_value_t = 3)]
    retries: u32,
    /// Print every telegram to stderr.
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// List serial ports.
    Ports,
    /// Show the supported ECUs and their flash regions.
    Regions,
    /// Read the module identification.
    Ident {
        #[command(flatten)]
        target: Target,
    },
    /// Read the fault memory (raw bytes; nothing is cleared).
    Dtc {
        #[command(flatten)]
        target: Target,
    },
    /// Read flash to a file.
    Read {
        /// Module type. MS42/MS43 are detected from the DME ident when left
        /// out; the GS20 must be named (--ecu gs20).
        #[arg(long, value_enum)]
        ecu: Option<Family>,
        /// Named region (see `ds2 regions`).
        #[arg(long, default_value = "cal", conflicts_with_all = ["start", "len"])]
        region: String,
        /// Start address instead of a region, e.g. 0x70000.
        #[arg(long, value_parser = parse_u32, requires = "len")]
        start: Option<u32>,
        /// Length with --start, e.g. 0x10000.
        #[arg(long, value_parser = parse_u32, requires = "start")]
        len: Option<u32>,
        /// Output file (default: <ecu>_<part>_<region>.bin).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Read everything twice and compare.
        #[arg(long)]
        verify: bool,
        /// Overwrite the output file, and read even if the ident does not match --ecu.
        #[arg(long)]
        force: bool,
        /// Switch to the module's fast line rate for the transfer (GS20: 125000 baud).
        #[arg(long)]
        fast: bool,
    },
    /// Write a calibration file to the module (GS20 or MS43 only).
    ///
    /// Reads and saves a backup of the module's current calibration first,
    /// checks its checksums, corrects the new file's checksums, asks for
    /// confirmation, writes, and reads the result back to compare.
    Write {
        /// Module type (required for writes).
        #[arg(long, value_enum)]
        ecu: Family,
        /// The 64 KB calibration file to write.
        file: PathBuf,
        /// Skip the typed confirmation.
        #[arg(long)]
        yes: bool,
        /// Write even if the module's current checksum is wrong or the supply
        /// voltage is low. Never overrides the ident or part-number checks.
        #[arg(long)]
        force: bool,
        /// Switch to the module's fast line rate for the transfer (GS20: 125000 baud).
        #[arg(long)]
        fast: bool,
        /// Where to save the backup of the current calibration.
        #[arg(long, default_value = ".")]
        backup_dir: PathBuf,
    },
    /// Check a flash image file offline.
    Check {
        file: PathBuf,
        #[arg(long, value_enum, default_value = "ms43")]
        ecu: Family,
        /// Address the file starts at (default: inferred from its size).
        #[arg(long, value_parser = parse_u32)]
        start: Option<u32>,
    },
    /// Send one telegram and print the reply. Only read commands unless --allow-any.
    Raw {
        #[command(flatten)]
        target: Target,
        /// Payload bytes in hex, without address/length/checksum, e.g. `06 00 07 00 00 10`.
        #[arg(required = true, num_args = 1..)]
        payload: Vec<String>,
        /// Allow commands other than ident / fault read / memory read / status read.
        #[arg(long)]
        allow_any: bool,
    },
    /// Run a simulator on a pseudo-terminal (for testing without a car).
    #[command(hide = true)]
    Simulate {
        /// Module to simulate.
        #[arg(long, value_enum, default_value = "ms43")]
        ecu: SimEcu,
        /// Also create a symlink to the pty at this path.
        #[arg(long)]
        link: Option<PathBuf>,
        /// Image to serve instead of the built-in one (MS43: 512 KB, GS20: 64 KB calibration).
        #[arg(long)]
        image: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Target {
    /// DS2 address of the module [default: 0x12, the DME].
    #[arg(long, value_parser = parse_u8, conflicts_with = "ecu")]
    addr: Option<u8>,
    /// Module type, to use its address (ms42/ms43 = 0x12, gs20 = 0x32).
    #[arg(long, value_enum)]
    ecu: Option<Family>,
}

impl Target {
    fn address(&self) -> u8 {
        self.addr
            .or(self.ecu.map(|f| profile(f).address))
            .unwrap_or(DME_ADDRESS)
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SimEcu {
    Ms43,
    Gs20,
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let r = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    };
    r.map_err(|e| format!("{s}: {e}"))
}

fn parse_u8(s: &str) -> Result<u8, String> {
    let v = parse_u32(s)?;
    u8::try_from(v).map_err(|_| format!("{s} does not fit in a byte"))
}

fn parse_hex_bytes(parts: &[String]) -> Result<Vec<u8>> {
    let joined: String = parts
        .iter()
        .flat_map(|p| p.split([' ', ',', ':']))
        .map(|p| p.trim_start_matches("0x").trim_start_matches("0X"))
        .collect::<Vec<_>>()
        .concat();
    if joined.len() % 2 != 0 {
        bail!("odd number of hex digits in {joined:?}");
    }
    (0..joined.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&joined[i..i + 2], 16)
                .with_context(|| format!("bad hex {:?}", &joined[i..i + 2]))
        })
        .collect()
}

type SerialLink = Link<Box<dyn SerialPort>>;

fn open_link(a: &LinkArgs) -> Result<SerialLink> {
    let path = a.port.as_deref().context(
        "no serial port given: pass --port /dev/ttyUSB0 or set DS2_PORT (see `ds2 ports`)",
    )?;
    let mut port = serialport::new(path, a.baud)
        .data_bits(DataBits::Eight)
        .parity(Parity::Even)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(100))
        .open()
        .with_context(|| format!("opening {path}"))?;
    // Many KKL interfaces take power or direction from these lines. A pty
    // has none, so failures are ignored.
    let _ = port.write_data_terminal_ready(true);
    let _ = port.write_request_to_send(true);
    Ok(Link::new(
        port,
        LinkOptions {
            echo: !a.no_echo,
            timeout: Duration::from_millis(a.timeout_ms),
            gap: Duration::from_millis(a.gap_ms),
            retries: a.retries,
            retry_delay: Duration::from_millis(100),
            trace: a.verbose,
            baud: a.baud,
        },
    ))
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        // 130, as a shell reports Ctrl-C, when the user asked a write to stop.
        let code = if e.downcast_ref::<Interrupted>().is_some() {
            130
        } else {
            1
        };
        std::process::exit(code);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Ports => cmd_ports(),
        Cmd::Regions => {
            cmd_regions();
            Ok(())
        }
        Cmd::Ident { target } => {
            let addr = target.address();
            let mut link = open_link(&cli.link)?;
            let reply = link.request(addr, &[0x00]).context("reading ident")?;
            print_ident(addr, &reply);
            Ok(())
        }
        Cmd::Dtc { target } => {
            let addr = target.address();
            let mut link = open_link(&cli.link)?;
            let reply = link
                .request(addr, &[0x04])
                .context("reading fault memory")?;
            let data = reply.data();
            println!("Fault memory of module {addr:02X}: {} byte(s)", data.len());
            println!(
                "  {}",
                if data.is_empty() {
                    "(empty)".into()
                } else {
                    hex(data)
                }
            );
            println!("Raw reply: {}", hex(reply.bytes()));
            println!("(Codes are shown raw; decode them against the module's fault table.)");
            Ok(())
        }
        Cmd::Raw {
            target,
            payload,
            allow_any,
        } => {
            let addr = target.address();
            let payload = parse_hex_bytes(&payload)?;
            let Some(&cmd) = payload.first() else {
                bail!("empty payload")
            };
            if !allow_any && !READ_ONLY_COMMANDS.contains(&cmd) {
                bail!(
                    "command {cmd:02X} is not on the read-only list ({}); pass --allow-any if you are sure",
                    hex(READ_ONLY_COMMANDS)
                );
            }
            let mut link = open_link(&cli.link)?;
            let reply = link.transfer(addr, &payload)?;
            println!("status: {}", reply.status());
            println!("data:   {}", hex(reply.data()));
            println!("raw:    {}", hex(reply.bytes()));
            Ok(())
        }
        Cmd::Read {
            ecu,
            region,
            start,
            len,
            output,
            verify,
            force,
            fast,
        } => cmd_read(
            &cli.link,
            ReadArgs {
                ecu,
                region,
                range: start.zip(len),
                output,
                verify,
                force,
                fast,
            },
        ),
        Cmd::Write {
            ecu,
            file,
            yes,
            force,
            fast,
            backup_dir,
        } => cmd_write(
            &cli.link,
            WriteArgs {
                ecu,
                file,
                yes,
                force,
                fast,
                backup_dir,
            },
        ),
        Cmd::Check { file, ecu, start } => cmd_check(&file, ecu, start),
        Cmd::Simulate { ecu, link, image } => cmd_simulate(ecu, link, image),
    }
}

fn cmd_ports() -> Result<()> {
    let ports = serialport::available_ports().context("listing serial ports")?;
    if ports.is_empty() {
        println!("No serial ports found. Is the cable plugged in (and passed to the container with --device)?");
    }
    for p in ports {
        println!("{}", p.port_name);
    }
    Ok(())
}

fn cmd_regions() {
    for f in ALL_FAMILIES {
        let p = profile(f);
        let hw = p
            .hw_nr
            .map(|h| format!(", ident hardware no. {h}"))
            .unwrap_or_default();
        println!(
            "{}  {}  (DS2 address {:02X}{hw})",
            p.name(),
            p.label,
            p.address
        );
        if !p.readable() {
            println!("  (ident and fault memory only)");
        }
        if matches!(f, Family::Ms43 | Family::Gs20) {
            println!("  write: cal");
        }
        if let Some((rate, _)) = p.fast_baud {
            println!("  fast:  {rate} baud (--fast)");
        }
        for r in p.regions {
            println!(
                "  {:<8} 0x{:06X}-0x{:06X}  {:>4} KB  {}",
                r.name,
                r.start,
                r.start + r.len - 1,
                r.len / 1024,
                r.what
            );
        }
    }
}

fn print_ident(addr: u8, reply: &Reply) {
    let id = parse_ident(reply.data());
    println!("Module {addr:02X} ident:");
    println!("  BMW part number: {}", id.bmw_nr);
    let fam = if addr == DME_ADDRESS {
        dme_family_from_hw(&id.hw_nr)
            .map(|f| format!("  ({})", profile(f).label))
            .unwrap_or_default()
    } else if addr == TCU_ADDRESS
        && profile(Family::Gs20)
            .known_parts
            .contains(&id.bmw_nr.as_str())
    {
        format!("  (part number of a {})", profile(Family::Gs20).label)
    } else {
        String::new()
    };
    println!("  Hardware number: {}{fam}", id.hw_nr);
    println!("  Rest (ASCII):    {}", id.rest);
    println!("  Raw reply:       {}", hex(reply.bytes()));
}

struct ReadArgs {
    ecu: Option<Family>,
    region: String,
    range: Option<(u32, u32)>,
    output: Option<PathBuf>,
    verify: bool,
    force: bool,
    fast: bool,
}

/// Idents the module and settles which family it is. For a DME the ident's
/// hardware number decides (MS42 or MS43); other modules must be named.
fn identify(
    link: &mut SerialLink,
    ecu_arg: Option<Family>,
    force: bool,
) -> Result<(&'static Profile, Ident)> {
    let ident_addr = ecu_arg.map_or(DME_ADDRESS, |f| profile(f).address);
    let reply = link.request(ident_addr, &[0x00]).context("reading ident")?;
    print_ident(ident_addr, &reply);
    let id = parse_ident(reply.data());
    let detected = (ident_addr == DME_ADDRESS)
        .then(|| dme_family_from_hw(&id.hw_nr))
        .flatten();
    let family = match (ecu_arg, detected) {
        (Some(want), Some(got)) if want != got && !force => {
            bail!("you asked for {want:?} but the ident says {got:?}; pass --force to go on anyway")
        }
        (Some(want), _) => want,
        (None, Some(got)) => got,
        (None, None) => bail!(
            "could not tell the DME type from hardware number {:?}; pass --ecu ms42 or --ecu ms43 (or --ecu gs20 for the transmission)",
            id.hw_nr
        ),
    };
    Ok((profile(family), id))
}

/// The core `with_fast`, noting rate changes on stderr. A module left at a
/// fast rate looks dead to the next session until the ignition is cycled.
fn with_fast<T>(
    link: &mut SerialLink,
    p: &Profile,
    fast: bool,
    f: impl FnOnce(&mut SerialLink) -> Result<T>,
) -> Result<T> {
    if fast && p.fast_baud.is_none() {
        eprintln!(
            "note: {} has no known fast rate; staying at {} baud",
            p.label,
            link.baud()
        );
    }
    writeflow::with_fast(link, p, fast, &mut |m| eprintln!("{m}"), f)
}

fn default_name(p: &Profile, id: &Ident, label: &str) -> String {
    let part: String = id
        .bmw_nr
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let part = if part.is_empty() {
        "unknown".to_string()
    } else {
        part
    };
    format!("{}_{part}_{label}", p.name())
}

fn cmd_read(a: &LinkArgs, args: ReadArgs) -> Result<()> {
    if let Some(o) = args.output.as_deref().filter(|o| o.exists() && !args.force) {
        bail!("{} already exists; pass --force to overwrite", o.display());
    }
    let mut link = open_link(a)?;
    let (p, id) = identify(&mut link, args.ecu, args.force)?;
    if !p.readable() {
        bail!(
            "{} has no flash read this tool knows; only `ident` and `dtc` work for it",
            p.label
        );
    }
    let (start, len, label) = match args.range {
        Some((s, l)) => (s, l, format!("{s:06X}_{l:X}")),
        None => {
            let r = p.region(&args.region).with_context(|| {
                format!(
                    "{} has no region {:?} (see `ds2 regions`)",
                    p.label, args.region
                )
            })?;
            (r.start, r.len, r.name.to_string())
        }
    };
    if let Some(c) = p.caveat {
        eprintln!("note: {c}");
    }

    let out = args
        .output
        .unwrap_or_else(|| PathBuf::from(format!("{}.bin", default_name(p, &id, &label))));
    if out.exists() && !args.force {
        bail!(
            "{} already exists; pass --force to overwrite",
            out.display()
        );
    }

    if args.fast && p.fast_baud.is_some() && !p.known_parts.contains(&id.bmw_nr.as_str()) {
        bail!(
            "--fast is only sent to the {} part numbers it is known for ({}); this one is {}",
            p.label,
            p.known_parts.join(", "),
            id.bmw_nr
        );
    }
    let verify = args.verify || p.family == Family::Gs8604;
    let image = with_fast(&mut link, p, args.fast, |link| {
        let image = read_with_progress(link, p, start, len, "read")?;
        if verify {
            let again = read_with_progress(link, p, start, len, "verify")?;
            let (n, first) = writeflow::first_diffs(&image, &again, start);
            if n > 0 {
                bail!("the two reads differ in {n} byte(s), first at {first}; the link is unreliable, nothing was saved");
            }
            eprintln!("verify: both reads match");
        }
        Ok(image)
    })?;

    let findings = check_image(p, start, &image);
    print_findings(&findings);

    if p.family == Family::Gs8604 && findings.iter().any(|f| f.level == Level::Fail) {
        bail!("GS8.60.4 validation failed. Nothing saved.");
    }
    write_atomically(&out, &image)?;
    println!(
        "Saved {} bytes (0x{start:06X}-0x{:06X}) to {}",
        image.len(),
        start + len - 1,
        out.display()
    );
    if findings.iter().any(|f| f.level == Level::Fail) {
        bail!("the image failed a check; treat it as suspect");
    }
    Ok(())
}

struct WriteArgs {
    ecu: Family,
    file: PathBuf,
    yes: bool,
    force: bool,
    fast: bool,
    backup_dir: PathBuf,
}

/// Saves a backup under a new name; an existing backup is never replaced.
fn save_backup(dir: &Path, stem: &str, data: &[u8]) -> Result<PathBuf> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    for n in 0..1000 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("_{n}")
        };
        let path = dir.join(format!("{stem}_backup_{ms}{suffix}.bin"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(data)
                    .and_then(|_| f.sync_all())
                    .with_context(|| format!("writing backup {}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating backup {}", path.display())),
        }
    }
    bail!(
        "could not find a free backup file name in {}",
        dir.display()
    )
}

fn confirm(prompt: &str) -> Result<bool> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading confirmation")?;
    Ok(line.trim() == "WRITE")
}

/// Prints a progress line on stderr for `done` of `total` bytes.
fn progress_printer(what: &'static str) -> impl FnMut(u32, u32) {
    let t0 = Instant::now();
    let mut last = Instant::now() - Duration::from_secs(1);
    move |done, total| {
        if last.elapsed() >= Duration::from_millis(250) || done == total {
            last = Instant::now();
            let rate = done as f64 / t0.elapsed().as_secs_f64().max(0.001);
            let eta = if rate > 0.0 {
                (total - done) as f64 / rate
            } else {
                0.0
            };
            eprint!(
                "\r{what}: {:>6}/{} KB  {:>3}%  {:>5.0} B/s  ETA {:>4.0}s ",
                done / 1024,
                total / 1024,
                done as u64 * 100 / total.max(1) as u64,
                rate,
                eta
            );
            let _ = std::io::stderr().flush();
        }
    }
}

fn cmd_write(a: &LinkArgs, args: WriteArgs) -> Result<()> {
    let p = profile(args.ecu);
    if !writeflow::writable(args.ecu) {
        bail!(
            "writing is only supported for the GS20 and the MS43 calibration, not {}",
            p.label
        );
    }
    let region = p.region("cal").expect("both profiles have a cal region");
    let new = fs::read(&args.file).with_context(|| format!("reading {}", args.file.display()))?;
    if new.len() != region.len as usize {
        bail!(
            "{} is {} bytes; a {} calibration is {} bytes",
            args.file.display(),
            new.len(),
            p.label,
            region.len
        );
    }
    if !args.backup_dir.is_dir() {
        bail!(
            "backup directory {} does not exist",
            args.backup_dir.display()
        );
    }

    let mut link = open_link(a)?;
    // Identify at the normal rate before anything else is sent: a GS8.60
    // also answers at 0x32 and must never get the baud switch either.
    let (p, id, ident) = writeflow::identify_for_write(&mut link, args.ecu)?;
    print_ident_bytes(p.address, &ident);
    if let Some(c) = p.caveat {
        eprintln!("note: {c}");
    }
    if args.ecu == Family::Ms43 {
        eprintln!(
            "note: the MS43 write sequence and checksums come from BMWeb and have only been run against an emulator, never on a car by this tool."
        );
    }

    let ecu = args.ecu;
    let (file, force, yes, backup_dir) = (
        args.file.clone(),
        args.force,
        args.yes,
        args.backup_dir.clone(),
    );
    with_fast(&mut link, p, args.fast, |link| {
        let mut progress = progress_printer("backup");
        let mut save = |cur: &[u8], id: &Ident, _: &[u8]| -> Result<String> {
            let b = save_backup(&backup_dir, &default_name(p, id, "cal"), cur)?;
            Ok(b.display().to_string())
        };
        let prep = writeflow::prepare_write(
            link,
            ecu,
            &new,
            force,
            &mut |m| eprintln!("  {m}"),
            &mut progress,
            &|| false,
            &mut save,
        )?;
        eprintln!();
        println!("Backup of the current calibration: {}", prep.backup);
        if let Some(v) = prep.volts {
            println!("Supply voltage: {v:.2} V");
        }
        for c in &prep.checks {
            println!("  {c}");
        }
        if prep.unchanged() {
            println!("The module already holds this calibration; nothing to write.");
            return Ok(());
        }

        println!();
        println!(
            "About to write {} to the {} calibration:",
            file.display(),
            p.label
        );
        println!(
            "  part number {}, 0x{:06X}-0x{:06X}",
            id.bmw_nr,
            region.start,
            region.start + region.len - 1
        );
        println!(
            "  {} byte(s) differ from the module, first at {}",
            prep.n_diff, prep.first_diffs
        );
        println!("  ignition on, engine off, battery on a charger; do not disturb the cable");
        if !yes && !confirm("Type WRITE to continue: ")? {
            bail!("not confirmed; nothing was written");
        }

        // From here Ctrl-C, SIGTERM, SIGHUP and SIGQUIT are caught: before
        // the first flash command they stop the write cleanly, after it they
        // are held until the write has finished.
        let guard = WriteGuard::install().context("installing the interrupt guard")?;
        let mut before_erase = || -> Result<()> {
            if guard.interrupted() {
                return Err(anyhow::Error::new(Interrupted)
                    .context("stopped before the first flash command"));
            }
            guard.protect();
            Ok(())
        };
        let mut state = WriteState::default();
        let mut note = |m: &str| eprintln!("  {m}");
        let mut wprog = progress_printer("write");
        let mut wp = |d: usize, t: usize| wprog(d as u32, t as u32);
        let mut cb = Callbacks {
            note: &mut note,
            progress: &mut wp,
            before_erase: &mut before_erase,
        };
        let written = writeflow::commit_write(link, &prep, &mut state, &mut cb);
        eprintln!();
        let held = guard.count();
        drop(guard); // Ctrl-C behaves normally again from here.
        if let Err(e) = written {
            let hint = if state.erase_started {
                format!(
                    "the calibration may be erased and incomplete. The boot block and program were not touched, so the module can still be written: run the write again, or write the backup {}",
                    prep.backup
                )
            } else {
                "nothing was sent to the flash; the module is as it was".to_string()
            };
            return Err(e.context(hint));
        }
        if held > 0 {
            return Err(anyhow::Error::new(Interrupted).context(format!(
                "the write finished and the module confirmed it, but the read-back was skipped because you interrupted. Check it with `ds2 read --ecu {} --region cal` (backup: {})",
                p.name(),
                prep.backup
            )));
        }

        let mut rprog = progress_printer("read-back");
        writeflow::verify_write(link, &prep, &mut rprog, &|| false)?;
        eprintln!();
        println!("Written and verified: the module's calibration matches the file.");
        Ok(())
    })
}

fn print_ident_bytes(addr: u8, raw: &[u8]) {
    if let Ok(r) = Reply::parse(raw.to_vec()) {
        print_ident(addr, &r);
    }
}

fn read_with_progress(
    link: &mut SerialLink,
    p: &Profile,
    start: u32,
    len: u32,
    what: &str,
) -> Result<Vec<u8>> {
    let t0 = Instant::now();
    let mut last_print = Instant::now() - Duration::from_secs(1);
    let image = read_flash(link, p, start, len, |done| {
        if last_print.elapsed() >= Duration::from_millis(250) || done == len {
            last_print = Instant::now();
            let secs = t0.elapsed().as_secs_f64().max(0.001);
            let rate = done as f64 / secs;
            let eta = if rate > 0.0 {
                (len - done) as f64 / rate
            } else {
                0.0
            };
            eprint!(
                "\r{what}: {:>6}/{} KB  {:>3}%  {:>5.0} B/s  ETA {:>4.0}s ",
                done / 1024,
                len / 1024,
                done as u64 * 100 / len as u64,
                rate,
                eta
            );
            let _ = std::io::stderr().flush();
        }
    });
    eprintln!();
    image
}

fn print_findings(findings: &[Finding]) {
    for f in findings {
        let tag = match f.level {
            Level::Pass => "ok  ",
            Level::Info => "info",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        };
        println!("  [{tag}] {}", f.what);
    }
}

fn write_atomically(path: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

fn cmd_check(file: &Path, family: Family, start: Option<u32>) -> Result<()> {
    let image = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let p = profile(family);
    let start = match start {
        Some(s) => s,
        None => p
            .regions
            .iter()
            .find(|r| r.len as usize == image.len())
            .map(|r| r.start)
            .with_context(|| {
                format!(
                    "{} bytes matches no {family:?} region; pass --start",
                    image.len()
                )
            })?,
    };
    println!(
        "{}: {} bytes at 0x{start:06X} as {}",
        file.display(),
        image.len(),
        p.label
    );
    let findings = check_image(p, start, &image);
    print_findings(&findings);
    if findings.iter().any(|f| f.level == Level::Fail) {
        bail!("image failed a check");
    }
    Ok(())
}

#[cfg(unix)]
fn cmd_simulate(ecu: SimEcu, link: Option<PathBuf>, image: Option<PathBuf>) -> Result<()> {
    use ms4x_ds2::sim::{serve, Sim};
    let mut sim = match ecu {
        SimEcu::Ms43 => Sim::ms43(),
        SimEcu::Gs20 => Sim::gs20(),
    };
    if let Some(path) = image {
        let img = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        sim = sim
            .with_image(img)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    }
    let (mut master, slave) = serialport::TTYPort::pair().context("creating a pseudo-terminal")?;
    let name = slave.name().context("pty has no name")?;
    // Close our end so the client can open it with its usual exclusive lock.
    drop(slave);
    if let Some(l) = &link {
        let _ = fs::remove_file(l);
        std::os::unix::fs::symlink(&name, l).with_context(|| format!("linking {}", l.display()))?;
    }
    println!(
        "{:?} simulator on {name} (DS2 address {:02X}). Ctrl-C to stop.",
        sim.model, sim.address
    );
    let _ = std::io::stdout().flush();
    master.set_timeout(Duration::from_millis(200))?;
    serve(&mut master, &mut sim, true).context("serving the simulator")
}

#[cfg(not(unix))]
fn cmd_simulate(_: SimEcu, _: Option<PathBuf>, _: Option<PathBuf>) -> Result<()> {
    bail!("the simulator needs a Unix pseudo-terminal")
}
