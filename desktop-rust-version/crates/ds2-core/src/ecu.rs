//! What we know about each module: its DS2 address, memory layout and how
//! its stock DS2 memory read (command 0x06) is addressed.
//!
//! Addresses throughout are in the module's own address space, as the 0x06
//! read takes them (before any MS43 window mapping).
//!
//! Sources (public, open-source): BMWeb / BMWeb-Flasher (GPL-3.0) and the
//! ms43-emu notes by dader34, pazi88/ds2. Nothing here comes from the
//! closed-source ms4x_flasher binary.

use clap::ValueEnum;

/// DS2 address of the engine control unit (DME).
pub const DME_ADDRESS: u8 = 0x12;

/// DS2 address of the transmission control unit (EGS: GS20 or GS8.60).
pub const TCU_ADDRESS: u8 = 0x32;

/// DS2 addresses of the E46 chassis modules (EDIABAS groups D_0056,
/// D_0080, D_0000).
pub const DSC_ADDRESS: u8 = 0x56;
pub const IKE_ADDRESS: u8 = 0x80;
pub const GM5_ADDRESS: u8 = 0x00;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Family {
    Ms42,
    Ms43,
    Gs20,
    Gs8604,
    Dsc,
    Ike,
    Gm5,
}

pub const ALL_FAMILIES: [Family; 7] = [
    Family::Ms43,
    Family::Ms42,
    Family::Gs20,
    Family::Gs8604,
    Family::Dsc,
    Family::Ike,
    Family::Gm5,
];

#[derive(Debug)]
pub struct Region {
    pub name: &'static str,
    pub start: u32,
    pub len: u32,
    pub what: &'static str,
}

#[derive(Debug)]
pub struct Profile {
    pub family: Family,
    pub label: &'static str,
    pub address: u8,
    /// Start of the module's flash in its address space.
    pub base: u32,
    pub flash_len: u32,
    /// Most data bytes per 0x06 read.
    pub chunk: u32,
    /// A read never crosses a page of this size. MS4x: 4 KB address windows.
    /// GS20: 16 KB pages, where a crossing read wraps and returns wrong data.
    pub page: u32,
    /// The ident's hardware number, when it identifies the family.
    pub hw_nr: Option<&'static str>,
    pub regions: &'static [Region],
    /// Fixed byte patterns a healthy image carries: (address, bytes, meaning).
    pub marks: &'static [(u32, [u8; 4], &'static str)],
    /// Printed before every read: what is still unconfirmed or limited.
    pub caveat: Option<&'static str>,
    /// Faster line rate the module can be switched to (0x91), and the
    /// per-module flag byte that request carries.
    pub fast_baud: Option<(u32, u8)>,
    /// Ident BMW part numbers this tool's checks are known to hold for.
    pub known_parts: &'static [&'static str],
    /// Ranges inside the flash the module will not read: (start, len, why).
    /// Reads skip them and fill 0xFF, as MS4X-style masked backups do.
    pub masked: &'static [(u32, u32, &'static str)],
}

impl Profile {
    /// The address the stock DS2 server wants in a 0x06 read.
    ///
    /// MS43: the boot block and the calibration (0x70000+) are read at
    /// their own address, the program (0x10000-0x6FFFF) through the CPU
    /// window at 0x090000. This is the mapping e46-garage-remote's reader
    /// used on a real MS43.
    /// MS42: linear (not confirmed against a car; see `caveat`).
    /// GS20: linear 32-bit.
    pub fn read_address(&self, address: u32) -> u32 {
        match self.family {
            Family::Ms43 if (0x10000..0x70000).contains(&address) => 0x080000 + address,
            _ => address,
        }
    }

    /// The masked range that `address` falls in, if any.
    pub fn masked_at(&self, address: u32) -> Option<(u32, u32, &'static str)> {
        self.masked
            .iter()
            .copied()
            .find(|(s, l, _)| (*s..s + l).contains(&address))
    }

    /// The 0x06 read payload: command, 32-bit big-endian address, length.
    /// On MS4x the top address byte is always 0.
    pub fn read_payload(&self, address: u32, len: u32) -> [u8; 6] {
        let a = self.read_address(address).to_be_bytes();
        [0x06, a[0], a[1], a[2], a[3], len as u8]
    }

    /// Whether [start, start+len) lies inside the flash.
    pub fn contains(&self, start: u32, len: u32) -> bool {
        let end = start as u64 + len as u64;
        start >= self.base && end <= self.base as u64 + self.flash_len as u64
    }

    pub fn region(&self, name: &str) -> Option<&'static Region> {
        self.regions
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
    }

    pub fn name(&self) -> &'static str {
        match self.family {
            Family::Ms42 => "ms42",
            Family::Ms43 => "ms43",
            Family::Gs20 => "gs20",
            Family::Gs8604 => "gs8604",
            Family::Dsc => "dsc",
            Family::Ike => "ike",
            Family::Gm5 => "gm5",
        }
    }

    /// Whether the tool knows how to read this module's flash.
    pub fn readable(&self) -> bool {
        !self.regions.is_empty()
    }
}

static MS43: Profile = Profile {
    family: Family::Ms43,
    label: "Siemens MS43 (M54)",
    address: DME_ADDRESS,
    base: 0,
    flash_len: 0x80000,
    // 123-byte blocks are what e46-garage-remote read a real MS43 with.
    chunk: 123,
    page: 0x1000,
    hw_nr: Some("19"),
    regions: &[
        Region {
            name: "cal",
            start: 0x70000,
            len: 0x10000,
            what: "calibration / tune",
        },
        Region {
            name: "program",
            start: 0x10000,
            len: 0x60000,
            what: "program",
        },
        Region {
            name: "boot",
            start: 0x00000,
            len: 0xE000,
            what: "boot block (the protected last 8 KB is not readable)",
        },
        Region {
            name: "full",
            start: 0x00000,
            len: 0x80000,
            what: "full 512 KB image, protected 8 KB filled with FF",
        },
    ],
    marks: &[
        (0x6FFF0, [0x90, 0x48, 0x24, 0x42], "program end mark"),
        (0x7FFF0, [0x42, 0x24, 0x48, 0x90], "calibration end mark"),
    ],
    caveat: None,
    fast_baud: None,
    known_parts: &[],
    masked: &[(
        0xE000,
        0x2000,
        "protected boot-block area, not readable over DS2",
    )],
};

static MS42: Profile = Profile {
    family: Family::Ms42,
    label: "Siemens MS42 (M52TU)",
    address: DME_ADDRESS,
    base: 0,
    flash_len: 0x80000,
    chunk: 0x78,
    page: 0x1000,
    hw_nr: Some("15"),
    regions: &[
        Region {
            name: "cal",
            start: 0x48000,
            len: 0x8000,
            what: "calibration / tune",
        },
        Region {
            name: "full",
            start: 0x00000,
            len: 0x80000,
            what: "full 512 KB flash",
        },
    ],
    marks: &[],
    caveat: Some(
        "MS42 support is less certain than MS43: the 0x06 read is assumed to take linear \
         addresses. Check the result with `ds2 check` and compare against a known-good dump.",
    ),
    fast_baud: None,
    known_parts: &[],
    masked: &[],
};

static GS20: Profile = Profile {
    family: Family::Gs20,
    label: "GS20 transmission (A5S390R)",
    address: TCU_ADDRESS,
    base: 0x080000,
    flash_len: 0x80000,
    chunk: 123,
    page: 0x4000,
    hw_nr: None,
    regions: &[Region {
        name: "cal",
        start: 0x090000,
        len: 0x10000,
        what: "calibration (the only region stock firmware reads)",
    }],
    marks: &[],
    caveat: Some(
        "GS20: stock firmware answers memory reads for the calibration only; boot block and \
         program reads are refused (B0). The checksum check is BMWeb's CRC, validated on \
         software 7552700 and 7544721.",
    ),
    // 125000 = 13 x 9600; an FTDI cable divides to it exactly.
    fast_baud: Some((125_000, 1)),
    known_parts: &["7552700", "7544721"],
    masked: &[],
};

/// A module the tool can only identify and read fault memory from.
const fn diag_only(
    family: Family,
    label: &'static str,
    address: u8,
    caveat: &'static str,
) -> Profile {
    Profile {
        family,
        label,
        address,
        base: 0,
        flash_len: 0,
        chunk: 0,
        page: 1,
        hw_nr: None,
        regions: &[],
        marks: &[],
        caveat: Some(caveat),
        fast_baud: None,
        known_parts: &[],
        masked: &[],
    }
}

static GS8604: Profile = Profile {
    family: Family::Gs8604,
    label: "Bosch GS8.60.4 transmission (ZF 5HP19)",
    address: TCU_ADDRESS,
    base: 0,
    flash_len: 0x80000,
    chunk: 16,
    page: 0x1000,
    hw_nr: Some("2H"),
    known_parts: &["7522980"],
    fast_baud: None,
    marks: &[],
    masked: &[],
    regions: &[
        Region {
            name: "cal",
            start: 0x70000,
            len: 0x10000,
            what: "20C0 calibration • read only",
        },
        Region {
            name: "full",
            start: 0,
            len: 0x80000,
            what: "20C0 firmware + calibration • read only",
        },
    ],
    caveat: Some(
        "Experimental GS8.60.4 backup for 7522980 / 2H / 20C0. Two reads and CRC required.",
    ),
};

static DSC: Profile = diag_only(
    Family::Dsc,
    "DSC (stability control)",
    DSC_ADDRESS,
    "DSC: ident and fault memory only. Coding needs BMW's NCS data, which this tool \
     does not have.",
);

static IKE: Profile = diag_only(
    Family::Ike,
    "IKE (instrument cluster)",
    IKE_ADDRESS,
    "IKE: ident and fault memory only. Coding needs BMW's NCS data, which this tool \
     does not have.",
);

static GM5: Profile = diag_only(
    Family::Gm5,
    "GM5 (general module, body electronics)",
    GM5_ADDRESS,
    "GM5: ident and fault memory only. Coding needs BMW's NCS data, which this tool \
     does not have.",
);

pub fn profile(family: Family) -> &'static Profile {
    match family {
        Family::Ms42 => &MS42,
        Family::Ms43 => &MS43,
        Family::Gs20 => &GS20,
        Family::Gs8604 => &GS8604,
        Family::Dsc => &DSC,
        Family::Ike => &IKE,
        Family::Gm5 => &GM5,
    }
}

/// The DME family behind an ident hardware number. Only meaningful for an
/// ident read from the DME address.
pub fn dme_family_from_hw(hw_nr: &str) -> Option<Family> {
    [Family::Ms42, Family::Ms43]
        .into_iter()
        .find(|f| profile(*f).hw_nr == Some(hw_nr.trim()))
}

/// The parts of an ident reply we can name with confidence. The rest of the
/// reply is kept raw; its layout varies by module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub bmw_nr: String,
    pub hw_nr: String,
    pub rest: String,
}

pub fn parse_ident(data: &[u8]) -> Ident {
    let text: String = data
        .iter()
        .map(|&b| {
            if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    let take =
        |from: usize, to: usize| text.get(from..to.min(text.len())).unwrap_or("").to_string();
    Ident {
        bmw_nr: take(0, 7),
        hw_nr: take(7, 9),
        rest: take(9, text.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ms43_window_mapping() {
        let p = profile(Family::Ms43);
        assert_eq!(p.read_address(0x0000), 0x0000);
        assert_eq!(p.read_address(0xDFFF), 0xDFFF);
        assert_eq!(p.read_address(0x10000), 0x090000);
        assert_eq!(p.read_address(0x6FFBA), 0x0EFFBA); // firmware string, as e46 reads it
        assert_eq!(p.read_address(0x6FFFF), 0x0EFFFF);
        assert!(p.masked_at(0xE000).is_some());
        assert!(p.masked_at(0xFFFF).is_some());
        assert!(p.masked_at(0x10000).is_none());
        assert_eq!(p.read_address(0x70000), 0x70000);
        assert_eq!(p.read_address(0x7FFFF), 0x7FFFF);
    }

    #[test]
    fn read_payload_layouts() {
        let p = profile(Family::Ms43);
        assert_eq!(
            p.read_payload(0x70000, 0x78),
            [0x06, 0x00, 0x07, 0x00, 0x00, 0x78]
        );
        assert_eq!(
            p.read_payload(0x12345, 0x10),
            [0x06, 0x00, 0x09, 0x23, 0x45, 0x10]
        );
        // e46-garage-remote's calibration read: 12 09 06 00 07 00 00 7B
        assert_eq!(
            p.read_payload(0x70000, 123),
            [0x06, 0x00, 0x07, 0x00, 0x00, 0x7B]
        );
        let g = profile(Family::Gs20);
        assert_eq!(
            g.read_payload(0x090000, 123),
            [0x06, 0x00, 0x09, 0x00, 0x00, 0x7B]
        );
    }

    #[test]
    fn regions_fit_flash_and_pages() {
        for f in ALL_FAMILIES {
            let p = profile(f);
            assert!(p.chunk + 4 <= 0xFF, "{} reply too long", p.label);
            assert_eq!(p.readable(), p.flash_len > 0, "{}", p.label);
            for r in p.regions {
                assert!(p.contains(r.start, r.len), "{} {}", p.label, r.name);
                assert_eq!(r.start % p.page, 0, "{} {} unaligned", p.label, r.name);
            }
        }
        let g = profile(Family::Gs20);
        assert!(!g.contains(0x07FFFF, 2));
        assert!(!g.contains(0x0FFFFF, 2));
        assert!(g.contains(0x080000, 0x80000));
    }

    #[test]
    fn ident_fields() {
        let id = parse_ident(b"755161519031012");
        assert_eq!(id.bmw_nr, "7551615");
        assert_eq!(id.hw_nr, "19");
        assert_eq!(id.rest, "031012");
        assert_eq!(dme_family_from_hw(&id.hw_nr), Some(Family::Ms43));
        assert_eq!(dme_family_from_hw("15"), Some(Family::Ms42));
        assert_eq!(dme_family_from_hw("99"), None);
        // Short replies must not panic.
        assert_eq!(parse_ident(b"75").bmw_nr, "75");
        assert_eq!(parse_ident(b"").hw_nr, "");
    }
}
