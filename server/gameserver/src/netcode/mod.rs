//! Movement in datagrams: a lost packet no longer holds up what comes after it.
//!
//! Everything else stays on the ordered runtime streams. A datagram is never sent again. Each side tells the other
//! which packets arrived; the sender writes movement as changes from what the other side is known to have, and sends
//! the actions of a lost packet once more in a later one. Older packets are ignored once a newer one was read.

mod downlink;
mod uplink;
#[cfg(test)] mod recorded;
#[cfg(test)] mod tests;
#[cfg(test)] pub mod viewer;
mod window;

pub use downlink::{Downlink, Note};
pub use uplink::{Read, Uplink};
pub use window::Window;

use crate::wire::compact::movement::Message;

/// The Keel stream type whose datagrams carry the packets, next to the game's own types 1 to 4.
pub const STREAM_TYPE: u16 = 5;
/// Client events decoded from packets carry this type. No event arrives twice this way.
pub const PACKET_INPUT: u16 = 5;
/// The capability a client names in its proof-of-work tag: BCZ4 streams and these packets, in this version.
pub const CLIENT_TAG: u64 = 0x43;
const VERSION: u8 = 1;
/// What Keel puts before a packet at most: stream ID and number.
pub const PACKET_STREAM_HEADER: usize = 2 + 8;

static TABLE_BYTES: &[u8] = include_bytes!("../wire/compact/table.bin");

/// The probabilities both sides code with. A change needs a new `VERSION`.
pub fn table() -> &'static [u16] {
    static TABLE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let table: Vec<u16> = TABLE_BYTES.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        assert_eq!(table.len(), crate::wire::compact::movement::TABLE, "the coding table does not match the format");
        table
    })
}

/// What one connection uses. The server decides; the client learns it at the start of stream 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Features {
    /// Other players' movement and input acknowledgements go in datagrams.
    pub movement: bool,
    /// The client's own movement comes in datagrams.
    pub input: bool,
    /// Packets are compressed; otherwise they hold the same values in whole bytes.
    pub compact: bool,
    /// Relayed positions are rounded to 1/256 m.
    pub rounded: bool,
}

impl Features {
    /// The switches of this server: each part can be turned on by itself.
    pub fn enabled() -> Self {
        let on = |name| matches!(std::env::var(name).ok().as_deref(), Some("1" | "true" | "TRUE"));
        let (movement, input) = (on("XD_DATAGRAM_MOVEMENT"), on("XD_DATAGRAM_INPUT"));
        Self { movement, input, compact: on("XD_COMPACT_FORMAT"), rounded: movement && on("XD_POSITION_ROUNDING") }
    }

    pub fn any(self) -> bool { self.movement || self.input }

    /// The first control message on stream 2.
    pub fn hello(self) -> Vec<u8> {
        vec![VERSION, u8::from(self.movement) | u8::from(self.input) << 1 | u8::from(self.compact) << 2 | u8::from(self.rounded) << 3]
    }
}

/// Another player's movement for one receiver.
#[derive(Debug, Clone, PartialEq)]
pub struct Movement {
    /// The soldier's index in the receiver's ID table.
    pub entity: u32,
    /// The sequence the soldier's playback started after.
    pub seed: i32,
    /// Records as relayed; fields they leave out are still zero.
    pub message: Message,
}

/// The full number of a packet close to `near`, from its low 16 bits.
fn expand(number: u16, near: u32) -> u32 { near.wrapping_add_signed(i32::from(number.wrapping_sub(near as u16) as i16)) }
