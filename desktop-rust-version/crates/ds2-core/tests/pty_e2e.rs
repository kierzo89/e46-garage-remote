//! End to end over a real Linux pseudo-terminal: the client opens the pty by
//! path with 8E1 settings, exactly as it opens a USB K-line cable.
#![cfg(target_os = "linux")]

use ms4x_ds2::dump::read_flash;
use ms4x_ds2::ecu::{profile, Family, DME_ADDRESS};
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::sim::{serve, Sim};
use serialport::{DataBits, Parity, SerialPort, StopBits};
use std::time::Duration;

#[test]
fn read_calibration_over_pty() {
    let sim = Sim::ms43();
    let expected = sim.image[0x70000..0x80000].to_vec();

    let (mut master, slave) = serialport::TTYPort::pair().expect("pty pair");
    let path = slave.name().expect("pty name");
    // Close our end so the client can take the exclusive lock, as on a cable.
    drop(slave);
    master.set_timeout(Duration::from_millis(100)).unwrap();
    std::thread::spawn(move || {
        let mut sim = sim;
        let _ = serve(&mut master, &mut sim, true);
    });

    let port = serialport::new(&path, 9600)
        .data_bits(DataBits::Eight)
        .parity(Parity::Even)
        .stop_bits(StopBits::One)
        .timeout(Duration::from_millis(100))
        .open()
        .expect("open pty by path");
    let mut link = Link::new(
        port,
        LinkOptions {
            gap: Duration::ZERO,
            ..LinkOptions::default()
        },
    );

    let ident = link.request(DME_ADDRESS, &[0x00]).unwrap();
    assert!(ident.data().starts_with(b"7551615"));

    let p = profile(Family::Ms43);
    let got = read_flash(&mut link, p, 0x70000, 0x10000, |_| {}).unwrap();
    assert!(got == expected, "calibration read over the pty differs");
}
