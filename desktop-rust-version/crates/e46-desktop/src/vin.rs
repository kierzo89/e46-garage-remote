//! Mode 09 PID 02 over the same K-line as DS2, before the DS2 port opens.
//! Based on the repository's e46.py Scanner and read_vin.py.
use serialport::SerialPort;
use std::{
    collections::BTreeMap,
    io,
    thread::sleep,
    time::{Duration, Instant},
};

pub fn valid(s: &str) -> bool {
    s.len() == 17
        && s.bytes()
            .all(|b| matches!(b,b'A'..=b'H'|b'J'..=b'N'|b'P'|b'R'..=b'Z'|b'0'..=b'9'))
        && !s.bytes().all(|x| x == s.as_bytes()[0])
}
fn sum(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |x, y| x.wrapping_add(*y))
}
fn frames(mut raw: &[u8], kwp: bool) -> Option<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    while !raw.is_empty() {
        if raw.len() < 5 {
            return None;
        }
        let (start, end) = if kwp {
            if raw[0] & 0xc0 != 0x80 || raw[1] != 0xf1 {
                return None;
            }
            let n = (raw[0] & 63) as usize;
            if n == 0 {
                (4, 5 + raw[3] as usize)
            } else {
                (3, 4 + n)
            }
        } else {
            if raw[..2] != [0x48, 0x6b] {
                return None;
            }
            (
                3,
                match raw[3] {
                    0x7f => 7,
                    0x41 => 10,
                    0x49 => 11,
                    _ => return None,
                },
            )
        };
        if end <= start + 1 || end > raw.len() || sum(&raw[..end - 1]) != raw[end - 1] {
            return None;
        }
        out.push((raw[2], &raw[start..end - 1]));
        raw = &raw[end..];
    }
    Some(out)
}
fn decode(raw: &[u8], kwp: bool) -> Option<String> {
    let mut parts = BTreeMap::new();
    let mut vins = std::collections::BTreeSet::new();
    for (ecu, p) in frames(raw, kwp)? {
        if !p.starts_with(&[0x49, 2]) {
            continue;
        }
        match p.len() {
            7 if (1..=5).contains(&p[2]) => {
                let group = parts.entry(ecu).or_insert([None; 5]);
                let slot = &mut group[p[2] as usize - 1];
                if slot.replace(&p[3..]).is_some_and(|old| old != &p[3..]) {
                    return None;
                }
            }
            20 if p[2] == 1 => {
                vins.insert(p[3..].to_vec());
            }
            19 => {
                vins.insert(p[2..].to_vec());
            }
            _ => return None,
        }
    }
    for group in parts.values() {
        if group.iter().all(Option::is_some) {
            let bytes: Vec<u8> = group
                .iter()
                .flatten()
                .flat_map(|x| x.iter().copied())
                .collect();
            if bytes[..3] != [0; 3] {
                return None;
            }
            vins.insert(bytes[3..].to_vec());
        }
    }
    if vins.len() != 1 {
        return None;
    }
    let s = String::from_utf8(vins.pop_first()?).ok()?;
    valid(&s).then_some(s)
}
fn ms(t: u64) -> Duration {
    Duration::from_millis(t)
}
fn receive(port: &mut dyn SerialPort, limit: u64) -> io::Result<Vec<u8>> {
    let end = Instant::now() + ms(limit);
    let mut idle = end;
    let mut buf = [0; 256];
    let mut data = vec![];
    while Instant::now() < idle.min(end) && data.len() < 4096 {
        match port.read(&mut buf) {
            Ok(n) if n > 0 => {
                data.extend_from_slice(&buf[..n]);
                idle = Instant::now() + ms(150);
            }
            Err(e) if e.kind() != io::ErrorKind::TimedOut => return Err(e),
            _ => {}
        }
    }
    Ok(data)
}
fn exchange(port: &mut dyn SerialPort, mut request: Vec<u8>, fast: bool) -> io::Result<Vec<u8>> {
    request.push(sum(&request));
    if fast {
        port.write_all(&request)?
    } else {
        sleep(ms(65));
        port.clear(serialport::ClearBuffer::Input)?;
        for b in &request {
            port.write_all(&[*b])?;
            sleep(ms(6));
        }
    }
    let data = receive(port, 1600)?;
    Ok(data
        .strip_prefix(request.as_slice())
        .unwrap_or(&data)
        .to_vec())
}
fn wake(port: &mut dyn SerialPort, fast: bool) -> io::Result<Option<bool>> {
    sleep(ms(450));
    port.clear(serialport::ClearBuffer::Input)?;
    let t = Instant::now();
    if fast {
        port.set_break()?;
        sleep(ms(25));
        port.clear_break()?;
        sleep((t + ms(50)).saturating_duration_since(Instant::now()));
        port.clear(serialport::ClearBuffer::Input)?;
        let raw = exchange(port, vec![0xc1, 0x33, 0xf1, 0x81], true)?;
        return Ok(frames(&raw, true)
            .is_some_and(|f| f.iter().any(|(_, p)| p.len() == 3 && p[0] == 0xc1))
            .then_some(true));
    }
    // ISO 9141 slow init: 0x33 at five baud with start and stop bits.
    for (i, bit) in [0, 1, 1, 0, 0, 1, 1, 0, 0, 1].into_iter().enumerate() {
        if bit == 0 {
            port.set_break()?
        } else {
            port.clear_break()?
        }
        sleep((t + ms(200 * (i as u64 + 1))).saturating_duration_since(Instant::now()));
    }
    let until = Instant::now() + ms(650);
    let mut keys = [0u8; 3];
    while Instant::now() < until {
        let mut b = [0];
        match port.read(&mut b) {
            Ok(1) => {
                keys.rotate_left(1);
                keys[2] = b[0];
                if keys[0] == 0x55 {
                    break;
                }
            }
            Err(e) if e.kind() != io::ErrorKind::TimedOut => return Err(e),
            _ => {}
        }
    }
    if keys[0] != 0x55 || !(keys[1] == 143 || keys[1..] == [8, 8] || keys[1..] == [148, 148]) {
        return Ok(None);
    }
    sleep(ms(30));
    port.write_all(&[!keys[2]])?;
    Ok(receive(port, 650)?
        .ends_with(&[0xcc])
        .then_some(keys[1] == 143))
}
pub fn read(path: &str) -> Option<String> {
    let mut p = serialport::new(path, 10400).timeout(ms(5)).open().ok()?;
    let port = &mut *p;
    let _ = port.write_data_terminal_ready(true);
    let _ = port.write_request_to_send(true);
    for fast in [false, true] {
        let reply = wake(port, fast);
        let _ = port.clear_break();
        let Some(kwp) = reply.ok()? else { continue };
        let mut ask = |mode, pid| {
            exchange(
                port,
                if kwp {
                    vec![0xc2, 0x33, 0xf1, mode, pid]
                } else {
                    vec![0x68, 0x6a, 0xf1, mode, pid]
                },
                false,
            )
        };
        let check = ask(1, 0).ok()?;
        if !frames(&check, kwp).is_some_and(|f| {
            f.iter()
                .any(|(_, p)| p.len() == 6 && p.starts_with(&[0x41, 0]))
        }) {
            continue;
        }
        let response = ask(9, 2).ok()?;
        // Let the OBD session go idle before switching back to DS2.
        sleep(ms(5100));
        return decode(&response, kwp);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    const VIN: &str = "WBAAA12345AB12345";
    fn packet(mut b: Vec<u8>) -> Vec<u8> {
        b.push(sum(&b));
        b
    }
    fn iso() -> Vec<Vec<u8>> {
        let padded = [&[0; 3][..], VIN.as_bytes()].concat();
        padded
            .chunks(4)
            .enumerate()
            .map(|(i, data)| packet([&[0x48, 0x6b, 0x10, 0x49, 2, i as u8 + 1][..], data].concat()))
            .collect()
    }
    #[test]
    fn iso_order_and_integrity() {
        let mut f = iso();
        f.reverse();
        assert_eq!(decode(&f.concat(), false).as_deref(), Some(VIN));
        assert_eq!(decode(&f[1..].concat(), false), None);
        f[0][6] ^= 1;
        assert_eq!(decode(&f.concat(), false), None);
    }
    #[test]
    fn no_mixing_controllers() {
        let mut f = iso();
        f[0][2] += 1;
        f[0][10] = sum(&f[0][..10]);
        assert_eq!(decode(&f.concat(), false), None);
    }
    #[test]
    fn kwp_vin() {
        let mut p = packet([&[0x94, 0xf1, 0x10, 0x49, 2, 1][..], VIN.as_bytes()].concat());
        assert_eq!(decode(&p, true).as_deref(), Some(VIN));
        p.pop();
        assert_eq!(decode(&p, true), None);
    }
    #[test]
    fn reject_invalid() {
        for v in [
            "",
            "1234567",
            "WBAAA12345AB1234I",
            "WBAAA12345AB1234Q",
            "WBAAA12345AB1234O",
            "00000000000000000",
        ] {
            assert!(!valid(v));
        }
    }
}
