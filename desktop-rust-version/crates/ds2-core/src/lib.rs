//! DS2 (BMW K-line diagnostic protocol) client for Siemens MS42/MS43 DMEs,
//! the GS20 transmission and E46 chassis modules: ident, fault memory and
//! flash reads, and calibration writes for the GS20 and MS43. Written from
//! public, open-source protocol notes, not from the ms4x_flasher binary.

pub mod body;
pub mod dump;
pub mod ecu;
pub mod flash;
pub mod frame;
pub mod gs20;
#[cfg(unix)]
pub mod guard;
pub mod link;
pub mod ms43;
pub mod sha256;
pub mod sim;
pub mod sim_body;
pub mod store;
pub mod writeflow;

/// The first payload byte of every command this tool sends without
/// `--allow-any`: none of them change anything in the ECU.
/// 0x00 ident, 0x04 read fault memory, 0x06 read memory, 0x0B read status block.
pub const READ_ONLY_COMMANDS: &[u8] = &[0x00, 0x04, 0x06, 0x0B];
