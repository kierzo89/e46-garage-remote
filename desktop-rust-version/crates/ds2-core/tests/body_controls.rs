//! Body controls against the simulated GM5, SHD and LSZ.

use ms4x_ds2::body::{
    Body, DoorAction, Never, Op, Pane, Screen, StopFlag, WindowTarget, GM5, LSZ, SHD,
};
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::sim::SimPort;
use std::time::{Duration, Instant};

fn link() -> Link<SimPort> {
    Link::new(
        SimPort::body_only(),
        LinkOptions {
            timeout: Duration::from_millis(100),
            gap: Duration::ZERO,
            retry_delay: Duration::ZERO,
            ..LinkOptions::default()
        },
    )
}

fn run<T>(l: &mut Link<SimPort>, f: impl FnOnce(&mut Body<SimPort>) -> T) -> (T, Vec<String>) {
    let mut lines = vec![];
    let mut log = |s: &str| lines.push(s.to_string());
    let out = f(&mut Body::new(l, &mut log));
    (out, lines)
}

fn stop_after(ms: u64) -> StopFlag {
    let s = StopFlag::new();
    let t = s.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        t.stop();
    });
    s
}

fn commands(l: &mut Link<SimPort>, addr: u8) -> Vec<Vec<u8>> {
    let b = l.port_mut().body.as_ref().unwrap();
    b.commands
        .iter()
        .filter(|(a, _)| *a == addr)
        .map(|(_, c)| c.clone())
        .collect()
}

#[test]
fn a_different_gm5_disables_everything() {
    let mut l = link();
    l.port_mut().body.as_mut().unwrap().gm5_id[4] ^= 1;
    let rebuilt = {
        let id = &mut l.port_mut().body.as_mut().unwrap().gm5_id;
        let n = id.len();
        id[n - 1] = ms4x_ds2::frame::checksum(&id[..n - 1]);
        id.clone()
    };
    assert_ne!(rebuilt, ms4x_ds2::body::GM5_ID.to_vec());
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Lock));
    assert!(format!("{:#}", r.unwrap_err()).contains("Different body module"));
    let (r, _) = run(&mut l, |b| b.windows(WindowTarget::All, Op::Open, &Never));
    assert!(r.is_err());
    assert!(commands(&mut l, GM5).is_empty(), "nothing may be switched");
}

#[test]
fn supply_voltage() {
    let mut l = link();
    let (v, _) = run(&mut l, |b| b.supply_volts());
    assert!((v.unwrap() - 12.6).abs() < 1e-4);
}

#[test]
fn central_locking() {
    let mut l = link();
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Status));
    assert_eq!(r.unwrap(), "Central locking • Unlocked");
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Lock));
    assert_eq!(r.unwrap(), "Central locking • Locked");
    assert!(l.port_mut().body.as_ref().unwrap().locked());
    // One pulse: press then release of input 52.
    assert_eq!(
        commands(&mut l, GM5),
        vec![vec![0x0C, 52, 1], vec![0x0C, 52, 0]]
    );
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Lock));
    assert_eq!(r.unwrap(), "No action • Locked");
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Unlock));
    assert_eq!(r.unwrap(), "Central locking • Unlocked");
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Unlock));
    assert_eq!(r.unwrap(), "Already unlocked");
}

#[test]
fn locking_refused_with_a_door_open() {
    let mut l = link();
    l.port_mut().body.as_mut().unwrap().gm5[6] |= 0x01;
    let (r, _) = run(&mut l, |b| b.doors(DoorAction::Lock));
    assert!(format!("{:#}", r.unwrap_err()).contains("Close all doors first"));
    assert!(commands(&mut l, GM5).is_empty());
}

#[test]
fn one_window_opens_with_renewed_input_and_is_released() {
    let mut l = link();
    // Slow enough that the 2.7 s switch drop would stop it without renewal.
    l.port_mut().body.as_mut().unwrap().window_speed = 0.3;
    let (r, lines) = run(&mut l, |b| {
        b.windows(WindowTarget::One(Pane::Driver), Op::Open, &Never)
    });
    assert_eq!(r.unwrap(), "Check window openings", "{lines:#?}");
    let b = l.port_mut().body.as_ref().unwrap();
    assert_eq!(b.windows[0], 0.0, "driver window fully open");
    let cmds = commands(&mut l, GM5);
    assert!(
        cmds.iter().filter(|c| **c == vec![0x0C, 10, 1]).count() >= 2,
        "input renewed: {cmds:?}"
    );
    assert_eq!(cmds.last().unwrap(), &vec![0x0C, 10, 0], "released last");
}

#[test]
fn all_windows_close_and_the_passenger_needs_a_visual_check() {
    let mut l = link();
    l.port_mut().body.as_mut().unwrap().windows = [0.0; 4];
    let (r, lines) = run(&mut l, |b| b.windows(WindowTarget::All, Op::Close, &Never));
    // The passenger closed flag is unreliable on this car, so that pane is
    // reported for a visual check, exactly as e46.py does.
    assert_eq!(
        r.unwrap(),
        "Motor stopped • verify closure: Passenger front",
        "{lines:#?}"
    );
    assert_eq!(l.port_mut().body.as_ref().unwrap().windows, [1.0; 4]);
}

#[test]
fn stop_releases_the_window_input() {
    let mut l = link();
    l.port_mut().body.as_mut().unwrap().window_speed = 0.2;
    let stop = stop_after(700);
    let t = Instant::now();
    let (r, _) = run(&mut l, |b| {
        b.windows(WindowTarget::One(Pane::RearDriver), Op::Open, &stop)
    });
    assert_eq!(r.unwrap(), "Stopped");
    assert!(t.elapsed() < Duration::from_secs(3));
    let w = l.port_mut().body.as_ref().unwrap().windows[2];
    assert!(w > 0.0 && w < 1.0, "stopped part way: {w}");
    assert_eq!(commands(&mut l, GM5).last().unwrap(), &vec![0x0C, 32, 0]);
}

#[test]
fn sunroof_opens_and_closes() {
    let mut l = link();
    let (r, _) = run(&mut l, |b| b.roof(None, &Never));
    assert_eq!(r.unwrap(), "Closed range • 08C3");
    let (r, lines) = run(&mut l, |b| b.roof(Some(Op::Open), &Never));
    assert_eq!(r.unwrap(), "Open reference • 0D87", "{lines:#?}");
    let (r, _) = run(&mut l, |b| b.roof(Some(Op::Open), &Never));
    assert_eq!(r.unwrap(), "Already at open reference");
    let (r, lines) = run(&mut l, |b| b.roof(Some(Op::Close), &Never));
    assert_eq!(r.unwrap(), "Closed range • 08C3", "{lines:#?}");
    let cmds = commands(&mut l, SHD);
    assert_eq!(cmds.last().unwrap(), &vec![0x0C, 2, 0]);
    assert!(
        cmds.iter().filter(|c| **c == vec![0x0C, 4, 1]).count() >= 2,
        "renewed: {cmds:?}"
    );
}

#[test]
fn wash_and_stopped_wipe() {
    let mut l = link();
    let (r, _) = run(&mut l, |b| b.windscreen(Screen::Wash, &Never));
    assert_eq!(r.unwrap(), "Wash request released • check spray and blades");
    let stop = stop_after(900);
    let (r, _) = run(&mut l, |b| b.windscreen(Screen::Wipe, &stop));
    assert_eq!(r.unwrap(), "Stopped • check blade position");
    let cmds = commands(&mut l, GM5);
    assert_eq!(
        cmds,
        vec![
            vec![0x0C, 42, 1],
            vec![0x0C, 42, 0],
            vec![0x0C, 43, 1],
            vec![0x0C, 43, 0]
        ]
    );
}

#[test]
fn low_beams_feedback_is_checked_and_released() {
    let mut l = link();
    let stop = stop_after(1200);
    let mut shown = vec![];
    let (r, lines) = run(&mut l, |b| {
        b.lights(
            "Low beams",
            &stop,
            &mut |n, _, _, on| shown.push((n.to_string(), on)),
            false,
            None,
        )
    });
    assert_eq!(r.unwrap(), "Stopped • verify lamps visually", "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("requested 00 06 00 • reported 00 30 00")),
        "{lines:#?}"
    );
    let cmds = commands(&mut l, LSZ);
    assert_eq!(cmds.len(), 2);
    assert_eq!(&cmds[0][5..8], &[0x00, 0x06, 0x00]);
    assert_eq!(&cmds[1][5..8], &[0, 0, 0], "outputs cleared");
    assert_eq!(
        shown,
        vec![
            ("Low beams".to_string(), true),
            ("Low beams".to_string(), false)
        ]
    );
    assert_eq!(&l.port_mut().body.as_ref().unwrap().lsz[4..7], &[0, 0, 0]);
}

#[test]
fn lights_refused_while_a_light_switch_is_on() {
    let mut l = link();
    l.port_mut().body.as_mut().unwrap().lsz[2] = 0x40;
    let (r, _) = run(&mut l, |b| {
        b.lights("High beams", &Never, &mut |_, _, _, _| {}, false, None)
    });
    assert!(format!("{:#}", r.unwrap_err()).contains("switches active"));
    assert!(commands(&mut l, LSZ).is_empty());
}

#[test]
fn preview_sends_nothing() {
    let mut l = link();
    let mut steps = 0;
    let deadline = Some(Instant::now() + Duration::from_millis(1500));
    let (r, _) = run(&mut l, |b| {
        b.lights(
            "Demo",
            &Never,
            &mut |_, _, _, on| steps += usize::from(on),
            true,
            deadline,
        )
    });
    assert_eq!(r.unwrap(), "Timer finished • preview only");
    assert!(steps > 0);
    assert!(l.port_mut().body.as_ref().unwrap().commands.is_empty());
}
