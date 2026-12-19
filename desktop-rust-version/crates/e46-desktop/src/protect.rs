//! Protections around long or risky operations: keeping the computer from
//! sleeping, and knowing whether a laptop is on mains power.

use std::process::{Child, Command, Stdio};

/// Holds a systemd-logind "block" inhibitor for sleep, idle and the lid and
/// power keys while it lives (via `systemd-inhibit`). Without systemd it
/// does nothing; the UI warns separately.
pub struct Inhibitor {
    child: Option<Child>,
}

impl Inhibitor {
    pub fn start(why: &str) -> Inhibitor {
        let child = Command::new("systemd-inhibit")
            .args([
                "--what=sleep:idle:handle-lid-switch:handle-suspend-key:handle-hibernate-key:handle-power-key",
                "--who=E46 Desktop",
                &format!("--why={why}"),
                "--mode=block",
                "sleep",
                "infinity",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        Inhibitor { child }
    }

    pub fn active(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for Inhibitor {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Some(true) on mains, Some(false) on battery, None if the machine reports
/// no mains adapter (a desktop or a Pi).
pub fn on_mains() -> Option<bool> {
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut seen = false;
    for e in dir.flatten() {
        let p = e.path();
        let kind = std::fs::read_to_string(p.join("type")).unwrap_or_default();
        if kind.trim() == "Mains" {
            seen = true;
            if std::fs::read_to_string(p.join("online"))
                .unwrap_or_default()
                .trim()
                == "1"
            {
                return Some(true);
            }
        }
    }
    seen.then_some(false)
}

/// Serial ports to offer: stable /dev/serial/by-id names first (they show
/// the cable, e.g. usb-HX_D-CAN_...), then anything else found.
pub fn ports() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir("/dev/serial/by-id")
        .map(|d| {
            d.flatten()
                .map(|e| e.path().display().to_string())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    if let Ok(list) = serialport::available_ports() {
        for p in list {
            if !out.contains(&p.port_name) {
                out.push(p.port_name);
            }
        }
    }
    out
}
