# E46 Garage Remote

The web server runs on the computer with the HX D-CAN adapter. It uses a local copy of the desktop app with a cancellation check added to the door switch pulse. The original desktop shortcut still works. Use one app at a time.

## Linux setup

Use Python 3 with pyserial, OpenSSL, NetworkManager and systemd. GTK 3 and PyGObject are needed for the desktop interface. The server expects Wi-Fi interface `wld0`. Update the interface in `server.py` if yours differs. The diagnostic module identities and controls are specific to the original car. Verify compatibility before operating any hardware.

Clone into `~/e46-garage-remote` or adjust both paths in `e46-lan.service.example`. Replace the UUID placeholder with the trusted profile UUID from `nmcli connection show --active`. Install the edited file as `~/.config/systemd/user/e46-lan.service`, then run `systemctl --user daemon-reload` and `./start.sh`. The optional USB permissions template requires your own serial number and username. Keep the service on a trusted isolated network. There is no login.

## Connect

1. Open `.private/access.txt` on this computer. Press Ctrl+H in Files to show hidden folders. The file contains the URL and SHA-256 certificate fingerprint.
2. On the same trusted Wi-Fi, open that HTTPS URL. The certificate is self-signed. Check its SHA-256 fingerprint against the local file before accepting the certificate warning. Anyone on the subnet can operate the car, including unlocking doors.
3. Lights operate directly on the vehicle. Vehicle commands require a single accessible HX adapter. If USB access is missing, use the original desktop app to grant access, then close it.

## Service

The enabled e46-lan user service starts at boot via systemd lingering, waits for the saved trusted Wi-Fi profile and restarts when its address changes. Check .private/access.txt for the current URL. Anyone on that subnet can operate the car without signing in.

Use `systemctl --user status e46-lan` to check it and `systemctl --user stop e46-lan` to stop until the next boot. Run `./start.sh` to start again. Use `systemctl --user disable --now e46-lan` to turn off automatic startup. The installed unit lives in ~/.config/systemd/user/e46-lan.service.

The server binds to the private IPv4 address of wld0 on TCP 8443 and accepts only that subnet. Keep it off shared networks. Do not forward the port. Client isolation or a firewall can block other devices. No firewall settings were changed. Keep .private out of shared copies.

## Operation

Park off road, apply the parking brake and stay at the car with physical switches within reach. Keep openings clear throughout movement. Anti-pinch protection is unverified. Check passenger glass and locks visually. Keep keys with you. For lamp tests use ignition II with engine off, lights off and doors closed. Keep beams away from people and traffic.

Stop or Escape requests cancellation of movement and lamp tests. Closing or leaving the tab requests cancellation, and the server expires the active control after 1.5 seconds without a heartbeat. Allow time for serial operations and release. An issued lock pulse cannot be undone by Stop. Diagnostics run to completion. Communication loss can prevent release. Keep the adapter plugged in, watch the vehicle and verify normal operation before driving.

The latest operation log is held in memory and shared by connected clients. Automatic voltage readings preserve the log. While the app is visible, monitoring samples GM5 supply about every 10 seconds, deferring during scans and movement. The panel marks readings over 25 seconds old as paused. In-app alerts appear at 12.2 V or below, with a stronger warning at 12.0 V and a high warning at 15.0 V. Likely charging at 13.2–14.9 V is an estimate. Voltage cannot measure current or remaining capacity. Close the page to stop polling the car.

## Checks

Run `/usr/bin/python3 -m unittest` for simulated controls. Run `/usr/bin/python3 check.py` against an idle service to check TLS, origin checks and a cable-free lighting preview.

## Lighting
Select Lights and tap a switch to operate that group immediately without confirmation. Tap it again to release control. Only one group can run at once. Leaving the tab, losing focus or losing the heartbeat requests release. The switch shows the request, not physical bulb status. Set the dial to 0 before starting. The LSZ on this vehicle accepts the low-beam command 00 06 00 and reports 00 30 00. The dashboard comparison showed 02 48 0a for parking plus plate and 02 78 0a for dipped beams. A module response alone cannot confirm that each bulb works.

## Windscreen
Body → Front wipers requests the GM5 stalk input for up to 10 seconds. Tap Off or Stop to release early. Spray requests a single short wash and may also trigger wiping. Normal parking and any follow-up wipes are controlled by the car. Use only while parked with ignition II, stalk off, wet unobstructed glass, washer fluid available and hands clear. Check blade position after use. The app checks for active switch, relay and pump signals before starting. These controls were tested in simulation only.

## Toot
Body → Toot sends one short pulse to the alarm siren. It requires an unlocked car with idle alarm signals. The server allows one request every five seconds. The pulse cannot be recalled once sent. Anyone on the allowed subnet can use this button.

Web lock commands send one chirp after GM5 reports Locked and two after Unlocked. No change, an active alarm signal or lost browser contact suppresses feedback. Standalone Toot keeps its own five-second cooldown.

## MS43 Backup Studio

Open the desktop launcher or run `/usr/bin/python3 ms43_app.py` from this directory. The desktop app is separate from the LAN controls. It recognises this vehicle's saved identification response and firmware 430066.

- For a read, park with the engine off and ignition II, use a stable supply, close the web app to stop polling, and connect one HX adapter. Identify ECU checks the identity before any backup. Only one diagnostic client can use the cable at a time.
- Read / resume imports the original 77,344 bytes of interrupted progress. Previously saved ranges are sampled against the ECU before continuing. Pause after a block or reconnect after a disconnect and use the same button. Use Compare with ECU after completion for a byte-by-byte read of all accessible regions. Compare starts over if interrupted.
- The 512 KiB MS4X-style image represents 504 KiB read from the car. The protected 8 KiB region is filled with FF. A 64 KiB calibration alone is not a complete restore image.
- Validate image checks size, firmware markers, CRC ranges and an existing matching SHA-256 manifest when present. CRC checks cannot prove authenticity, compatibility for flashing or that software is factory original. Compare with ECU checks for differences without writing to the ECU.
- Export verified copy creates a timestamped directory in ECU-backups with a new binary, SHA-256 and JSON report. Partial reads stay in hidden checkpoint directories. Back up completed files on a second device. The original partial read is retained.
- The app cannot program or erase the DME. If the official Linux MS4X executable is installed at /opt/ms4x-flasher/ms4x-flasher with the host CPU architecture, a separate launcher appears. That program runs independently and must perform its own validation. No file is passed automatically.

### Offline writer
Rehearse local write checks an image against an existing SHA-256 record, writes a temporary file, reads it back byte for byte and rechecks its integrity. The temporary file is discarded and a report is saved under ECU-backups/Offline. No serial connection is used. A hash stored alongside a file establishes consistency, not authenticity.

Restore calibration to file requires a complete 512 KiB masked backup for firmware 430066 and the original 64 KiB calibration with its recorded digest. It creates a new local copy with the original calibration, checks the CRCs and supplemental monitor word sums, and checks all other bytes are unchanged. It never overwrites the inputs or corrects checksums. It rejects mismatches. Only synthetic full images have been tested. No report certifies a file for installation.

These operations do not exercise ECU programming, electrical supply, interrupted-write recovery or a physical ECU read-back. The app has no live programming backend.

Private MS43 identification data, calibration backups and third-party runtime files are excluded. MS43 identification-dependent reads require a verified local MS43-identification.txt file. Tests requiring the original calibration skip when it is absent.
