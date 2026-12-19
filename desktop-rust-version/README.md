# E46 Desktop (Rust)

A Linux desktop app and command-line tool for the E46, talking DS2 over a
K-line cable (FTDI K+DCAN / "HX D-CAN", KKL):

- **Read / write:** MS43 and GS20 calibration reads and writes. Full MS43
  reads (boot, program, calibration), with GS20 transfers at 125000 baud.
- **Dumps:** a library of timestamped dumps, each with its SHA-256, origin,
  check results and a note. Verify, export, import, trash, or pick one to
  write.
- **Body controls:** central locking, all four windows, the sunroof, the
  windscreen wipers and washer, and the lights (every lamp group, a demo,
  and a preview that sends nothing).
- **Car & modules:** finds which modules answer, and shows ident and fault
  memory for the MS43/MS42, GS20, GS8.60.4, DSC, IKE and GM5.
- **Safeguards:** warnings, progress bars and status throughout, and
  protections that keep a write from being interrupted (see below).

It runs against the car, or against a built-in **simulated car** (MS43, GS20,
GM5, sunroof and light modules), so everything can be tried without one.

This is the Rust successor to this repo's Python desktop tools. The body
controls are a port of `e46.py`, keeping its behaviour and its exact
module-identity checks. The MS43 reader settings (123-byte blocks, the
program read through 0x090000, the protected 8 KB at 0xE000–0xFFFF masked
with FF) follow `ms43_store.py`, which read the real car.

## Status

Everything has been tested against the simulator, and the app on a virtual
display. **Nothing in this Rust version has been run on the car yet.**

| | Where the logic comes from | Confidence |
|---|---|---|
| Body controls | `e46.py` in this repo, worked out on the car | ported 1:1; tested on the simulated GM5/SHD/LSZ |
| MS43 reads | `ms43_store.py` (real-car reads) + BMWeb | same telegrams as the Python reader |
| MS43 checksums | BMWeb; matches `ms43_store.py` / `ms43_offline.py` offsets | cross-checked against two implementations |
| MS43 calibration **write** | BMWeb (`ms43-stock.js`) | **only ever run against an emulator, here and upstream** |
| GS20 read, write, 125000 baud | BMWeb-Flasher | verified on a car by its author, not by this app |
| GS8.60.4, DSC, IKE | DS2 ident / fault memory | flash and coding not implemented |

Check your gearbox before using GS20 functions. E46 automatics have either a
GS20 (GM 5L40-E) or a GS8.60.4 (ZF 5HP19), and both answer at 0x32. The app
only writes to, and only sends 125000 baud to, GS20 part numbers 7552700 and
7544721. It refuses any other part number before sending anything, and that
can't be overridden.

## Install

From a release `.deb` (arm64 or amd64):

```bash
sudo apt install ./e46-desktop_0.2.0_arm64.deb
```

This installs `e46-desktop` with a menu entry and the `ds2` command-line
tool. Your user needs access to the cable. Either join the group:

```bash
sudo usermod -aG dialout "$USER"
```

then log out and in again, or use the udev rule in
`/usr/share/doc/e46-desktop/99-k-line-cable.rules.example`.

## Build (Docker, Ubuntu 22.04)

```bash
docker buildx build --platform linux/arm64 --target export -o dist .   # dist/: e46-desktop, ds2, .deb
docker buildx build --platform linux/arm64 --target test .             # all tests (below)
```

Use `--platform linux/amd64` for x86 machines.

- **GUI:** linked against glibc 2.35, so it runs on Ubuntu 22.04+, Debian
  12 and Raspberry Pi OS Bookworm. X11, Wayland and OpenGL are loaded at
  run time; the `.deb` depends on the X11 libraries it needs.
- **`ds2`:** fully static.
- **Pinned inputs:** the base image by digest, `rustup-init` by sha256, the
  toolchain in `rust-toolchain.toml`, and crates by `Cargo.lock` checksums
  (`--locked`).

## Using the app

Connect the cable, choose it at the top right (names under
`/dev/serial/by-id/` show the cable), and press **Connect**. Pick
**Simulator (no car)** to try everything without a car, or start the app
with `e46-desktop --simulator`.

- **Car & modules:**
  - lists which modules answer, with part and hardware numbers
  - says whether the GM5, sunroof and light modules match the original car
    (body controls stay disabled when they don't)
  - shows ident and fault memory for each module, and the supply voltage
    (optionally live every 10 s)
- **Read / Write:**
  - reads a region, optionally twice and compared, into the dump library
  - writes a calibration from the library or a file (details below)
- **Dumps:** shows every dump with its local date and time, module,
  region, part number, size, kind (read, pre-write backup, import), check
  result and note. Per dump you can:
  - see details and the SHA-256
  - verify (re-hash, re-run checks)
  - export
  - use it for a write
  - move it to the trash
  - import a file

  Dumps live in `~/.local/share/e46-desktop/dumps/`. Each has its own
  folder with `image.bin`, `image.bin.sha256` (for `sha256sum -c`) and
  `meta.txt`. Writes are staged, synced and read back before a dump
  appears, and nothing is ever overwritten. Set `E46_DUMPS` to use another
  folder.
- **Body controls:** the controls from `e46.py`. Stop, Esc, or switching to
  another window stops movement and releases the module input.
  - Windows and the sunroof renew their input every 1.4 s and stop on
    anything unexpected.
  - The passenger front closed flag is unreliable on this car, so that pane
    asks for a visual check.
  - Lights start in preview mode, which sends nothing.
- **Log:** every telegram to and from the body modules, plus each
  operation's result. You can copy it or save it.

### What happens on a write

1. **Prepare.** Nothing is written in this step:
   - idents the module; the type and, for the GS20, the part number must
     match
   - reads the supply voltage: the GS20 reports its own, and the GM5's
     reading is used for the MS43
   - reads the current calibration and saves it to the library as a
     **pre-write backup**
   - checks that the calibration already in the module passes its
     checksums: if not, its layout isn't understood and nothing is written
   - corrects the new file's checksums and counts the bytes that differ
2. **Confirm.** A dialog lists every check, the changes and the backup,
   and warns if a laptop is on battery. "Write now" only works after you
   type `WRITE`.
3. **Write.** Seed/key unlock, erase, program, then commit (GS20) or the
   DME's own checksum self-test (MS43). Only the calibration is ever
   erased, never the boot block or the program.
4. **Verify.** Reads the calibration back and compares it with the file.

### Protections while writing

- **Window close button:** refused. A dialog explains why, and the window
  stays open until the write has finished and been verified.
- **Ctrl-C, SIGTERM, SIGHUP (logout), SIGQUIT:**
  - before the first flash command: the write stops cleanly
  - after it: the signal is held, the write completes, then the app exits
    as asked
- **Sleep:** suspend, idle sleep, the lid switch and the power key are
  blocked through `systemd-inhibit`. The app logs a warning if that isn't
  available.
- **Screen:** a red "do not close, unplug or switch off" banner shows, and
  Stop is disabled.
- **If a write fails part way:** the module is left answering on its boot
  block and can be written again, or restored from the backup.

Nothing can hold off `kill -9` or a power cut. Use a battery charger, keep
the laptop on mains, and don't touch the cable.

For reads and body controls, closing the window first stops what is
running (releasing any held inputs), then closes.

## Command-line tool

`ds2` does the same over a terminal. Run `ds2 --help` for everything. For
example:

```bash
ds2 ports
ds2 -p /dev/ttyUSB0 ident
ds2 -p /dev/ttyUSB0 read --region cal --verify
ds2 -p /dev/ttyUSB0 read --ecu gs20 --fast
ds2 -p /dev/ttyUSB0 write --ecu ms43 tune.bin --backup-dir ~/backups
ds2 check full.bin --ecu ms43
```

## Layout and tests

```
crates/ds2-core      protocol, profiles, reads, checksums, writes, body
                     controls, dump store, simulator, signal guard
crates/ds2-cli       the ds2 command
crates/e46-desktop   the desktop app (egui/eframe, OpenGL)
scripts/             CLI and GUI smoke tests
packaging/           desktop entry, icon, udev example
```

The `test` stage runs:
- **`cargo fmt`, clippy with warnings as errors, and 71 unit and
  integration tests.** These cover framing, link retries and echo, the
  baud switch, MS43/GS20 checksums against reference vectors, every flash
  region, GS20 and MS43 write round trips, signal handling (including a
  stream of signals during a real pty transfer), every body control
  against the simulated modules, and the dump store.
- **A CLI smoke test.** Real processes over a pseudo-terminal: reads, both
  writes, refusals, and SIGINT/SIGTERM sent mid-write.
- **A GUI smoke test.** The app starts on a virtual display against the
  simulator, then closes on a window-manager close request.

## Sources

The protocol details come from public, open-source work:
- [dader34/BMWeb](https://github.com/dader34/BMWeb) and
  [BMWeb-Flasher](https://github.com/dader34/BMWeb-Flasher) (GPL-3.0)
- [dader34/ms43-emu](https://github.com/dader34/ms43-emu)
- [therudywolf/gs860-5hp19](https://github.com/therudywolf/gs860-5hp19)
  (Apache-2.0)
- [pazi88/ds2](https://github.com/pazi88/ds2)
- the scripts in this repo

Nothing comes from the closed-source MS4X Flasher.

Licence: GPL-3.0-or-later (`LICENSE`), for this folder.
