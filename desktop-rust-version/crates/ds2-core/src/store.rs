//! A local library of flash dumps, each kept with its timestamp, origin,
//! SHA-256 and check results.
//!
//! Layout, one directory per dump under the store root (default
//! `~/.local/share/e46-desktop/dumps`, mode 0700):
//!
//! ```text
//! 20261219-143005-123_ms43_cal/
//!     image.bin          the bytes, exactly as read or imported
//!     image.bin.sha256   "<sha256>  image.bin", for sha256sum -c
//!     meta.txt           key = value lines (below)
//! ```
//!
//! A dump is written to a hidden staging directory, synced, read back and
//! compared, then renamed into place, so a listed dump is always complete.
//! Nothing is ever overwritten. Deleting moves a dump to `.trash/`.

use crate::sha256;
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Read from the car.
    Read,
    /// Saved automatically before a write.
    Backup,
    /// Imported from a file.
    Import,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Read => "read",
            Kind::Backup => "pre-write backup",
            Kind::Import => "import",
        }
    }
    fn parse(s: &str) -> Kind {
        match s {
            "pre-write backup" => Kind::Backup,
            "import" => Kind::Import,
            _ => Kind::Read,
        }
    }
}

/// What is recorded about a dump besides its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    /// Module profile name (ms43, gs20, ...).
    pub ecu: String,
    /// Region name, or "custom".
    pub region: String,
    pub start: u32,
    pub kind: Kind,
    /// BMW part number from the ident, if known.
    pub part: String,
    /// VIN recorded for the connection, empty for unknown or legacy dumps.
    pub vin: String,
    pub vin_source: String,
    /// The whole ident reply, hex.
    pub ident: String,
    /// Where it came from: serial port, simulator or file path.
    pub source: String,
    /// One line per check, e.g. "ok   calibration checksum ...".
    pub checks: Vec<String>,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Dump {
    /// Directory name; also the dump's id.
    pub id: String,
    pub dir: PathBuf,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    pub len: usize,
    pub sha256: String,
    pub meta: Meta,
}

impl Dump {
    pub fn image_path(&self) -> PathBuf {
        self.dir.join("image.bin")
    }
    /// Local date and time, "2026-12-19 14:30:05".
    pub fn created_local(&self) -> String {
        local_time(self.created_ms)
    }
    pub fn checks_failed(&self) -> bool {
        self.meta.checks.iter().any(|c| c.starts_with("FAIL"))
    }
}

/// Local time for a Unix timestamp in milliseconds.
// musl deprecates the time_t alias pending its 64-bit change; it is the
// type localtime_r takes either way.
#[allow(deprecated)]
pub fn local_time(ms: u64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r fills the caller's struct and is thread-safe.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&secs, &mut tm).is_null() {
            return format!("@{}", ms / 1000);
        }
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn stamp(ms: u64) -> String {
    let t = local_time(ms);
    format!(
        "{}{}{}-{}{}{}-{:03}",
        &t[0..4],
        &t[5..7],
        &t[8..10],
        &t[11..13],
        &t[14..16],
        &t[17..19],
        ms % 1000
    )
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clean(s: &str) -> String {
    s.replace(['\n', '\r'], " ").trim().to_string()
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    /// `$XDG_DATA_HOME/e46-desktop/dumps`, else `~/.local/share/...`.
    pub fn default_root() -> Result<PathBuf> {
        let base = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                .join(".local/share"),
        };
        Ok(base.join("e46-desktop/dumps"))
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<Store> {
        let root = root.into();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .with_context(|| format!("creating {}", root.display()))?;
        Ok(Store { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Stores a new dump and returns it. The image is synced to disk and read
    /// back before the dump appears in the list.
    pub fn save(&self, image: &[u8], meta: Meta) -> Result<Dump> {
        ensure!(!image.is_empty(), "refusing to store an empty image");
        let created_ms = now_ms();
        let id = format!(
            "{}_{}_{}",
            stamp(created_ms),
            slug(&meta.ecu),
            slug(&meta.region)
        );
        let dir = self.root.join(&id);
        ensure!(!dir.exists(), "{} already exists", dir.display());
        let staging = self.root.join(format!(".staging-{id}"));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .with_context(|| format!("creating {}", staging.display()))?;
        let result = (|| -> Result<Dump> {
            let path = staging.join("image.bin");
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            f.write_all(image)?;
            f.sync_all()?;
            drop(f);
            ensure!(
                fs::read(&path)? == image,
                "disk read-back of {} differs",
                path.display()
            );
            let sha = sha256::hex(image);
            fs::write(
                staging.join("image.bin.sha256"),
                format!("{sha}  image.bin\n"),
            )?;
            let dump = Dump {
                id: id.clone(),
                dir: dir.clone(),
                created_ms,
                len: image.len(),
                sha256: sha,
                meta,
            };
            fs::write(staging.join("meta.txt"), render_meta(&dump))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            fs::rename(&staging, &dir)?;
            Ok(dump)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// All dumps, newest first. Unreadable entries are skipped.
    pub fn list(&self) -> Result<Vec<Dump>> {
        let mut out = vec![];
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !entry.path().is_dir() {
                continue;
            }
            if let Ok(d) = self.get(&name) {
                out.push(d);
            }
        }
        out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Dump> {
        ensure!(
            !id.contains('/') && !id.starts_with('.'),
            "bad dump id {id:?}"
        );
        let dir = self.root.join(id);
        let text = fs::read_to_string(dir.join("meta.txt"))
            .with_context(|| format!("reading {}", dir.join("meta.txt").display()))?;
        parse_meta(id, &dir, &text)
    }

    /// The bytes, after checking them against the recorded SHA-256.
    pub fn load(&self, id: &str) -> Result<(Dump, Vec<u8>)> {
        let d = self.get(id)?;
        let data = fs::read(d.image_path())?;
        let sha = sha256::hex(&data);
        if sha != d.sha256 {
            bail!(
                "{} does not match its recorded SHA-256 (changed or damaged on disk)",
                d.image_path().display()
            );
        }
        Ok((d, data))
    }

    pub fn set_note(&self, id: &str, note: &str) -> Result<Dump> {
        let mut d = self.get(id)?;
        d.meta.note = clean(note);
        Self::replace_metadata(d)
    }

    /// Explicit assignment only: never infer the car of a legacy file from the cable.
    pub fn assign_vin(&self, id: &str, vin: &str) -> Result<Dump> {
        let (mut d, _) = self.load(id)?;
        ensure!(d.meta.vin.is_empty(), "VIN already recorded");
        ensure!(
            vin.len() == 17
                && vin
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "Invalid VIN"
        );
        d.meta.vin = vin.into();
        d.meta.vin_source = "Assigned after capture".into();
        Self::replace_metadata(d)
    }

    fn replace_metadata(d: Dump) -> Result<Dump> {
        let tmp = d.dir.join("meta.txt.tmp");
        fs::write(&tmp, render_meta(&d))?;
        fs::rename(tmp, d.dir.join("meta.txt"))?;
        Ok(d)
    }

    /// Moves a dump to `.trash/` (recoverable by moving it back).
    pub fn delete(&self, id: &str) -> Result<PathBuf> {
        let d = self.get(id)?;
        let trash = self.root.join(".trash");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&trash)?;
        let dest = trash.join(&d.id);
        ensure!(!dest.exists(), "{} is already in the trash", d.id);
        fs::rename(&d.dir, &dest)?;
        Ok(dest)
    }

    /// Copies a dump's image to `dest`; never overwrites.
    pub fn export(&self, id: &str, dest: &Path) -> Result<()> {
        let (_, data) = self.load(id)?;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .with_context(|| format!("creating {} (it must not exist yet)", dest.display()))?;
        f.write_all(&data)?;
        f.sync_all()?;
        Ok(())
    }

    /// Stores a copy of a file as a new dump.
    pub fn import(&self, path: &Path, mut meta: Meta) -> Result<Dump> {
        let data = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        meta.kind = Kind::Import;
        if meta.source.is_empty() {
            meta.source = path.display().to_string();
        }
        self.save(&data, meta)
    }
}

fn render_meta(d: &Dump) -> String {
    let m = &d.meta;
    let mut s = String::new();
    s += &format!("created_ms = {}\n", d.created_ms);
    s += &format!("created = {}\n", d.created_local());
    s += &format!("ecu = {}\n", clean(&m.ecu));
    s += &format!("region = {}\n", clean(&m.region));
    s += &format!("start = 0x{:06X}\n", m.start);
    s += &format!("length = {}\n", d.len);
    s += &format!("kind = {}\n", m.kind.as_str());
    if !m.vin.is_empty() {
        s += &format!(
            "vin = {}\nvin_source = {}\n",
            clean(&m.vin),
            clean(&m.vin_source)
        );
    }
    s += &format!("part = {}\n", clean(&m.part));
    s += &format!("ident = {}\n", clean(&m.ident));
    s += &format!("source = {}\n", clean(&m.source));
    s += &format!("sha256 = {}\n", d.sha256);
    for c in &m.checks {
        s += &format!("check = {}\n", clean(c));
    }
    s += &format!("note = {}\n", clean(&m.note));
    s
}

fn parse_meta(id: &str, dir: &Path, text: &str) -> Result<Dump> {
    let mut d = Dump {
        id: id.to_string(),
        dir: dir.to_path_buf(),
        created_ms: 0,
        len: 0,
        sha256: String::new(),
        meta: Meta {
            ecu: String::new(),
            region: String::new(),
            start: 0,
            kind: Kind::Read,
            part: String::new(),
            vin: String::new(),
            vin_source: String::new(),
            ident: String::new(),
            source: String::new(),
            checks: vec![],
            note: String::new(),
        },
    };
    for line in text.lines() {
        let Some((k, v)) = line.split_once(" = ").or_else(|| line.split_once(" =")) else {
            continue;
        };
        let v = v.trim().to_string();
        match k.trim() {
            "created_ms" => d.created_ms = v.parse().unwrap_or(0),
            "ecu" => d.meta.ecu = v,
            "region" => d.meta.region = v,
            "start" => {
                d.meta.start = u32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0)
            }
            "length" => d.len = v.parse().unwrap_or(0),
            "kind" => d.meta.kind = Kind::parse(&v),
            "vin" => d.meta.vin = v,
            "vin_source" => d.meta.vin_source = v,
            "part" => d.meta.part = v,
            "ident" => d.meta.ident = v,
            "source" => d.meta.source = v,
            "sha256" => d.sha256 = v,
            "check" => d.meta.checks.push(v),
            "note" => d.meta.note = v,
            _ => {}
        }
    }
    ensure!(
        d.sha256.len() == 64 && d.len > 0,
        "{id}: incomplete meta.txt"
    );
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_vin_assignment() {
        let root = tmp();
        let s = Store::open(&root).unwrap();
        let old = s
            .save(
                &[1, 2, 3],
                Meta {
                    vin: String::new(),
                    vin_source: String::new(),
                    ..meta()
                },
            )
            .unwrap();
        assert!(s.get(&old.id).unwrap().meta.vin.is_empty());
        s.assign_vin(&old.id, &meta().vin).unwrap();
        assert!(s.assign_vin(&old.id, &meta().vin).is_err());
        s.set_note(&old.id, "updated").unwrap();
        let (new, bytes) = s.load(&old.id).unwrap();
        assert_eq!(new.meta.vin, meta().vin);
        assert_eq!(new.sha256, old.sha256);
        assert_eq!(bytes, [1, 2, 3]);
        fs::remove_dir_all(root).unwrap();
    }
    fn tmp() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "store-test-{}-{}-{}",
            std::process::id(),
            now_ms(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn meta() -> Meta {
        Meta {
            ecu: "ms43".into(),
            region: "cal".into(),
            start: 0x70000,
            kind: Kind::Read,
            part: "7545150".into(),
            vin: "WBAAA12345AB12345".into(),
            vin_source: "Manual".into(),
            ident: "12 10 A0".into(),
            source: "simulator".into(),
            checks: vec!["ok   calibration word sum and CRC match the data".into()],
            note: "first read\\nsecond line".into(),
        }
    }

    #[test]
    fn save_list_load_note_export_delete() {
        let root = tmp();
        let s = Store::open(&root).unwrap();
        let img: Vec<u8> = (0..65536u32).map(|i| (i * 13) as u8).collect();
        let d = s.save(&img, meta()).unwrap();
        assert!(d.id.ends_with("_ms43_cal"), "{}", d.id);
        assert_eq!(d.sha256, sha256::hex(&img));
        std::thread::sleep(std::time::Duration::from_millis(5));
        let d2 = s
            .save(
                &img[..100],
                Meta {
                    region: "custom".into(),
                    ..meta()
                },
            )
            .unwrap();

        let list = s.list().unwrap();
        assert_eq!(
            list.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
            vec![d2.id.clone(), d.id.clone()]
        );
        let (got, data) = s.load(&d.id).unwrap();
        assert_eq!(data, img);
        assert_eq!(got.meta, d.meta);
        assert_eq!(got.created_ms, d.created_ms);

        let n = s.set_note(&d.id, "tuned\\nlater").unwrap();
        assert_eq!(s.get(&d.id).unwrap().meta.note, n.meta.note);

        let out = root.join("export.bin");
        s.export(&d.id, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), img);
        assert!(s.export(&d.id, &out).is_err(), "never overwrites");

        // Damage on disk is caught.
        fs::write(d.image_path(), b"x").unwrap();
        assert!(s.load(&d.id).is_err());

        s.delete(&d2.id).unwrap();
        assert_eq!(s.list().unwrap().len(), 1);
        assert!(root.join(".trash").join(&d2.id).is_dir());
        assert!(s.get("../x").is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn import_records_the_source() {
        let root = tmp();
        let s = Store::open(&root).unwrap();
        let f = root.join("in.bin");
        fs::write(&f, [1u8, 2, 3]).unwrap();
        let d = s
            .import(
                &f,
                Meta {
                    source: String::new(),
                    ..meta()
                },
            )
            .unwrap();
        assert_eq!(d.meta.kind, Kind::Import);
        assert_eq!(d.meta.source, f.display().to_string());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stamps_sort_with_time() {
        assert_eq!(stamp(0).len(), "19700101-000000-000".len());
    }
}
