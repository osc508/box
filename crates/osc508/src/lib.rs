//! The terminal side of OSC 508, the Semantic Tree Protocol: programs
//! describe their interface as a tree of controls, and the terminal hands
//! it to screen readers and other consumers.
//!
//! Section numbers refer to draft 0.3.15 of the specification,
//! <https://osc508.github.io/spec/>.
//!
//! - [`tree`]: the node model, and applying full and incremental updates.
//! - [`session`]: one program's session: modes, demand, resyncs, actions.
//! - [`inband`]: escape sequences over the pty (§3).
//!
//! Nothing here logs what a tree says, only counts, ids and reasons (§12.4).

pub mod inband;
pub mod session;
pub mod tree;

/// DEC private modes: the session itself, numeric actions, text actions.
pub const MODE: u16 = 2508;
pub const MODE_ACTIONS: u16 = 2509;
pub const MODE_TEXT_ACTIONS: u16 = 2510;

/// The protocol version this implements.
pub const VERSION: u16 = 1;
/// The largest single OSC 508 sequence accepted, ESC to ST inclusive.
pub const CHUNK_BYTES: usize = 4 * 1024;
/// The largest reassembled message accepted, as decoded JSON.
pub const MESSAGE_BYTES: usize = 1024 * 1024;
/// The most nodes held for one program.
pub const MAX_NODES: usize = 10_000;

/// Capability flags (§5.1): numeric actions, text actions and bounds
/// used.
pub const FLAGS: u16 = 1 | 2 | 4;
