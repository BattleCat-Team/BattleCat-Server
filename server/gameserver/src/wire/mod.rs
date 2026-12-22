//! Snowdrop wire format shared by every protocol layer.

mod codec;
pub mod compact;
mod frame;
pub mod hex;
mod id;
pub mod lz4;

pub use codec::{Reader, Writer, varint};
#[cfg(test)] pub use codec::RECORDED;
pub use frame::{FrameReader, Message, message};
pub use id::{Id, IdTable};
