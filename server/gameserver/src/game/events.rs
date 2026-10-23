//! Small server events shared by all worlds.

use crate::backend::Slot;
use crate::build::Build;
use crate::content::Spawn;
use crate::wire::{Id, IdTable, Reader, Writer, message};

use super::actions::FactionUpdate;
use super::world::LOCAL_PLAYER;

/// Raw IDs for the session table; must precede any event using their indices. The first
/// field is the table index of the first ID: the client appended correctly whenever it
/// matched the current table length, so announcements always start there.
pub fn id_table(build: &Build, first_index: u32, ids: &[Id]) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(first_index);
    w.uint(u32::try_from(ids.len()).expect("ID count"));
    for &id in ids {
        w.raw_id(id);
    }
    w.into_message(build.events.id_table)
}

/// Adds the IDs a following event references and announces the new ones, if any.
pub fn announce(build: &Build, table: &mut IdTable, ids: &[Id]) -> Vec<u8> {
    let first_index = table.next_index();
    let added = table.add(ids);
    if added.is_empty() { Vec::new() } else { id_table(build, first_index, &added) }
}

/// The local player's owned store items: store UID and quantity pairs the client keeps
/// (with the store ownership switches, an item is usable only with a positive quantity),
/// then the store UIDs it removes.
pub fn owned_store_items(build: &Build, items: &[Id], ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, items);
    let mut w = Writer::with_ids(ids);
    w.uint(u32::try_from(items.len()).expect("owned store item count"));
    for &item in items {
        w.id(item);
        w.int(1);
    }
    w.uint(0);
    frames.extend(w.into_message(build.events.owned_store_items));
    frames
}

/// A cosmetic request: the local agent and the item UID, both raw. None for other events.
pub fn equip_request(build: &Build, message: &crate::wire::Message) -> Option<anyhow::Result<(Slot, Id)>> {
    let slot = Slot::ALL.into_iter().find(|&slot| build.events.equip(slot) == message.opcode)?;
    let mut r = Reader::new(&message.body);
    Some((|| {
        let agent = r.raw_id()?;
        let item = r.raw_id()?;
        r.finish()?;
        anyhow::ensure!(agent == LOCAL_PLAYER, "a cosmetic request names agent {}", agent.to_guid());
        Ok((slot, item))
    })())
}

/// Confirms an equipped cosmetic with the request's own event; the client then applies it to
/// the agent's cosmetics (S2 506 handler 2ad4d60).
pub fn equipped(build: &Build, slot: Slot, item: Id, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, &[LOCAL_PLAYER, item]);
    let mut w = Writer::with_ids(ids);
    w.id(LOCAL_PLAYER);
    w.id(item);
    frames.extend(w.into_message(build.events.equip(slot)));
    frames
}

/// Applies a character's preferred outfit (FactionUpdate kind 9, the kind the menu requests it with).
pub fn preferred_outfit(build: &Build, character: Id, outfit: Id, faction: i32, sequence: u32, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, &[LOCAL_PLAYER, character, outfit]);
    let update = FactionUpdate { character, outfit, ..FactionUpdate::new(FactionUpdate::PREFERRED_OUTFIT, faction) };
    frames.extend(update.message(build, LOCAL_PLAYER, sequence, ids));
    frames
}

/// Lets BC_InGameStage finish its world step.
pub fn enter_world(build: &Build) -> Vec<u8> {
    message(build.events.enter_world, &[])
}

/// Agent snapshot with only the health fields (mask 0x10): health and secondary resource.
pub fn health_snapshot(build: &Build, agent: Id, clock: i64, health: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2); // Snapshot flag.
    w.u64(0x10); // Field mask.
    w.i64(clock);
    w.int(health);
    w.int(0);
    w.into_message(build.events.health_snapshot)
}

/// Stamina-only agent snapshot (mask 0x20), verified with the Season 2 native codec.
/// Unlike health, this mask carries no snapshot clock. The client clamps to its native maximum.
pub fn stamina_snapshot(build: &Build, agent: Id, stamina: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x20);
    w.int(stamina);
    w.into_message(build.events.health_snapshot)
}

/// Current Ultra charge (mask 0x4000000000), on the resource component's native scale.
pub fn ultimate_snapshot(build: &Build, agent: Id, charge: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x4000000000);
    w.int(charge);
    w.into_message(build.events.health_snapshot)
}

/// RShared_ExitAfterlifeNetworkEvent: a respawn request (client) or spawn (server).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExitAfterlife {
    pub agent: Id,
    pub position: [f32; 3],
    pub angle: f32,
    pub value: i32,
    pub kind: i32,
    pub other: Id,
    pub first: u64,
    pub second: u64,
}

impl ExitAfterlife {
    pub fn spawn(agent: Id, spawn: Spawn) -> Self {
        Self { agent, position: spawn.position, angle: spawn.angle, value: 0, kind: 0, other: Id::NULL, first: 0, second: 0 }
    }

    /// Client requests carry raw IDs.
    pub fn parse(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let agent = r.raw_id()?;
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let event = Self {
            agent,
            position,
            angle: r.f32()?,
            value: r.int()?,
            kind: r.int()?,
            other: r.raw_id()?,
            first: r.u64()?,
            second: r.u64()?,
        };
        r.finish()?;
        Ok(event)
    }

    pub fn message(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        for coordinate in self.position {
            w.float(coordinate);
        }
        w.float(self.angle);
        w.int(self.value);
        w.int(self.kind);
        w.id(self.other);
        w.u64(self.first);
        w.u64(self.second);
        w.into_message(build.events.exit_afterlife)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::wire::Message;

    fn table() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        ids
    }

    #[test]
    fn empty_id_table_is_a_complete_frame() {
        for build in all() {
            let event = Message::parse(&id_table(build, 0, &[])).unwrap();
            assert_eq!((event.opcode, event.body), (build.events.id_table, vec![0, 0]));
        }
    }

    #[test]
    fn owned_store_items_are_announced_index_and_quantity_pairs() {
        // Live in Season 3: three player cards sent this way became usable in the menu.
        let cards = [Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap(), Id::from_guid("E467B5646271939C0002BCDA44C4275D").unwrap()];
        for build in all() {
            let mut ids = table();
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&owned_store_items(build, &cards, &mut ids));
            let announcement = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!((announcement.opcode, &announcement.body[..2]), (build.events.id_table, &[3, 2][..]));
            let event = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
            // Two entries (indices 3 and 4, quantity 1 as ZigZag), then no removals.
            assert_eq!((event.opcode, event.body), (build.events.owned_store_items, vec![2, 3, 2, 4, 2, 0]));
            assert!(reader.next_frame().unwrap().is_none());
        }
    }

    #[test]
    fn cosmetic_requests_are_confirmed_with_the_same_event() {
        // Captured in Season 3: the player card request for Reboot.
        let request = Message::parse(&fixture!("season3-equip-player-card")).unwrap();
        let reboot = Id::from_guid("D6785269612E868B0002CDDF42B517B7").unwrap();
        assert_eq!(equip_request(season3(), &request).unwrap().unwrap(), (Slot::PlayerCard, reboot));
        assert!(equip_request(season3(), &Message::parse(&empty_id_table()).unwrap()).is_none());
        let mut forged = Writer::default();
        forged.raw_id(Id { low: 42, high: 0 });
        forged.raw_id(reboot);
        let forged = Message::parse(&forged.into_message(season3().events.equip_player_card)).unwrap();
        assert!(equip_request(season3(), &forged).unwrap().is_err(), "only the local agent's cosmetics");

        let mut ids = table();
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&equipped(season3(), Slot::PlayerCard, reboot, &mut ids));
        let announcement = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((announcement.opcode, &announcement.body[..2]), (season3().events.id_table, &[3, 1][..]));
        // Live in Season 3: the local agent's and the card's table indices equipped the card.
        let event = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((event.opcode, event.body), (511, vec![2, 3]));
    }

    fn empty_id_table() -> Vec<u8> {
        id_table(season3(), 0, &[])
    }

    #[test]
    fn announcements_append_at_the_current_table_length() {
        let mut ids = table();
        let fresh = Id { low: 7, high: 9 };
        let event = Message::parse(&announce(season2(), &mut ids, &[LOCAL_PLAYER, fresh])).unwrap();
        // Index 3 follows the three known IDs; only the new ID is sent.
        assert_eq!(event.body[..2], [3, 1]);
        assert_eq!(ids.index(fresh), Some(3));
        assert!(announce(season2(), &mut ids, &[fresh]).is_empty());
    }

    #[test]
    fn health_snapshots_match_the_native_encoders_and_decoders() {
        // S2: 1a66980/177b3e0; S3: 1a72690/232b820 and 232b330/226e320 in an isolated dump emulator.
        for (build, delimiter, fixture) in [(season2(), 14, fixture!("season2-initial-health")),
                                            (season3(), 17, fixture!("season3-initial-health"))] {
            let event = Message::parse(&health_snapshot(build, LOCAL_PLAYER, 52105, 100, &table())).unwrap();
            assert_eq!(event.opcode, delimiter);
            assert_eq!(event.body, fixture);
        }
    }

    #[test]
    fn stamina_snapshot_matches_the_season2_native_encoder_and_decoder() {
        // 1a66980 -> 177b3e0 -> 177aef0 -> 16b13b0; current stamina at snapshot+540.
        // Applied by 24871b0 through resource virtual+56 (1b37c10).
        let event = Message::parse(&stamina_snapshot(season2(), LOCAL_PLAYER, 200, &table())).unwrap();
        assert_eq!(event.opcode, 14);
        assert_eq!(event.body, fixture!("season2-initial-stamina"));
    }

    #[test]
    fn ultimate_charge_snapshot_matches_both_original_codecs() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for build in [season2(), season3()] {
            let event = Message::parse(&ultimate_snapshot(build, LOCAL_PLAYER, 1000, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.health_snapshot);
            assert_eq!(event.body, fixture!("season2-ultimate-charge"));
        }
    }

    #[test]
    fn exit_afterlife_round_trips_the_captured_respawn() {
        let raw = [0x48, 0x9b, 0x01, 0x80, 0x80, 0x80, 0x80, 0x10, 0x01, 0, 0, 0, 0, 0x03, 0x9a, 0x15,
            0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc8, 0x01, 0, 0, 0, 0x80, 0x87, 0xa7, 0x0e, 0x88, 0xfd, 0x07];
        let message = Message::parse(&raw).unwrap();
        assert_eq!(message.opcode, season3().events.exit_afterlife);
        let event = ExitAfterlife::parse(&message.body).unwrap();
        assert_eq!(event.agent, LOCAL_PLAYER);
        assert_eq!((event.value, event.kind, event.other), (100, 0, Id::NULL));
        assert_eq!((event.first, event.second), (30_000_000, 130_696));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let reply = Message::parse(&event.message(season3(), &ids)).unwrap();
        assert_eq!(reply.opcode, season3().events.exit_afterlife);
        assert_eq!(reply.body[0], 1);
        assert_eq!(&reply.body[1..20], &message.body[6..25]);
        assert_eq!(reply.body[20], 0);
        assert_eq!(&reply.body[21..], &message.body[27..]);
    }

    #[test]
    fn exit_afterlife_uses_native_signed_fields() {
        let mut raw = Writer::default();
        raw.id(LOCAL_PLAYER);
        for _ in 0..4 {
            raw.float(0.0);
        }
        raw.int(-1);
        raw.int(2);
        raw.id(Id::NULL);
        raw.u64(0);
        raw.u64(0);
        let event = ExitAfterlife::parse(&raw.into_bytes()).unwrap();
        assert_eq!((event.value, event.kind), (-1, 2));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for build in all() {
            let message = Message::parse(&event.message(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.exit_afterlife);
            // Native int@104 and int@96: -1 -> 1, permission kind 2 -> 4.
            assert_eq!(&message.body[17..19], &[1, 4]);
        }
    }

    #[test]
    fn practice_spawn_matches_the_original_season2_codec() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let spawn = crate::content::get().practice_zone.spawn;
        let event = Message::parse(&ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(season2(), &ids)).unwrap();
        assert_eq!(event.opcode, season2().events.exit_afterlife);
        assert_eq!(event.body, fixture!("season2-practice-spawn"));
    }
}
