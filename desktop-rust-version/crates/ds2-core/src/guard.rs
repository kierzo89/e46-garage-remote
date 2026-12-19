//! Holding off Ctrl-C while a calibration is being written.
//!
//! Stopping between the erase and the commit leaves the calibration erased
//! or half written. While a [`WriteGuard`] is installed, SIGINT (Ctrl-C),
//! SIGTERM, SIGHUP (terminal closed) and SIGQUIT (Ctrl-\) are caught and
//! counted instead of ending the process:
//!
//! - before the erase they mean "stop": the writer checks [`WriteGuard::interrupted`]
//!   at its last checkpoint and gives up with nothing erased;
//! - once [`WriteGuard::protect`] has been called (just before the erase),
//!   they are held and the write finishes.
//!
//! A caught signal interrupts a blocking serial poll with EINTR; the link
//! retries those, so the exchange in flight carries on. SIGKILL and a power
//! cut cannot be held off by any program.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static COUNT: AtomicUsize = AtomicUsize::new(0);
static PROTECTED: AtomicBool = AtomicBool::new(false);

const SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

const HELD: &[u8] =
    b"\n[ds2] Interrupt held: the calibration is being written, and stopping now would \
leave it erased. The write will finish first; nothing else will run after it.\n";
const STOPPING: &[u8] =
    b"\n[ds2] Interrupt received: stopping before anything is sent to the flash.\n";

extern "C" fn on_signal(_sig: libc::c_int) {
    // Only async-signal-safe work here: an atomic update and write(2).
    // Say it once; pressing Ctrl-C again should not flood the terminal.
    if COUNT.fetch_add(1, Ordering::SeqCst) > 0 {
        return;
    }
    let msg = if PROTECTED.load(Ordering::SeqCst) {
        HELD
    } else {
        STOPPING
    };
    // SAFETY: write(2) is async-signal-safe; the buffer is a static.
    unsafe {
        libc::write(2, msg.as_ptr().cast(), msg.len());
    }
}

/// Catches the terminating signals until dropped, then restores whatever
/// handlers were there before. Install one at a time.
pub struct WriteGuard {
    old: Vec<(libc::c_int, libc::sigaction)>,
}

impl WriteGuard {
    pub fn install() -> io::Result<Self> {
        COUNT.store(0, Ordering::SeqCst);
        PROTECTED.store(false, Ordering::SeqCst);
        let mut guard = WriteGuard { old: Vec::new() };
        for sig in SIGNALS {
            // SAFETY: plain sigaction(2) calls on zero-initialised structs;
            // the handler only touches atomics and write(2).
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                sa.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut sa.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, &sa, &mut old) != 0 {
                    return Err(io::Error::last_os_error()); // Drop restores the rest
                }
                guard.old.push((sig, old));
            }
        }
        Ok(guard)
    }

    /// From here on, signals are held instead of stopping the write.
    pub fn protect(&self) {
        PROTECTED.store(true, Ordering::SeqCst);
    }

    /// How many terminating signals arrived since the guard was installed.
    pub fn count(&self) -> usize {
        COUNT.load(Ordering::SeqCst)
    }

    pub fn interrupted(&self) -> bool {
        self.count() > 0
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        for (sig, old) in self.old.drain(..).rev() {
            // SAFETY: restoring the handler sigaction returned earlier.
            unsafe {
                libc::sigaction(sig, &old, std::ptr::null_mut());
            }
        }
        PROTECTED.store(false, Ordering::SeqCst);
    }
}

/// The error a write returns when the user asked it to stop; `main` exits
/// with status 130 for it, as a shell does for Ctrl-C.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Interrupted {}
