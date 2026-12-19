use ms4x_ds2::dump::{check_image, read_flash, Level};
use ms4x_ds2::ecu::{profile, Family, DME_ADDRESS};
use ms4x_ds2::frame::Status;
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::sim::{Sim, SimPort};
use std::time::Duration;

fn fast_opts() -> LinkOptions {
    LinkOptions {
        echo: true,
        timeout: Duration::from_millis(20),
        gap: Duration::ZERO,
        retries: 3,
        retry_delay: Duration::ZERO,
        trace: false,
        baud: 9600,
    }
}

fn link_with(port: SimPort, opts: LinkOptions) -> Link<SimPort> {
    Link::new(port, opts)
}

#[test]
fn ident_round_trip() {
    let mut link = link_with(SimPort::new(Sim::ms43()), fast_opts());
    let r = link.request(DME_ADDRESS, &[0x00]).unwrap();
    assert_eq!(r.status(), Status::Ok);
    assert!(r.data().starts_with(b"755161519"));
}

#[test]
fn full_ms43_read_matches_image() {
    let sim = Sim::ms43();
    let expected = sim.image.clone();
    let mut link = link_with(SimPort::new(sim), fast_opts());
    let p = profile(Family::Ms43);
    let mut last = 0;
    let got = read_flash(&mut link, p, 0, p.flash_len, |d| last = d).unwrap();
    assert_eq!(last, p.flash_len);
    assert_eq!(got.len(), expected.len());
    assert!(
        got == expected,
        "full read differs from the simulator image"
    );
    assert!(check_image(p, 0, &got)
        .iter()
        .all(|f| f.level <= Level::Info));
}

#[test]
fn every_region_reads_from_the_right_place() {
    let sim = Sim::ms43();
    let expected = sim.image.clone();
    let mut link = link_with(SimPort::new(sim), fast_opts());
    let p = profile(Family::Ms43);
    for r in p.regions {
        let got = read_flash(&mut link, p, r.start, r.len, |_| {}).unwrap();
        let want = &expected[r.start as usize..(r.start + r.len) as usize];
        assert!(got == want, "region {} differs", r.name);
    }
    // Odd, unaligned range across a page and the 0xC000 window edge.
    let got = read_flash(&mut link, p, 0xBF85, 0x1234, |_| {}).unwrap();
    assert!(got == expected[0xBF85..0xBF85 + 0x1234]);
}

#[test]
fn recovers_from_dropped_and_corrupted_replies() {
    let sim = Sim::ms43();
    let expected = sim.image[0x70000..0x80000].to_vec();
    let mut port = SimPort::new(sim);
    port.drop_every = Some(7);
    port.corrupt_every = Some(11);
    let mut link = link_with(port, fast_opts());
    let p = profile(Family::Ms43);
    let got = read_flash(&mut link, p, 0x70000, 0x10000, |_| {}).unwrap();
    assert!(got == expected);
}

#[test]
fn gives_up_when_every_reply_is_lost() {
    let mut port = SimPort::new(Sim::ms43());
    port.drop_every = Some(1);
    let mut link = link_with(port, fast_opts());
    let err = link.request(DME_ADDRESS, &[0x00]).unwrap_err();
    assert!(format!("{err:#}").contains("timed out"), "{err:#}");
}

#[test]
fn works_without_echo() {
    let mut port = SimPort::new(Sim::ms43());
    port.echo = false;
    let mut link = link_with(
        port,
        LinkOptions {
            echo: false,
            ..fast_opts()
        },
    );
    assert_eq!(
        link.request(DME_ADDRESS, &[0x00]).unwrap().status(),
        Status::Ok
    );
}

#[test]
fn echo_expected_but_absent_is_an_error() {
    let mut port = SimPort::new(Sim::ms43());
    port.echo = false;
    let mut link = link_with(
        port,
        LinkOptions {
            retries: 0,
            ..fast_opts()
        },
    );
    let err = link.request(DME_ADDRESS, &[0x00]).unwrap_err();
    assert!(format!("{err:#}").contains("--no-echo"), "{err:#}");
}

#[test]
fn refusal_is_reported_not_retried() {
    let mut link = link_with(SimPort::new(Sim::ms43()), fast_opts());
    // 124 bytes is over the 123-byte chunk limit: the simulator refuses.
    let err = link
        .request(DME_ADDRESS, &[0x06, 0x00, 0x07, 0x00, 0x00, 0x7C])
        .unwrap_err();
    assert!(format!("{err:#}").contains("A2"), "{err:#}");
}

#[test]
fn wrong_mapping_is_caught() {
    // The MS42 profile reads linear addresses; against the MS43 model those
    // fall outside its window and are refused rather than read wrongly.
    let mut link = link_with(SimPort::new(Sim::ms43()), fast_opts());
    let p = profile(Family::Ms42);
    assert!(read_flash(&mut link, p, 0x10000, 0x100, |_| {}).is_err());
}

#[test]
fn out_of_range_read_is_rejected_before_sending() {
    let mut link = link_with(SimPort::new(Sim::ms43()), fast_opts());
    let p = profile(Family::Ms43);
    assert!(read_flash(&mut link, p, 0x7FFF0, 0x20, |_| {}).is_err());
}

#[test]
fn checks_flag_bad_images() {
    let p = profile(Family::Ms43);
    let blank = vec![0xFFu8; 0x80000];
    let f = check_image(p, 0, &blank);
    assert!(f.iter().any(|f| f.level == Level::Fail));

    let mut shifted = Sim::ms43().image;
    shifted.rotate_left(1);
    let f = check_image(p, 0, &shifted);
    assert!(f.iter().any(|f| f.level == Level::Fail), "{f:?}");
}

// ---- GS20 ----

use ms4x_ds2::ecu::TCU_ADDRESS;

#[test]
fn gs20_calibration_read_matches_and_checksums() {
    let sim = Sim::gs20();
    let expected = sim.image.clone();
    let mut link = link_with(SimPort::new(sim), fast_opts());
    let p = profile(Family::Gs20);
    let r = p.region("cal").unwrap();
    let got = read_flash(&mut link, p, r.start, r.len, |_| {}).unwrap();
    assert!(got == expected, "GS20 calibration read differs");
    let findings = check_image(p, r.start, &got);
    assert!(
        findings
            .iter()
            .any(|f| f.level == Level::Pass && f.what.contains("checksum")),
        "{findings:?}"
    );
    assert!(findings.iter().any(|f| f.what.contains("G2210_0090C0ER10")));
    assert!(
        findings.iter().all(|f| f.level <= Level::Info),
        "{findings:?}"
    );
}

#[test]
fn gs20_reads_go_to_the_tcu_address() {
    let mut link = link_with(SimPort::new(Sim::gs20()), fast_opts());
    let r = link.request(TCU_ADDRESS, &[0x00]).unwrap();
    assert!(r.data().starts_with(b"7552700"));
    // The DME address gets no answer from a lone TCU.
    let mut link = link_with(
        SimPort::new(Sim::gs20()),
        LinkOptions {
            retries: 0,
            ..fast_opts()
        },
    );
    assert!(link.request(DME_ADDRESS, &[0x00]).is_err());
}

#[test]
fn gs20_unaligned_read_respects_16k_pages() {
    // 0x093FF0..0x094100 straddles the 0x094000 page; the simulator refuses
    // any request that crosses it, so this passes only if reads are trimmed.
    let sim = Sim::gs20();
    let expected = sim.image[0x3FF0..0x4100].to_vec();
    let mut link = link_with(SimPort::new(sim), fast_opts());
    let p = profile(Family::Gs20);
    let got = read_flash(&mut link, p, 0x093FF0, 0x110, |_| {}).unwrap();
    assert!(got == expected);
}

#[test]
fn gs20_outside_calibration_is_refused_with_b0() {
    let mut link = link_with(SimPort::new(Sim::gs20()), fast_opts());
    let p = profile(Family::Gs20);
    // The boot block is inside the flash but not readable on stock firmware.
    let err = read_flash(&mut link, p, 0x080000, 0x10, |_| {}).unwrap_err();
    assert!(format!("{err:#}").contains("B0"), "{err:#}");
    // Outside the flash is caught before anything is sent.
    assert!(read_flash(&mut link, p, 0x0A0000 + 0x80000, 0x10, |_| {}).is_err());
}

#[test]
fn gs20_bad_checksum_fails_the_check() {
    let mut cal = Sim::gs20().image;
    cal[0x1234] ^= 0xFF;
    let p = profile(Family::Gs20);
    let f = check_image(p, 0x090000, &cal);
    assert!(
        f.iter()
            .any(|f| f.level == Level::Fail && f.what.contains("checksum")),
        "{f:?}"
    );
}
