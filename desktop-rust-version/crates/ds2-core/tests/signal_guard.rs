//! The write guard: signals before the erase stop cleanly, signals after it
//! are held, and serial polls interrupted by a signal are retried.
#![cfg(target_os = "linux")]

use ms4x_ds2::dump::read_flash;
use ms4x_ds2::ecu::{profile, Family};
use ms4x_ds2::flash::{self, Callbacks, WriteState};
use ms4x_ds2::gs20;
use ms4x_ds2::guard::{Interrupted, WriteGuard};
use ms4x_ds2::link::{Link, LinkOptions};
use ms4x_ds2::sim::{serve, Sim, SimPort};
use serialport::{DataBits, Parity, SerialPort, StopBits};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The guard is process-wide; these tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn opts() -> LinkOptions {
    LinkOptions {
        timeout: Duration::from_millis(200),
        gap: Duration::ZERO,
        retry_delay: Duration::ZERO,
        ..LinkOptions::default()
    }
}

fn edited_cal(sim: &Sim) -> Vec<u8> {
    let mut cal = sim.cal().to_vec();
    cal[0x1234] ^= 0xA5;
    let c = gs20::compute(&cal).unwrap();
    cal[gs20::STORED_AT..gs20::STORED_AT + 2].copy_from_slice(&c);
    cal
}

fn current_handler(sig: libc::c_int) -> libc::sighandler_t {
    unsafe {
        let mut cur: libc::sigaction = std::mem::zeroed();
        libc::sigaction(sig, std::ptr::null(), &mut cur);
        cur.sa_sigaction
    }
}

#[test]
fn signals_after_the_erase_are_held_and_the_write_finishes() {
    let _turn = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sim = Sim::gs20();
    let new = edited_cal(&sim);
    let mut link = Link::new(SimPort::new(sim), opts());

    let guard = WriteGuard::install().unwrap();
    let mut before_erase = || -> anyhow::Result<()> {
        guard.protect();
        Ok(())
    };
    let mut raised = false;
    let mut progress = |_: usize, _: usize| {
        if !raised {
            raised = true;
            // Ctrl-C, then the terminal closing, in the middle of the write.
            unsafe {
                libc::raise(libc::SIGINT);
                libc::raise(libc::SIGHUP);
            }
        }
    };
    let mut note = |_: &str| {};
    let mut cb = Callbacks {
        note: &mut note,
        progress: &mut progress,
        before_erase: &mut before_erase,
    };
    let mut state = WriteState::default();
    flash::gs20_write_cal(&mut link, &new, &mut state, &mut cb).unwrap();
    assert_eq!(guard.count(), 2, "both signals were caught");
    drop(guard);

    assert!(
        link.port_mut().sim.cal() == new.as_slice(),
        "the write completed"
    );
    assert_eq!(
        current_handler(libc::SIGINT),
        libc::SIG_DFL,
        "handler restored"
    );
    assert_eq!(
        current_handler(libc::SIGHUP),
        libc::SIG_DFL,
        "handler restored"
    );
}

#[test]
fn a_signal_before_the_erase_stops_with_nothing_erased() {
    let _turn = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sim = Sim::gs20();
    let before = sim.cal().to_vec();
    let new = edited_cal(&sim);
    let mut link = Link::new(SimPort::new(sim), opts());

    let guard = WriteGuard::install().unwrap();
    unsafe {
        libc::raise(libc::SIGINT);
    }
    let mut before_erase = || -> anyhow::Result<()> {
        if guard.interrupted() {
            return Err(anyhow::Error::new(Interrupted));
        }
        guard.protect();
        Ok(())
    };
    let (mut note, mut progress) = (|_: &str| {}, |_: usize, _: usize| {});
    let mut cb = Callbacks {
        note: &mut note,
        progress: &mut progress,
        before_erase: &mut before_erase,
    };
    let mut state = WriteState::default();
    let err = flash::gs20_write_cal(&mut link, &new, &mut state, &mut cb).unwrap_err();
    drop(guard);

    assert!(err.downcast_ref::<Interrupted>().is_some(), "{err:#}");
    assert!(!state.erase_started);
    let sim = &link.port_mut().sim;
    assert_eq!(sim.erases, 0);
    assert!(sim.cal() == before.as_slice(), "the module is untouched");
}

#[test]
fn serial_polls_interrupted_by_signals_are_retried() {
    // A caught signal makes the serial port's ppoll() fail with EINTR. Fire
    // SIGINT at the process continuously during a real pty transfer: every
    // exchange must still complete and the data must be intact.
    let _turn = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sim = Sim::gs20();
    let expected = sim.cal().to_vec();
    let (mut master, slave) = serialport::TTYPort::pair().unwrap();
    let path = slave.name().unwrap();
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
        .unwrap();
    let mut link = Link::new(port, opts());

    let guard = WriteGuard::install().unwrap();
    guard.protect();
    let stop = Arc::new(AtomicBool::new(false));
    let firing = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                unsafe {
                    libc::kill(libc::getpid(), libc::SIGINT);
                }
                std::thread::sleep(Duration::from_micros(300));
            }
        })
    };
    let p = profile(Family::Gs20);
    let got = read_flash(&mut link, p, 0x090000, 0x10000, |_| {});
    stop.store(true, Ordering::SeqCst);
    firing.join().unwrap();
    let count = guard.count();
    drop(guard);

    let got = got.expect("the transfer survives a stream of signals");
    assert!(got == expected);
    assert!(count >= 20, "only {count} signals were delivered");
}
