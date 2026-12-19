//! One DS2 exchange over a half-duplex K line.
//!
//! The K line hears its own transmission, so a normal KKL/FTDI cable returns
//! every byte we send before the ECU's reply. Each exchange therefore reads
//! and checks that echo, then reads the reply's two-byte header and exactly
//! the number of bytes the length byte announces.

use crate::frame::{self, hex, hex_limit, Reply, Status};
use anyhow::{anyhow, bail, Context, Result};
use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Something bytes can be exchanged over: a serial port, a pty, or a test double.
pub trait Port: Read + Write {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    fn discard_input(&mut self) -> io::Result<()>;
    fn set_baud(&mut self, baud: u32) -> io::Result<()>;
}

impl Port for Box<dyn serialport::SerialPort> {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        (**self).set_timeout(timeout).map_err(io::Error::from)
    }

    fn discard_input(&mut self) -> io::Result<()> {
        (**self)
            .clear(serialport::ClearBuffer::Input)
            .map_err(io::Error::from)
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        (**self).set_baud_rate(baud).map_err(io::Error::from)
    }
}

/// What a flash-session exchange will take besides OK.
#[derive(Clone, Copy, Debug, Default)]
pub struct Accept {
    pub busy: bool,
    pub refused: bool,
}

#[derive(Clone, Debug)]
pub struct LinkOptions {
    /// Expect our own bytes back before the reply (true for K-line cables).
    pub echo: bool,
    /// Deadline for one whole exchange (echo + reply).
    pub timeout: Duration,
    /// Pause after every exchange; the ECU needs a breath between telegrams.
    pub gap: Duration,
    /// Extra attempts after a failed or busy exchange.
    pub retries: u32,
    pub retry_delay: Duration,
    /// Print every exchange to stderr.
    pub trace: bool,
    /// The line rate the port was opened at.
    pub baud: u32,
}

impl Default for LinkOptions {
    fn default() -> Self {
        LinkOptions {
            echo: true,
            timeout: Duration::from_millis(3000),
            gap: Duration::from_millis(30),
            retries: 3,
            retry_delay: Duration::from_millis(100),
            trace: false,
            baud: 9600,
        }
    }
}

pub struct Link<P: Port> {
    port: P,
    opts: LinkOptions,
    baud: u32,
}

impl<P: Port> Link<P> {
    pub fn new(port: P, opts: LinkOptions) -> Self {
        let baud = opts.baud;
        Link { port, opts, baud }
    }

    pub fn options(&self) -> &LinkOptions {
        &self.opts
    }

    /// The rate the link is running at now.
    pub fn baud(&self) -> u32 {
        self.baud
    }

    pub fn port_mut(&mut self) -> &mut P {
        &mut self.port
    }

    /// Sends one telegram and returns the checksum-verified reply, whatever
    /// its status. No retries.
    pub fn transfer(&mut self, address: u8, payload: &[u8]) -> Result<Reply> {
        let timeout = self.opts.timeout;
        self.transfer_timeout(address, payload, timeout)
    }

    /// As `transfer`, with its own deadline (an erase can take a minute).
    pub fn transfer_timeout(
        &mut self,
        address: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Reply> {
        let result = self.transfer_inner(address, payload, timeout);
        sleep(self.opts.gap);
        result
    }

    /// One exchange for a flash session: retried on transport errors, and
    /// returned when the status is OK or one the caller accepts. Any other
    /// status is an error at once.
    pub fn exchange(
        &mut self,
        address: u8,
        payload: &[u8],
        timeout: Duration,
        accept: Accept,
        what: &str,
    ) -> Result<Reply> {
        let mut last: Option<anyhow::Error> = None;
        let attempts = self.opts.retries + 1;
        for attempt in 0..attempts {
            if attempt > 0 {
                sleep(self.opts.retry_delay);
            }
            match self.transfer_timeout(address, payload, timeout) {
                Ok(reply) => {
                    let st = reply.status();
                    if st == Status::Ok
                        || (accept.busy && st == Status::Busy)
                        || (accept.refused && st == Status::Refused)
                    {
                        return Ok(reply);
                    }
                    bail!(
                        "module {address:02X} answered {st} to the {what} request: {}",
                        hex_limit(reply.bytes(), 16)
                    );
                }
                Err(e) => {
                    if self.opts.trace {
                        eprintln!("  !! {what} attempt {}: {e:#}", attempt + 1);
                    }
                    last = Some(e);
                }
            }
        }
        Err(last
            .unwrap_or_else(|| anyhow!("no attempts made"))
            .context(format!(
                "the {what} request failed after {attempts} attempts"
            )))
    }

    /// Asks the module to change line rate, then follows it (DS2 command
    /// 0x91 + 24-bit rate + a per-module flag). The request is acknowledged
    /// at the old rate and only then do both sides change. An acknowledgement
    /// can be lost while the module still switches, so afterwards the new
    /// rate is tried, then the old one, and the link keeps whichever the
    /// module answers an ident on.
    pub fn switch_baud(&mut self, address: u8, baud: u32, flag: u8) -> Result<()> {
        if baud == self.baud {
            return Ok(());
        }
        let previous = self.baud;
        let [_, b2, b1, b0] = baud.to_be_bytes();
        let acked = matches!(
            self.transfer(address, &[0x91, b2, b1, b0, flag]),
            Ok(r) if r.status() == Status::Ok
        );
        if self.settle(address, baud)? {
            return Ok(());
        }
        if self.settle(address, previous)? {
            bail!("module {address:02X} did not change to {baud} baud; still at {previous}");
        }
        bail!(
            "module {address:02X} stopped answering after a baud change{}; cycle the ignition and reconnect",
            if acked { " it had acknowledged" } else { "" }
        )
    }

    /// Moves the port to `baud` and checks the module answers an ident there.
    fn settle(&mut self, address: u8, baud: u32) -> Result<bool> {
        self.port
            .set_baud(baud)
            .with_context(|| format!("setting the serial port to {baud} baud"))?;
        self.baud = baud;
        let _ = self.port.discard_input();
        sleep(self.opts.gap);
        Ok(matches!(
            self.transfer_timeout(address, &[0x00], Duration::from_millis(1500)),
            Ok(r) if r.status() == Status::Ok
        ))
    }

    fn transfer_inner(&mut self, address: u8, payload: &[u8], timeout: Duration) -> Result<Reply> {
        let telegram = frame::build(address, payload)?;

        // Stale bytes from an earlier, failed exchange would shift the framing.
        let _ = self.port.discard_input();
        self.port
            .write_all(&telegram)
            .context("writing to the serial port")?;
        self.port.flush().context("flushing the serial port")?;

        let deadline = Instant::now() + timeout;

        if self.opts.echo {
            let mut echo = vec![0u8; telegram.len()];
            self.read_exact_by(&mut echo, deadline, "echo of our request")?;
            if echo != telegram {
                bail!(
                    "echo mismatch: sent {} but heard {} (if your interface does not echo, use --no-echo)",
                    hex(&telegram),
                    hex(&echo)
                );
            }
        }

        let mut header = [0u8; 2];
        self.read_exact_by(&mut header, deadline, "reply header")?;
        let total = header[1] as usize;
        if total < frame::MIN_REPLY_LEN {
            bail!(
                "reply announced an impossible length of {total} bytes (header {})",
                hex(&header)
            );
        }
        let mut bytes = vec![0u8; total];
        bytes[..2].copy_from_slice(&header);
        self.read_exact_by(&mut bytes[2..], deadline, "reply body")?;

        if self.opts.trace {
            eprintln!("  -> {}\n  <- {}", hex(&telegram), hex_limit(&bytes, 24));
        }

        let reply = Reply::parse(bytes)?;
        if reply.address() != address {
            bail!(
                "reply came from address {:02X}, expected {address:02X}",
                reply.address()
            );
        }
        Ok(reply)
    }

    /// Sends a telegram until the ECU answers OK, retrying timeouts, garbled
    /// replies and BUSY. A refusal or unsupported command is returned as an
    /// error at once: asking again would get the same answer.
    pub fn request(&mut self, address: u8, payload: &[u8]) -> Result<Reply> {
        let mut last: Option<anyhow::Error> = None;
        let attempts = self.opts.retries + 1;
        for attempt in 0..attempts {
            if attempt > 0 {
                sleep(self.opts.retry_delay);
            }
            match self.transfer(address, payload) {
                Ok(reply) => match reply.status() {
                    Status::Ok => return Ok(reply),
                    Status::Busy => last = Some(anyhow!("ECU answered BUSY")),
                    other => bail!("ECU {address:02X} answered {other} to {}", hex(payload)),
                },
                Err(e) => {
                    if self.opts.trace {
                        eprintln!("  !! attempt {}: {e:#}", attempt + 1);
                    }
                    last = Some(e);
                }
            }
        }
        Err(last
            .unwrap_or_else(|| anyhow!("no attempts made"))
            .context(format!(
                "no OK reply to {} after {attempts} attempts",
                hex(payload)
            )))
    }

    fn read_exact_by(&mut self, buf: &mut [u8], deadline: Instant, what: &str) -> Result<()> {
        let mut got = 0;
        while got < buf.len() {
            let now = Instant::now();
            if now >= deadline {
                bail!(
                    "timed out waiting for the {what} ({got} of {} bytes). Check the cable, the port and that the ignition is on",
                    buf.len()
                );
            }
            self.port.set_read_timeout(deadline - now)?;
            match self.port.read(&mut buf[got..]) {
                Ok(0) => sleep(Duration::from_millis(1)),
                Ok(n) => got += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e).context(format!("reading the {what}")),
            }
        }
        Ok(())
    }
}
