//! Season 2 input actions (input registry entries carried inside input records).

use anyhow::ensure;

use crate::wire::{Id, IdTable, Reader, Writer};

/// Registry entry 1: basic locomotion (body codec 1a6cd10, base 177ae60). Main event 205
/// (wrapper 1a6cbd0) routes accepted actions back to the native agent controller (2adf790).
/// Only verified variants without weapon, damage or extra payload fields are accepted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasicAction {
    pub agent: Id,
    pub clock: i64,
    pub sequence: u32,
    pub kind: i32,
}

const VERIFIED_LOCOMOTION: [i32; 11] = [1, 2, 7, 8, 9, 10, 16, 18, 19, 20, 21];

impl BasicAction {
    pub fn read(r: &mut Reader, player: Id) -> anyhow::Result<Self> {
        let agent = r.raw_id()?;
        ensure!(agent == player, "input action belongs to a different player");
        let clock = r.i64()?;
        let sequence = r.uint()?;
        let kind = r.int()?;
        ensure!(VERIFIED_LOCOMOTION.contains(&kind), "unsupported S2 locomotion action {kind}");
        Ok(Self { agent, clock, sequence, kind })
    }

    pub fn message(&self, delimiter: u16, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        w.i64(self.clock);
        w.uint(self.sequence);
        w.int(self.kind);
        w.into_message(delimiter)
    }
}

/// Registry entry 17: FactionUpdateAction (160c1b0 / 168a100 / 16889b0). These are server
/// requests; main event 461 has no client handler and must not be echoed. They are parsed
/// so a selection does not discard the movement records bundled in the same batch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FactionRequest {
    pub sequence: u32,
    /// Native enum 73d50; 4 and 5 confirm a character change.
    pub kind: i32,
    pub character: Id,
}

impl FactionRequest {
    pub fn read(r: &mut Reader, player: Id) -> anyhow::Result<Self> {
        ensure!(r.raw_id()? == player, "faction action belongs to a different player");
        r.varint()?; // Base action clock; some captured requests leave it uninitialized.
        let sequence = r.uint()?; // Base action sequence.
        ensure!(r.raw_id()? == player, "faction request targets a different player"); // +328
        let kind = r.int()?; // +408
        ensure!((0..13).contains(&kind), "unsupported S2 faction request {kind}");
        let character = r.raw_id()?; // +344; character change requests 4/5/8.
        r.raw_id()?; // +360
        let faction = r.int()?; // +412: native 18-value faction enum.
        ensure!((0..=18).contains(&faction), "invalid S2 faction enum");
        r.boolean()?; // +436
        r.raw_id()?; // +416
        r.raw_id()?; // +376
        r.raw_id()?; // +392
        r.int()?; // +432
        read_selection_item(r)?; // +168
        read_selection_item(r)?; // +8
        r.boolean()?; // +437
        Ok(Self { sequence, kind, character })
    }

    /// A confirmed character change, as distinct from preferred-character updates and
    /// outfit or ability requests.
    pub fn confirmed_character(&self) -> Option<Id> {
        (matches!(self.kind, 4 | 5) && self.character != Id::NULL).then_some(self.character)
    }
}

/// Item codecs 168da40 -> 168d9a0 / 18ba460 / 168db80. Only the empty modifier and
/// customization collections seen in captures are accepted; richer variants are rejected
/// instead of being skipped blindly.
fn read_selection_item(r: &mut Reader) -> anyhow::Result<()> {
    r.raw_id()?;
    r.raw_id()?;
    r.bytes(4)?; // Fixed four-byte field 18ba460 +8.
    r.uint()?;
    r.int()?;
    r.int()?;
    r.bytes(2)?;
    r.int()?;
    r.boolean()?;
    r.boolean()?;
    r.int()?;
    r.int()?;
    r.int()?;
    ensure!(r.varint()? == 0, "unsupported S2 selection item modifiers");
    let count = r.varint()?;
    ensure!(count <= 0x2000, "S2 selection item ID collection too large");
    for _ in 0..count {
        r.raw_id()?;
    }
    r.uint()?;
    ensure!(r.varint()? == 0, "unsupported S2 selection item customization");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn landing_echo_matches_the_native_codec() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let action = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 163, kind: 9 };
        let packet = Message::parse(&action.message(205, &ids)).unwrap();
        assert_eq!(packet.opcode, 205);
        assert_eq!(packet.body, fixture!("season2-landing-action"));
    }

    #[test]
    fn foreign_and_unverified_actions_are_rejected() {
        let encode = |agent: Id, kind: i32| {
            let mut w = Writer::default();
            w.raw_id(agent);
            w.i64(0);
            w.uint(1);
            w.int(kind);
            w.into_bytes()
        };
        assert!(BasicAction::read(&mut Reader::new(&encode(LOCAL_PLAYER, 9)), LOCAL_PLAYER).is_ok());
        assert!(BasicAction::read(&mut Reader::new(&encode(Id::NULL, 9)), LOCAL_PLAYER).is_err());
        assert!(BasicAction::read(&mut Reader::new(&encode(LOCAL_PLAYER, 3)), LOCAL_PLAYER).is_err());
    }
}
