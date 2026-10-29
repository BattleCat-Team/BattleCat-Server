//! Another player's agent in a client's world (S3 event 32). It shares the NPC creation base;
//! role 1 makes the client build a soldier, which spawns through ExitAfterlife.

use anyhow::Context;

use crate::build::Build;
use crate::content::{self, Spawn};
use crate::wire::{Id, IdTable, Writer};

use super::actions::FactionUpdate;
use super::events::{self, ExitAfterlife};
use super::input::Relayed;
use super::inventory::Inventory;
use super::npc;
use super::player::Appearance;
use super::world::LOCAL_PLAYER;

pub struct RemotePlayer {
    pub entity: Id,
    /// The agent kind at creation base +752.
    pub role: i32,
    pub spawn: Spawn,
    pub health: i32,
    /// The newest input sequence before relayed records start, or -1.
    pub input_sequence: i32,
    /// The player's profile UUID; the client files the player under it.
    pub profile: [u8; 16],
    pub name: String,
}

impl RemotePlayer {
    /// Field comments are S3 event offsets.
    pub fn create(&self, build: &Build, delimiter: u16, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        npc::write_base(&mut w, build, self.spawn, self.entity, self.role, Some(self.health), self.input_sequence);
        w.boolean(false); // +3564
        w.boolean(false); // +3565
        w.int(0); // +3560
        w.boolean(false); // +3566
        w.boolean(false); // +3567
        w.raw(&self.profile); // +3464
        w.uint(0); // +3480 name: kind,
        w.string(&self.name); //   text
        w.raw(&[0; 16]); // +3544
        w.byte(0xff); // +872
        w.int(12); // +3584 (factory default)
        w.int(31); // +3588 (factory default)
        for _ in 0..4 {
            w.id(Id::NULL); // +3592, +3608, +3624, +3640
        }
        w.int(0); // +3984
        w.empty(); // +3992: 48-byte records
        w.string(""); // +3684
        w.string(""); // +3752
        w.empty(); // +3568
        w.int(1); // +3768 (factory default)
        for _ in 0..14 {
            w.id(Id::NULL); // +3776 pose, +3792 player card, +3808 (8), +3936 (3), +3656
        }
        w.byte(0); // +3672
        w.uint(0); // +3676
        w.uint(0); // +3680
        w.into_message(delimiter)
    }
}

/// Test stand-ins for other players: handles and item instances clear of the local player's and
/// the range's.
const FIRST_BOT: u64 = 0x2_0000;
const BOT_ITEMS: u64 = 0x4_0000;
/// Cleaners Morgan with the assault preset.
const BOT_CHARACTER: Id = Id { low: 0xC520_FEC0_6039_2FD7, high: 0x0005_0A04_DCC4_2BCE };
const BOT_LOADOUT: Id = Id { low: 0xEC55_6D61_5F73_7E28, high: 0x0003_0008_DA78_AECE };

/// A stand-in for another player in one client. Returns its entity and inventory.
pub fn bot(build: &Build, index: u64, role: i32, spawn: Spawn, input_sequence: i32, ids: &mut IdTable, server_clock: u64)
    -> anyhow::Result<(Id, Vec<u8>, Inventory)> {
    let content = content::get();
    let character = content.character(BOT_CHARACTER).context("bot character")?;
    let faction = content.faction(character.faction).context("bot faction")?;
    let appearance = Appearance { faction: character.faction, ability: faction.ability(Id::NULL).context("bot ability")?,
        character: Some(BOT_CHARACTER), outfit: character.default_outfit, loadout: content.loadout(BOT_LOADOUT).context("bot loadout")?.clone(),
        health: 100 };
    let entity = Id { low: FIRST_BOT + index, ..LOCAL_PLAYER };
    let mut profile = [0xb0; 16];
    profile[15] = index as u8;
    let player = RemotePlayer { entity, role, spawn, health: appearance.health, input_sequence, profile, name: format!("Bot {index}") };
    let (frames, inventory) = show(build, &player, &appearance, BOT_ITEMS + 0x100 * index, ids, server_clock)?;
    Ok((entity, frames, inventory))
}

/// Another player's soldier for one client: creation, its appearance, health and spawn. `items`
/// is the first item instance of its inventory in this client.
pub fn show(build: &Build, player: &RemotePlayer, appearance: &Appearance, items: u64, ids: &mut IdTable, server_clock: u64)
    -> anyhow::Result<(Vec<u8>, Inventory)> {
    let delimiter = build.events.create_player.context("player creation is not reconstructed for this build")?;
    let entity = player.entity;
    let mut frames = events::announce(build, ids, &[entity]);
    frames.extend(player.create(build, delimiter, ids));
    let mut inventory = Inventory::starting_at(items);
    frames.extend(dress(build, entity, &mut inventory, None, appearance, ids)?);
    frames.extend(events::health_snapshot(build, entity, server_clock as i64, player.health, ids));
    frames.extend(ExitAfterlife { health: player.health, kind: 1, ..ExitAfterlife::spawn(entity, player.spawn) }.message(build, ids));
    Ok((frames, inventory))
}

/// Equipment, skills, faction, character and outfit of a soldier, in the order the local player
/// receives them. With the `previous` appearance only the changed parts are sent; a new loadout
/// replaces the old items.
pub fn dress(build: &Build, entity: Id, inventory: &mut Inventory, previous: Option<&Appearance>, appearance: &Appearance,
    ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    let faction = content::get().faction(appearance.faction).context("unknown faction")?;
    let mut frames = Vec::new();
    if previous.is_none_or(|previous| previous.loadout != appearance.loadout) {
        frames.extend(inventory.grant(build, entity, &appearance.loadout, ids)?);
    }
    if previous.is_none_or(|previous| (previous.faction, previous.ability) != (appearance.faction, appearance.ability)) {
        frames.extend(inventory.grant_skills(build, entity, appearance.ability, faction.ultimate, ids));
        let update = FactionUpdate { ability: appearance.ability, skills: inventory.skill_items().expect("granted skills"),
            skill_modules: inventory.skill_modules(), ..FactionUpdate::new(FactionUpdate::FACTION, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
    }
    let Some(character) = appearance.character else { return Ok(frames) };
    let outfit = appearance.outfit.filter(|&outfit| previous.is_none_or(|previous| previous.outfit != Some(outfit)));
    frames.extend(events::announce(build, ids, &[Some(character), outfit].into_iter().flatten().collect::<Vec<_>>()));
    if previous.is_none_or(|previous| previous.character != Some(character)) {
        let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
    }
    if let Some(outfit) = outfit {
        let update = FactionUpdate { outfit, ..FactionUpdate::new(FactionUpdate::OUTFIT, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
        frames.extend(inventory.grant_outfit(build, entity, outfit, ids));
    }
    Ok(frames)
}

/// The 16 bytes of a profile UUID as the client keys players.
pub fn profile_key(profile: &str) -> anyhow::Result<[u8; 16]> {
    let hex = profile.replace('-', "");
    anyhow::ensure!(hex.len() == 32, "a profile ID is a UUID");
    Ok(crate::wire::hex::decode(&hex)?.try_into().expect("16 bytes"))
}

/// A sender's ID as a receiver knows it: the sender is their soldier `entity`, the sender's items
/// are the soldier's items and content IDs are the same everywhere. Other server IDs name entities
/// in the sender's client; `other` resolves those the receiver also knows.
pub fn counterpart(id: Id, entity: Id, sender: &Inventory, soldier: &Inventory, other: impl Fn(Id) -> Option<Id>) -> Option<Id> {
    if id == LOCAL_PLAYER {
        Some(entity)
    } else if id.high != LOCAL_PLAYER.high {
        Some(id)
    } else {
        sender.counterpart(soldier, id).or_else(|| other(id))
    }
}

/// Another player's input batch, translated for this client, driving their agent.
pub fn relayed_input(build: &Build, entity: Id, relayed: &Relayed, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    let delimiter = build.events.relayed_input.context("input relay is not reconstructed for this build")?;
    let mut frames = events::announce(build, ids, &relayed.ids());
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    relayed.write(&mut w);
    frames.extend(w.into_message(delimiter));
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use crate::wire::Message;

    #[test]
    fn a_senders_ids_name_the_receivers_soldier_and_items() {
        let loadout = &content::get().loadouts[0];
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let (mut own, mut soldier) = (Inventory::default(), Inventory::starting_at(0x5_0000));
        own.grant(season3(), LOCAL_PLAYER, loadout, &mut ids).unwrap();
        soldier.grant(season3(), LOCAL_PLAYER, loadout, &mut ids).unwrap();
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let translate = |id| counterpart(id, entity, &own, &soldier, |_| None);
        assert_eq!(translate(LOCAL_PLAYER), Some(entity));
        assert_eq!(translate(loadout.primary.item_type), Some(loadout.primary.item_type), "content IDs are global");
        assert_eq!(translate(Id { low: 0x100, ..LOCAL_PLAYER }), Some(Id { low: 0x5_0000, ..LOCAL_PLAYER }), "the primary weapon");
        assert_eq!(translate(Id { low: 0x1_0000, ..LOCAL_PLAYER }), None, "the sender's own range target");
    }

    #[test]
    fn player_creation_matches_the_season3_native_codec() {
        // Native encoder, decoder and validator: health at creation.
        let player = RemotePlayer { entity: Id { low: 0x2_0001, high: 0x1_0000_0000 }, role: 1,
            spawn: Spawn { position: [-760.0, 25.0, 287.0], angle: 0.5 }, health: 100, input_sequence: -1,
            profile: [0xb1; 16], name: "Bot 1".into() };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, player.entity]);
        let event = Message::parse(&player.create(season3(), 32, &ids)).unwrap();
        assert_eq!(event.opcode, 32);
        assert_eq!(event.body, fixture!("season3-player-create-raw"));
    }

}
