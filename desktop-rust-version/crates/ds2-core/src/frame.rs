//! DS2 telegram framing.
//!
//! A telegram is `[address][length][payload...][checksum]`. The length byte
//! counts the whole telegram (address, length, payload and checksum), and the
//! checksum is the XOR of every byte before it, so a valid telegram XORs to 0.
//! A reply's payload starts with a status byte (0xA0 = OK).

use anyhow::{bail, Result};
use std::fmt;

/// Smallest valid reply: address, length, status, checksum.
pub const MIN_REPLY_LEN: usize = 4;

/// Largest telegram the one-byte length field can describe.
pub const MAX_TELEGRAM_LEN: usize = 0xFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Busy,
    Refused,
    Error,
    NotSupported,
    Other(u8),
}

impl Status {
    pub fn from_byte(b: u8) -> Self {
        match b {
            0xA0 => Status::Ok,
            0xA1 => Status::Busy,
            0xA2 => Status::Refused,
            0xB0 => Status::Error,
            0xFF => Status::NotSupported,
            other => Status::Other(other),
        }
    }

    pub fn byte(self) -> u8 {
        match self {
            Status::Ok => 0xA0,
            Status::Busy => 0xA1,
            Status::Refused => 0xA2,
            Status::Error => 0xB0,
            Status::NotSupported => 0xFF,
            Status::Other(b) => b,
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            Status::Ok => "ok",
            Status::Busy => "busy",
            Status::Refused => "refused (bad parameters)",
            Status::Error => "error",
            Status::NotSupported => "command not supported",
            Status::Other(_) => "unknown status",
        };
        write!(f, "{:02X} {}", self.byte(), what)
    }
}

/// XOR of every byte.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |acc, b| acc ^ b)
}

/// Wraps a payload in the address/length/checksum frame.
pub fn build(address: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let total = payload.len() + 3;
    if total > MAX_TELEGRAM_LEN {
        bail!(
            "payload of {} bytes does not fit in a DS2 telegram",
            payload.len()
        );
    }
    let mut t = Vec::with_capacity(total);
    t.push(address);
    t.push(total as u8);
    t.extend_from_slice(payload);
    t.push(checksum(&t));
    Ok(t)
}

/// A complete, checksum-verified reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    bytes: Vec<u8>,
}

impl Reply {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() < MIN_REPLY_LEN {
            bail!("reply too short ({} bytes): {}", bytes.len(), hex(&bytes));
        }
        if bytes[1] as usize != bytes.len() {
            bail!(
                "reply length byte says {} but {} bytes were read: {}",
                bytes[1],
                bytes.len(),
                hex(&bytes)
            );
        }
        let last = bytes.len() - 1;
        let expected = checksum(&bytes[..last]);
        if bytes[last] != expected {
            bail!(
                "reply checksum wrong (expected {expected:02X}, got {:02X}): {}",
                bytes[last],
                hex_limit(&bytes, 16)
            );
        }
        Ok(Reply { bytes })
    }

    pub fn address(&self) -> u8 {
        self.bytes[0]
    }

    pub fn status(&self) -> Status {
        Status::from_byte(self.bytes[2])
    }

    /// The bytes after the status byte, without the checksum.
    pub fn data(&self) -> &[u8] {
        &self.bytes[3..self.bytes.len() - 1]
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

pub fn hex(bytes: &[u8]) -> String {
    hex_limit(bytes, usize::MAX)
}

pub fn hex_limit(bytes: &[u8], limit: usize) -> String {
    let shown = bytes.len().min(limit);
    let mut s = bytes[..shown]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    if shown < bytes.len() {
        s.push_str(&format!(" ... (+{} bytes)", bytes.len() - shown));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ident_request_matches_known_telegram() {
        // 12 04 00 16 is the widely documented MS4x ident request.
        assert_eq!(build(0x12, &[0x00]).unwrap(), vec![0x12, 0x04, 0x00, 0x16]);
    }

    #[test]
    fn status_block_request_matches_known_telegram() {
        // 12 05 0B 03 1F: MS4x "general values" request.
        assert_eq!(
            build(0x12, &[0x0B, 0x03]).unwrap(),
            vec![0x12, 0x05, 0x0B, 0x03, 0x1F]
        );
    }

    #[test]
    fn parse_accepts_valid_and_rejects_bad_checksum() {
        let good = build(0x12, &[0xA0, 0x01, 0x02]).unwrap();
        let r = Reply::parse(good.clone()).unwrap();
        assert_eq!(r.status(), Status::Ok);
        assert_eq!(r.data(), &[0x01, 0x02]);

        let mut bad = good;
        *bad.last_mut().unwrap() ^= 0x01;
        assert!(Reply::parse(bad).is_err());
    }

    #[test]
    fn parse_rejects_length_mismatch_and_short() {
        assert!(Reply::parse(vec![0x12, 0x05, 0xA0, 0xB7]).is_err());
        assert!(Reply::parse(vec![0x12, 0x03, 0x11]).is_err());
    }

    #[test]
    fn build_rejects_oversized_payload() {
        assert!(build(0x12, &[0u8; 253]).is_err());
        assert_eq!(build(0x12, &[0u8; 252]).unwrap().len(), 255);
    }
}
