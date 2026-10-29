//! Another player's agent in a client's world (S3 event 32). It shares the NPC creation base;
//! role 1 makes the client build a soldier, which spawns through ExitAfterlife.

use std::collections::HashMap;

use anyhow::{Context, ensure};

use crate::build::Build;
use crate::content::{self, Spawn};
use crate::wire::{Id, IdTable, Reader, Writer};

use super::actions::{FactionUpdate, ThrowRequest};
use super::events::{self, ExitAfterlife};
use super::input::{Played, Playback};
use super::inventory::Inventory;
use super::npc;
use super::player::Appearance;
use super::skills::{Deployment, EquippedSkill, Grenade, StartRequest};
use super::world::LOCAL_PLAYER;

/// What other players see of a player beyond the relayed input, in that player's own IDs.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// Changed agent state bits (snapshot mask 1), such as aiming down sights.
    State { changed: u64, values: u64 },
    /// An accepted throw. The throw confirmation flies a remote agent's projectile.
    Thrown { request: ThrowRequest, clock: u64 },
    /// A grenade starts its explosion graph; `server_clock` is the owner's.
    Grenade { grenade: Grenade, server_clock: u64 },
    /// A deployed ability entered a new phase.
    Deployment(Deployment),
    DeploymentRemoved(Deployment),
    /// An accepted ultimate graph and its child graph.
    SkillStarted { request: StartRequest, skill: EquippedSkill },
    /// The ultimate's object, such as the Aegis dome, joined persistent state.
    SkillObject(EquippedSkill),
    SkillStopped(EquippedSkill),
    SkillObjectRemoved(EquippedSkill),
}

impl Shown {
    /// The same use with the owner's client IDs named as one receiver knows them; None when one
    /// has no counterpart there. Objects the server created for the owner get the receiver's own
    /// IDs when they are rendered.
    pub fn translated(&self, translate: impl Fn(Id) -> Option<Id>) -> Option<Shown> {
        Some(match self {
            Shown::Thrown { request, clock } => Shown::Thrown {
                request: ThrowRequest { echo: request.echo.translated(translate)?, ..request.clone() }, clock: *clock },
            other => other.clone(),
        })
    }
}

/// A new soldier holds its weapon invisibly, also when it gets its loadout again right after its
/// spawn; the same loadout granted seconds later shows the weapon.
const REDRESS_DELAY_MS: u64 = 3000;

/// Another member's soldier in one client.
pub struct Remote {
    pub entity: Id,
    /// Its items as granted in this client.
    pub inventory: Inventory,
    /// The appearance this client was last sent.
    pub appearance: Appearance,
    /// Its deployed abilities by the owner's graph instance, under this client's IDs.
    deployments: HashMap<Id, Deployment>,
    /// Its ultimates by graph instance, under this client's child graph, and whether they stopped.
    skills: HashMap<Id, (EquippedSkill, bool)>,
    /// How far this client played the owner's relayed input.
    pub playback: Playback,
    /// Uses this client receives with the next tick, in order.
    pending: Vec<Shown>,
    /// When the soldier gets its loadout again, in this client's session time.
    redress_at: Option<u64>,
}

impl Remote {
    /// A soldier whose creation seeded its input playback with `sequence`, shown at `now`.
    pub fn new(entity: Id, inventory: Inventory, appearance: Appearance, sequence: i32, now: u64) -> Self {
        Self { entity, inventory, appearance, deployments: HashMap::new(), skills: HashMap::new(), playback: Playback::after(sequence),
            pending: Vec::new(), redress_at: Some(now + REDRESS_DELAY_MS) }
    }

    /// Grants the soldier its loadout again, replacing its items.
    pub fn redress(&mut self, build: &Build, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        self.inventory.grant(build, self.entity, &self.appearance.loadout, ids)
    }

    /// What this client receives of the owner's use, translated for it. `clock` is this client's
    /// snapshot clock.
    pub fn render(&mut self, build: &Build, shown: &Shown, ids: &mut IdTable, clock: i64) -> Vec<u8> {
        match shown {
            Shown::State { changed, values } => state_snapshot(build, self.entity, *changed, *values, ids),
            Shown::Thrown { request, clock } => {
                let mut frames = events::announce(build, ids, &request.echo.ids());
                frames.extend(request.confirmation(ids, build, *clock));
                frames
            }
            Shown::Grenade { grenade, server_clock } => {
                let instance = self.inventory.instance();
                let mut frames = events::announce(build, ids, &[grenade.script, instance]);
                frames.extend(grenade.message(self.entity, instance, *server_clock, ids, build));
                frames
            }
            Shown::Deployment(deployment) => {
                let mut frames = Vec::new();
                let view = match self.deployments.get(&deployment.instance) {
                    Some(view) => deployment.with_ids(view.instance, view.entity),
                    None => {
                        let view = deployment.with_ids(self.inventory.instance(), self.inventory.instance());
                        let mut wanted = deployment.npc_resources().to_vec();
                        wanted.extend([view.instance, view.entity]);
                        frames.extend(events::announce(build, ids, &wanted));
                        // A client that missed the creation gets it first; the later phase follows next tick.
                        if let Some(created) = view.created().filter(|created| created != &view) {
                            frames.extend(created.entered(self.entity, clock, build, ids));
                            self.deployments.insert(deployment.instance, created);
                            self.pending.push(shown.clone());
                            return frames;
                        }
                        view
                    }
                };
                frames.extend(view.entered(self.entity, clock, build, ids));
                self.deployments.insert(deployment.instance, view);
                frames
            }
            Shown::DeploymentRemoved(deployment) => self.deployments.remove(&deployment.instance)
                .map_or_else(Vec::new, |view| view.remove(build, ids)),
            Shown::SkillStarted { request, skill } => {
                let view = skill.with_child(self.inventory.instance());
                let request = StartRequest { actor: self.entity, ..request.clone() };
                let mut wanted = vec![request.scripts[0], request.instance];
                wanted.extend(view.resources());
                let mut frames = events::announce(build, ids, &wanted);
                frames.extend(request.message(ids, build));
                frames.extend(view.spawn(self.entity, ids, build));
                self.skills.insert(skill.instance, (view, false));
                frames
            }
            Shown::SkillObject(skill) => match (self.skills.get_mut(&skill.instance), skill.object()) {
                (Some((view, _)), Some(object)) => view.attach(object, self.entity, ids, build),
                _ => Vec::new(),
            },
            Shown::SkillStopped(skill) => {
                let Some((view, stopped)) = self.skills.get_mut(&skill.instance) else { return Vec::new() };
                *stopped = true;
                let frames = view.stop(self.entity, ids, build);
                if view.object().is_none() {
                    self.skills.remove(&skill.instance);
                }
                frames
            }
            Shown::SkillObjectRemoved(skill) => {
                let Some((view, stopped)) = self.skills.get_mut(&skill.instance) else { return Vec::new() };
                let frames = view.remove_object(ids, build);
                if *stopped {
                    self.skills.remove(&skill.instance);
                } else {
                    *view = view.without_object();
                }
                frames
            }
        }
    }

    /// Renders the uses held back for this tick and a due redress; `now` is this client's session time.
    pub fn render_pending(&mut self, build: &Build, ids: &mut IdTable, clock: i64, now: u64) -> anyhow::Result<Vec<u8>> {
        let mut frames: Vec<u8> = std::mem::take(&mut self.pending).iter().flat_map(|shown| self.render(build, shown, ids, clock)).collect();
        if self.redress_at.is_some_and(|at| now >= at) {
            self.redress_at = None;
            frames.extend(self.redress(build, ids)?);
        }
        Ok(frames)
    }

    /// Removes the soldier and its objects from this client.
    pub fn remove(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames: Vec<u8> = self.deployments.values().flat_map(|view| view.remove(build, ids)).collect();
        frames.extend(self.skills.values().flat_map(|(view, _)| view.remove_object(ids, build)));
        frames.extend(events::remove_entity(build, self.entity, ids));
        frames
    }
}

/// State bits a remote agent applies from their values alone (`115a7f0`). Bit 0x4 also reads other
/// snapshot fields, which reports that set it carry in masks 0x1000 and 0x40000.
const RELAYED_STATE_BITS: u64 = 0x1 | 0x2 | 0x8 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x2000 | 0x1_0000
    | 0x8_0000 | 0x20_0000 | 0x40_0000 | 0x100_0000 | 0x200_0000 | 0x400_0000 | 0x1000_0000;

/// The changed state bits that other clients apply, with their values, from a client's report on
/// its own agent (agent snapshot part 2, mask 1). Mask 1 leads part 2, so the rest is not read.
pub fn reported_state(body: &[u8], player: Id) -> anyhow::Result<Option<(u64, u64)>> {
    let mut r = Reader::new(body);
    ensure!(r.raw_id()? == player, "agent report for another agent");
    let parts = r.byte()?;
    ensure!(parts & 1 == 0, "unsupported agent report part 1");
    if parts & 2 == 0 || r.u64()? & 1 == 0 {
        return Ok(None);
    }
    let changed = r.varint()? & RELAYED_STATE_BITS;
    let values = r.varint()? & changed;
    Ok((changed != 0).then_some((changed, values)))
}

/// Agent snapshot part 2, mask 1: changed state bits and their values. A remote agent applies
/// them (`115a7f0`); bit 0x2 is aiming down sights.
pub fn state_snapshot(build: &Build, entity: Id, changed: u64, values: u64, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(2);
    w.u64(1);
    w.u64(changed);
    w.u64(values);
    w.into_message(build.events.health_snapshot)
}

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
pub fn relayed_input(build: &Build, entity: Id, relayed: &Played, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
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
    fn a_clients_agent_report_yields_its_changed_state_bits() {
        let body = |frame: &str| Message::parse(&crate::wire::hex::decode(frame).unwrap()).unwrap().body;
        // Captured reports: aiming down sights on and off, and bits 0x1 and 0x20000000, of which only
        // 0x1 reaches other clients.
        assert_eq!(reported_state(&body("161180808080100102010202"), LOCAL_PLAYER).unwrap(), Some((2, 2)));
        assert_eq!(reported_state(&body("161180808080100102010200"), LOCAL_PLAYER).unwrap(), Some((2, 0)));
        assert_eq!(reported_state(&body("2611808080801001020181808080028180808002"), LOCAL_PLAYER).unwrap(), Some((1, 1)));
        // Bit 0x8000 has no remote effect, and 0x4 needs snapshot fields the report keeps in other masks.
        assert_eq!(reported_state(&body("1e118080808010010601808002000101"), LOCAL_PLAYER).unwrap(), None);
        assert_eq!(reported_state(&body("20118080808010010281a0100404082800"), LOCAL_PLAYER).unwrap(), None);
        let ammo = "9c011180808080100106808080020380808080108a0202808080801081021e80808080108002460380808080108a02028080808010810278808080801080029802000300000000000000000000000000";
        assert_eq!(reported_state(&body(ammo), LOCAL_PLAYER).unwrap(), None);
        assert!(reported_state(&body("161180808080100202010202"), LOCAL_PLAYER).is_err(), "another agent");
    }

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        let mut reader = crate::wire::FrameReader::default();
        reader.push(frames);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect()
    }

    #[test]
    fn an_ultimate_is_shown_under_this_clients_child_graph_and_removed_once() {
        let events = &season3().events;
        let timed = content::items::equipped_timed();
        let server_id = |low| Id { low, high: LOCAL_PLAYER.high };
        let instance = Id { low: 7, high: 0x55 };
        let mut skill = EquippedSkill::accepted(server_id(0x10c), instance, timed, 0, server_id(0x120));
        let request = StartRequest { actor: LOCAL_PLAYER, scripts: [timed.equip_script, timed.equip_script, Id::NULL], instance,
            arguments: Vec::new(), flags: 0, reused_instance: false };
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 1, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::starting_at(0x5_0000), appearance, 0, 0);
        let started = remote.render(season3(), &Shown::SkillStarted { request, skill }, &mut ids, 0);
        assert_eq!(opcodes(&started), [events.id_table, events.skill_start, events.skill_start]);
        // The owner's dome joins this client's persistent state under this client's child graph.
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, server_id(0x120)]);
        skill.attach(Id { low: 9, high: 0x55 }, LOCAL_PLAYER, &mut owner_ids, season3());
        let object = remote.render(season3(), &Shown::SkillObject(skill), &mut ids, 0);
        assert_eq!(opcodes(&object), [events.id_table, events.object_state]);
        assert_eq!(opcodes(&remote.render(season3(), &Shown::SkillStopped(skill), &mut ids, 0)), [events.skill_stop]);
        assert_eq!(opcodes(&remote.render(season3(), &Shown::SkillObjectRemoved(skill), &mut ids, 0)), [events.object_removal]);
        assert!(remote.skills.is_empty());
        assert!(remote.render(season3(), &Shown::SkillObjectRemoved(skill), &mut ids, 0).is_empty(), "removed once");
    }

    #[test]
    fn a_deployment_is_shown_with_this_clients_ids_and_leaves_with_the_soldier() {
        let events = &season3().events;
        let npc = content::items::deployed_npc();
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = super::super::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let server_id = |low| Id { low, high: LOCAL_PLAYER.high };
        let mut barrier = Deployment::accepted(&request, npc, content::items::MAG_BARRIER, request.input_clock, 0, server_id(0x201), server_id(0x200));
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.instance, barrier.entity]);
        owner_ids.add(&barrier.npc_resources());
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 1, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::starting_at(0x5_0000), appearance, 0, 0);
        // Creation, then the spawn result in a later step, as the owner receives them.
        assert!(!barrier.update(LOCAL_PLAYER, u64::MAX / 2, 0, season3(), &owner_ids).is_empty());
        let created = remote.render(season3(), &Shown::Deployment(barrier), &mut ids, 0);
        assert_eq!(opcodes(&created)[0], events.id_table);
        let view = remote.deployments[&barrier.instance];
        assert!(view.entity != barrier.entity && ids.index(view.entity).is_some(), "this client's own entity");
        assert!(!barrier.update(LOCAL_PLAYER, u64::MAX / 2, 0, season3(), &owner_ids).is_empty());
        let linked = remote.render(season3(), &Shown::Deployment(barrier), &mut ids, 0);
        assert_eq!(opcodes(&linked), [events.health_snapshot, events.spawn_result]);
        assert_eq!(opcodes(&remote.remove(season3(), &ids)), [events.remove_entity, events.remove_entity]);
        // A client that starts seeing the soldier while the barrier stands gets its creation, and
        // the spawn result with the next tick.
        let mut late = IdTable::default();
        late.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let mut joined = Remote::new(entity, Inventory::starting_at(0x5_0000), remote.appearance.clone(), 0, 0);
        let created = joined.render(season3(), &Shown::Deployment(barrier), &mut late, 0);
        assert!(opcodes(&created).contains(&events.create_npc) && !opcodes(&created).contains(&events.spawn_result));
        assert_eq!(opcodes(&joined.render_pending(season3(), &mut late, 0, 0).unwrap()), [events.health_snapshot, events.spawn_result]);
        assert!(joined.render_pending(season3(), &mut late, 0, 0).unwrap().is_empty());
        // The soldier gets its loadout again once, seconds after it was shown.
        let redressed = opcodes(&joined.render_pending(season3(), &mut late, 0, REDRESS_DELAY_MS).unwrap());
        assert!(redressed.contains(&events.inventory_add) && redressed.contains(&events.inventory_equip));
        assert!(joined.render_pending(season3(), &mut late, 0, 2 * REDRESS_DELAY_MS).unwrap().is_empty());
        assert_eq!(opcodes(&remote.render(season3(), &Shown::DeploymentRemoved(barrier), &mut ids, 0)), [events.remove_entity]);
        assert!(remote.render(season3(), &Shown::DeploymentRemoved(barrier), &mut ids, 0).is_empty(), "removed once");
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
