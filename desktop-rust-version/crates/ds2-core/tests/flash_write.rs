//! Baud switching and calibration writes against the simulator.

use ms4x_ds2::dump::{check_image, read_flash, Level};
use ms4x_ds2::ecu::{profile, Family, DME_ADDRESS, TCU_ADDRESS};
use ms4x_ds2::flash::{self, Callbacks, WriteState, MS43_CAL_WRITE_LEN};
use ms4x_ds2::frame::Status;
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::sim::{Sim, SimPort};
use ms4x_ds2::{gs20, ms43};
use std::time::Duration;

fn opts() -> LinkOptions {
    LinkOptions {
        echo: true,
        timeout: Duration::from_millis(20),
        gap: Duration::ZERO,
        retries: 2,
        retry_delay: Duration::ZERO,
        trace: false,
        baud: 9600,
    }
}

fn link(sim: Sim) -> Link<SimPort> {
    Link::new(SimPort::new(sim), opts())
}

fn quiet<'a>(
    note: &'a mut dyn FnMut(&str),
    progress: &'a mut dyn FnMut(usize, usize),
) -> Callbacks<'a> {
    // Leaked so the borrow outlives this call; a few bytes per test.
    let before_erase: &'a mut dyn FnMut() -> anyhow::Result<()> = Box::leak(Box::new(|| Ok(())));
    Callbacks {
        note,
        progress,
        before_erase,
    }
}

// ---- baud ----

#[test]
fn gs20_switches_to_125000_and_back() {
    let mut l = link(Sim::gs20());
    l.switch_baud(TCU_ADDRESS, 125_000, 1).unwrap();
    assert_eq!(l.baud(), 125_000);
    assert_eq!(l.port_mut().sim.baud, 125_000);
    // Reads work at the new rate.
    let p = profile(Family::Gs20);
    let got = read_flash(&mut l, p, 0x090000, 0x400, |_| {}).unwrap();
    assert!(got == l.port_mut().sim.image[..0x400]);
    l.switch_baud(TCU_ADDRESS, 9600, 1).unwrap();
    assert_eq!(l.baud(), 9600);
    assert_eq!(l.port_mut().sim.baud, 9600);
}

#[test]
fn lost_acknowledgement_still_follows_the_module() {
    let mut l = link(Sim::gs20());
    l.port_mut().drop_once_cmd = Some(0x91);
    l.switch_baud(TCU_ADDRESS, 125_000, 1).unwrap();
    assert_eq!(l.baud(), 125_000);
    assert_eq!(l.port_mut().sim.baud, 125_000);
}

#[test]
fn refused_rate_leaves_the_link_where_it_was() {
    let mut l = link(Sim::gs20());
    let err = l.switch_baud(TCU_ADDRESS, 123_456, 1).unwrap_err();
    assert!(format!("{err:#}").contains("did not change"), "{err:#}");
    assert_eq!(l.baud(), 9600);
    assert_eq!(
        l.request(TCU_ADDRESS, &[0x00]).unwrap().status(),
        Status::Ok
    );
}

#[test]
fn a_module_without_the_command_is_not_switched() {
    let mut l = link(Sim::ms43());
    assert!(l.switch_baud(DME_ADDRESS, 125_000, 1).is_err());
    assert_eq!(l.baud(), 9600);
    assert_eq!(
        l.request(DME_ADDRESS, &[0x00]).unwrap().status(),
        Status::Ok
    );
}

// ---- GS20 write ----

fn edited_gs20_cal(sim: &Sim) -> Vec<u8> {
    let mut cal = sim.cal().to_vec();
    for b in &mut cal[0x1000..0x1100] {
        *b = b.wrapping_add(1);
    }
    cal[0xF800] = 0x12; // something in the formerly blank tail
    let c = gs20::compute(&cal).unwrap();
    cal[gs20::STORED_AT..gs20::STORED_AT + 2].copy_from_slice(&c);
    cal
}

#[test]
fn gs20_calibration_write_round_trip() {
    let sim = Sim::gs20();
    let new = edited_gs20_cal(&sim);
    let mut l = link(sim);
    let mut state = WriteState::default();
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    flash::gs20_write_cal(&mut l, &new, &mut state, &mut quiet(&mut n, &mut pr)).unwrap();
    assert!(state.erase_started);
    let sim = &l.port_mut().sim;
    assert_eq!(sim.erases, 1);
    assert!(
        sim.cal() == new.as_slice(),
        "module calibration differs from the file"
    );
    // Blank pairs are skipped, so fewer telegrams than a full 118-byte sweep.
    assert!(sim.writes < 0x10000 / 118 + 1, "{} writes", sim.writes);

    // The module answers normally afterwards, and reads back the same.
    let p = profile(Family::Gs20);
    let back = read_flash(&mut l, p, 0x090000, 0x10000, |_| {}).unwrap();
    assert!(back == new);
    assert!(check_image(p, 0x090000, &back)
        .iter()
        .all(|f| f.level <= Level::Info));
}

#[test]
fn gs20_write_at_125000_baud() {
    let sim = Sim::gs20();
    let new = edited_gs20_cal(&sim);
    let mut l = link(sim);
    l.switch_baud(TCU_ADDRESS, 125_000, 1).unwrap();
    let mut state = WriteState::default();
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    flash::gs20_write_cal(&mut l, &new, &mut state, &mut quiet(&mut n, &mut pr)).unwrap();
    l.switch_baud(TCU_ADDRESS, 9600, 1).unwrap();
    assert!(l.port_mut().sim.cal() == new.as_slice());
}

#[test]
fn gs20_write_refuses_a_bad_checksum_before_sending() {
    let sim = Sim::gs20();
    let mut new = sim.cal().to_vec();
    new[0x2000] ^= 0xFF;
    let mut l = link(sim);
    let mut state = WriteState::default();
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    let err =
        flash::gs20_write_cal(&mut l, &new, &mut state, &mut quiet(&mut n, &mut pr)).unwrap_err();
    assert!(format!("{err:#}").contains("checksum"), "{err:#}");
    assert!(!state.erase_started);
    assert_eq!(l.port_mut().sim.served, 0, "nothing may be sent");
}

#[test]
fn flash_commands_need_an_unlock() {
    let mut l = link(Sim::gs20());
    // Erase without unlocking: refused, nothing erased.
    let r = l
        .transfer(TCU_ADDRESS, &[0x07, 0x06, 0x09, 0x00, 0x00, 0x00])
        .unwrap();
    assert_eq!(r.status(), Status::Refused);
    assert_eq!(l.port_mut().sim.erases, 0);
}

#[test]
fn the_simulator_refuses_erasing_outside_the_calibration() {
    // Guards the guard: if a writer ever addressed the boot block, the
    // simulator would refuse rather than pretend.
    let mut l = link(Sim::gs20());
    let mut state = WriteState::default();
    let new = Sim::gs20().cal().to_vec();
    let mut new2 = new.clone();
    new2[0x30] ^= 1;
    let c = gs20::compute(&new2).unwrap();
    new2[gs20::STORED_AT..gs20::STORED_AT + 2].copy_from_slice(&c);
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    flash::gs20_write_cal(&mut l, &new2, &mut state, &mut quiet(&mut n, &mut pr)).unwrap();
    let r = l.transfer(TCU_ADDRESS, &[0x05]).unwrap();
    assert_eq!(r.status(), Status::Ok);
    let r = l
        .transfer(TCU_ADDRESS, &[0x07, 0x06, 0x08, 0x00, 0x00, 0x00])
        .unwrap();
    assert_eq!(r.status(), Status::Refused);
}

// ---- MS43 write ----

fn ms43_sum_ref(sim: &Sim) -> Vec<u8> {
    let r = ms43::SUM_REF_AT as usize;
    sim.image[r..r + ms43::SUM_REF_LEN].to_vec()
}

#[test]
fn ms43_calibration_write_round_trip() {
    let sim = Sim::ms43();
    let sum_ref = ms43_sum_ref(&sim);
    let mut new = sim.cal().to_vec();
    for b in &mut new[0x100..0x180] {
        *b ^= 0x5A;
    }
    new[0x9000] = 0xFF; // and a block that becomes partly blank
    let new = ms43::fix_cal(&new, &sum_ref).unwrap();
    assert_eq!(ms43::cal_valid(&new, &sum_ref), Some(true));

    let mut l = link(sim);
    let mut state = WriteState::default();
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    flash::ms43_write_cal(&mut l, &new, &mut state, &mut quiet(&mut n, &mut pr)).unwrap();
    let sim = &l.port_mut().sim;
    assert_eq!(sim.erases, 1);
    assert!(sim.cal()[..MS43_CAL_WRITE_LEN] == new[..MS43_CAL_WRITE_LEN]);
    // The DME's own checksum test passed inside the writer; check it here too.
    assert_eq!(ms43::cal_valid(sim.cal(), &sum_ref), Some(true));

    // A full read of the result passes every check, including the checksums.
    let p = profile(Family::Ms43);
    let full = read_flash(&mut l, p, 0, 0x80000, |_| {}).unwrap();
    let f = check_image(p, 0, &full);
    assert!(f.iter().any(|f| f.what.contains("word sum")), "{f:?}");
    assert!(f.iter().all(|f| f.level <= Level::Info), "{f:?}");
}

#[test]
fn ms43_write_with_wrong_checksum_is_caught_by_the_dme_self_test() {
    let sim = Sim::ms43();
    let mut new = sim.cal().to_vec();
    new[0x100] ^= 0x01; // checksums now wrong, deliberately not fixed
    let mut l = link(sim);
    let mut state = WriteState::default();
    let (mut n, mut pr) = (|_: &str| {}, |_: usize, _: usize| {});
    let err =
        flash::ms43_write_cal(&mut l, &new, &mut state, &mut quiet(&mut n, &mut pr)).unwrap_err();
    assert!(format!("{err:#}").contains("checksum"), "{err:#}");
    assert!(state.erase_started);
}

#[test]
fn ms43_checks_flag_a_bad_checksum_in_a_full_image() {
    let mut img = Sim::ms43().image;
    img[0x70100] ^= 1;
    let f = check_image(profile(Family::Ms43), 0, &img);
    assert!(
        f.iter()
            .any(|f| f.level == Level::Fail && f.what.contains("CRC")),
        "{f:?}"
    );
}

#[test]
fn wrong_unlock_key_is_refused() {
    let mut l = link(Sim::gs20());
    l.transfer(TCU_ADDRESS, &[0x05]).unwrap();
    let challenge = l
        .transfer(TCU_ADDRESS, &[0x90, 0x42, 0x4D, 0x57, 0x03])
        .unwrap();
    assert_eq!(challenge.bytes().len(), 46);
    let mut key = flash::unlock_key(challenge.bytes(), 0x03).unwrap();
    key[0] ^= 1;
    let r = l
        .transfer(TCU_ADDRESS, &[0x90, key[0], key[1], key[2], key[3]])
        .unwrap();
    assert_eq!(r.status(), Status::Refused);
}
