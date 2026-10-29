//! Game layer: the worlds players join and the handling of their client events.

mod abilities;
mod actions;
pub mod admin;
mod clock;
pub mod connection;
mod data_storage;
mod damage_feedback;
mod score_feedback;
mod events;
mod input;
pub mod instance;
mod inventory;
pub mod loadout;
mod match_info;
mod navmesh;
mod npc;
mod object_state;
mod player;
mod playlists;
pub mod practice;
mod practice_stations;
mod practice_targets;
mod remote_player;
mod talents;
mod skills;
pub mod world;
mod world_info;
mod world_layers;

use std::collections::HashMap;
use std::time::Instant;

use anyhow::Context;
use serde_json::json;

use crate::backend::{PlayerData, Slot, outfit_key};
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::session::Outgoing;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message, hex};

use events::ExitAfterlife;
use inventory::Inventory;
use remote_player::{Remote, Shown};
use loadout::{CustomLoadout, Edit, Selection};
use practice::Practice;
use world::{World, WorldKind};

pub struct ClientEvent {
    pub stream_type: u16,
    pub frame: Vec<u8>,
    pub message: Message,
}

/// A choice the session saves with the backend before confirming it.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Cosmetic(Slot, Id),
    /// A character's preferred outfit, from a faction request with this faction and sequence.
    Outfit { character: Id, outfit: Id, faction: i32, sequence: u32 },
    /// A custom loadout edit and the loadout it results in.
    Loadout(Box<(Edit, CustomLoadout)>),
}

/// A stand-in replaying the player's own input: its entity, the newest relayed sequence and its
/// distance from the player.
pub struct Mirror {
    entity: Id,
    relayed: Option<i32>,
    playback: input::Playback,
    offset: [f32; 3],
    inventory: Inventory,
}

/// What other members need to show a playing member.
pub struct Shared {
    conn: usize,
    slot: u64,
    appearance: player::Appearance,
    /// Their stream plays after this input sequence.
    sequence: i32,
    /// Their agent state bits: which are known, and their values.
    state: (u64, u64),
    /// Their ability uses still running.
    ongoing: Vec<Shown>,
    name: String,
    profile: String,
}

/// What a session's connection task handles, in arrival order.
pub enum Input {
    Client(ClientEvent),
    Admin(admin::Command, tokio::sync::oneshot::Sender<anyhow::Result<serde_json::Value>>),
}

/// A player inside a world: their ID table, admission and state there. The world's task handles
/// their events from all runtime streams in order.
pub struct Member {
    build: &'static Build,
    ids: IdTable,
    admission: Admission,
    practice: Option<Practice>,
    /// Session time is measured from the moment the player joined.
    started: Instant,
    /// Session time at which the match began (the first loadout); its played time sets a new time left.
    in_game_since: Option<u64>,
    /// Stand-ins for other players shown to this player (admin `bot`).
    bots: u64,
    /// A stand-in that replays this player's own input (admin `mirror`).
    mirror: Option<Mirror>,
    /// The newest of this player's input sequences relayed to the other members.
    relayed: Option<i32>,
    /// Other members by connection, as shown to this player; None when this build cannot show them.
    remotes: HashMap<usize, Option<Remote>>,
    /// The agent state bits this player reported: which are known, and their values.
    state: (u64, u64),
    /// What the other members have yet to see of this player beyond the relayed input.
    shown: Vec<Shown>,
    /// The player's owned store items and equipped cosmetics (backend), sent once the player is ready.
    player: PlayerData,
    log: EventLog,
    conn: usize,
}

impl Member {
    pub fn new(build: &'static Build, world: World, ids: IdTable, admission: Admission, log: EventLog, conn: usize,
        settings: practice::Settings, player: PlayerData) -> Self {
        let practice = (world.kind == WorldKind::Practice).then(|| {
            let mut practice = Practice::new(settings, player.outfits.clone());
            practice.player.set_custom_loadouts(player.loadouts.clone());
            practice
        });
        Self { build, ids, admission, practice, started: Instant::now(), in_game_since: None, bots: 0, mirror: None, relayed: None,
            remotes: HashMap::new(), state: (0, 0), shown: Vec::new(), player, log, conn }
    }

    pub fn conn(&self) -> usize {
        self.conn
    }

    /// How other members see this player, once they play.
    fn appearance(&self) -> Option<player::Appearance> {
        self.practice.as_ref()?.player.appearance(self.build)
    }

    fn playing(&self) -> bool {
        self.practice.as_ref().is_some_and(|practice| practice.player.phase == player::Phase::Playing)
    }

    fn input_checkpoint(&self) -> Option<input::Checkpoint> {
        self.practice.as_ref()?.player.input
    }

    fn inventory(&self) -> Option<&Inventory> {
        Some(&self.practice.as_ref()?.player.inventory)
    }

    /// Another member's soldier in this player's view, playing their input after `sequence`.
    fn show_remote(&mut self, other: &Shared, entity: Id, items: u64) -> anyhow::Result<(Vec<u8>, Inventory)> {
        let player = remote_player::RemotePlayer { entity, role: npc::PLAYER_ROLE, spawn: crate::content::get().practice_zone.spawn,
            health: other.appearance.health, input_sequence: other.sequence, profile: remote_player::profile_key(&other.profile)?,
            name: other.name.clone() };
        let server_clock = self.server_clock();
        remote_player::show(self.build, &player, &other.appearance, items, &mut self.ids, server_clock)
    }

    /// The player's input replayed on their mirror, if they have one.
    fn mirror_input(&mut self, body: &[u8], previous: Option<input::Checkpoint>) -> anyhow::Result<Option<Vec<u8>>> {
        let (Some(mirror), Some(practice)) = (self.mirror.as_mut(), self.practice.as_ref()) else { return Ok(None) };
        // The player's input origin plus the offset, so they see the stand-in copy them.
        let entry = crate::content::get().practice_zone.spawn.position;
        let origin = std::array::from_fn(|axis| entry[axis] + mirror.offset[axis]);
        let Some(relayed) = input::relay(self.build, body, world::LOCAL_PLAYER, previous, player::INITIAL_HEALTH, &mut mirror.relayed,
            origin)? else { return Ok(None) };
        let relayed = relayed.translated(|id|
            remote_player::counterpart(id, mirror.entity, &practice.player.inventory, &mirror.inventory, |_| None));
        let Some(played) = relayed.play(&mut mirror.playback) else { return Ok(None) };
        remote_player::relayed_input(self.build, mirror.entity, &played, &mut self.ids).map(Some)
    }

    /// Dresses another member's soldier in their changed appearance. A failed update is not
    /// repeated; the member's next change tries again.
    fn update_remote(&mut self, conn: usize, appearance: &player::Appearance) -> anyhow::Result<Vec<u8>> {
        let Some(Some(remote)) = self.remotes.get_mut(&conn) else { anyhow::bail!("the member is not shown to this player") };
        let frames = remote_player::dress(self.build, remote.entity, &mut remote.inventory, Some(&remote.appearance), appearance,
            &mut self.ids);
        remote.appearance = appearance.clone();
        frames
    }

    /// Takes what the other members have yet to see of this player.
    fn take_shown(&mut self) -> Vec<Shown> {
        let mut shown = std::mem::take(&mut self.shown);
        if let Some(practice) = &mut self.practice {
            shown.extend(practice.player.abilities.take_shown());
        }
        shown
    }

    fn ongoing(&self) -> Vec<Shown> {
        self.practice.as_ref().map_or_else(Vec::new, |practice| practice.player.abilities.ongoing())
    }

    /// Uses of other members held back for this tick, and due redresses of their soldiers.
    fn render_pending(&mut self) -> Vec<u8> {
        let server_clock = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let Some(practice) = &self.practice else { return Vec::new() };
        let clock = practice.player.snapshot_clock(self.build, server_clock);
        let mut frames = Vec::new();
        for remote in self.remotes.values_mut().flatten() {
            match remote.render_pending(self.build, &mut self.ids, clock, server_clock) {
                Ok(rendered) => frames.extend(rendered),
                Err(error) => self.log.event("remote-redress-failed", json!({"conn": self.conn, "error": format!("{error:#}")})),
            }
        }
        frames
    }

    /// Shows another member's use on their soldier in this player's view.
    fn render_shown(&mut self, conn: usize, shown: &Shown) -> anyhow::Result<Vec<u8>> {
        let Some(Some(remote)) = self.remotes.get_mut(&conn) else { anyhow::bail!("the member is not shown to this player") };
        let server_clock = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let clock = self.practice.as_ref().context("only Practice shows other players")?.player.snapshot_clock(self.build, server_clock);
        Ok(remote.render(self.build, shown, &mut self.ids, clock))
    }

    /// The client reports its own agent's state bits; the other members see them on its soldier.
    fn on_agent_report(&mut self, event: &ClientEvent) -> Option<Outgoing> {
        match remote_player::reported_state(&event.message.body, world::LOCAL_PLAYER) {
            Ok(Some((changed, values))) => {
                let (known, current) = self.state;
                self.state = (known | changed, current & !changed | values & changed);
                self.shown.push(Shown::State { changed, values });
            }
            Ok(None) => {}
            Err(error) => return self.rejected(event, error),
        }
        None
    }

    /// Milliseconds since the player joined.
    pub fn server_clock(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Advances the player's time-driven world state.
    pub fn tick(&mut self, server_clock: u64) -> Option<Outgoing> {
        let frames = self.practice.as_mut()?.tick(self.build, &mut self.ids, server_clock);
        (!frames.is_empty()).then_some(("practice-tick", frames))
    }

    pub fn confirm(&mut self, choice: Choice) -> Outgoing {
        match choice {
            Choice::Cosmetic(slot, item) => {
                self.log.event("cosmetic-equipped", json!({"conn": self.conn, "key": slot.name(), "item": item.to_guid()}));
                ("cosmetic-equipped", events::equipped(self.build, slot, item, &mut self.ids))
            }
            Choice::Outfit { character, outfit, faction, sequence } => {
                self.log.event("cosmetic-equipped", json!({"conn": self.conn, "key": outfit_key(character), "item": outfit.to_guid()}));
                self.player.outfits.insert(character, outfit);
                if let Some(practice) = &mut self.practice {
                    practice.player.prefer_outfit(character, outfit);
                }
                ("outfit-preferred", events::preferred_outfit(self.build, character, outfit, faction, sequence, &mut self.ids))
            }
            Choice::Loadout(saved) => {
                let (edit, loadout) = *saved;
                let current = self.custom_loadout(edit.index);
                let reply = edit.confirmation(self.build, &mut self.ids, &current, &loadout);
                self.log.event("custom-loadout-saved", json!({"conn": self.conn, "index": edit.index, "loadout": loadout}));
                if let Some(practice) = &mut self.practice {
                    practice.player.save_loadout(edit.index, loadout.clone());
                }
                self.player.loadouts.insert(edit.index, loadout);
                ("custom-loadout-saved", reply)
            }
        }
    }

    /// The player's custom loadout at `index`, or the build's default before they edited it.
    fn custom_loadout(&self, index: usize) -> CustomLoadout {
        self.player.loadouts.get(&index).cloned().unwrap_or_else(|| CustomLoadout::new(&self.build.custom_loadouts.default))
    }

    /// Handles one client event; `server_clock` is the session time in milliseconds.
    pub fn handle(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        let events = &self.build.events;
        let opcode = event.message.opcode;
        if opcode == events.input_batch && self.practice.is_some() {
            self.on_input(event, server_clock)
        } else if opcode == events.client_player_ready {
            self.on_player_ready(server_clock)
        } else if opcode == events.request_matchmaking_token {
            let token = self.admission.issue_matchmaking_token();
            match token.and_then(|token| token.event(self.build, &event.message.body, &self.ids)) {
                Ok(reply) => Some(("matchmaking-token", reply)),
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.profile_operation && self.practice.is_some() {
            self.on_profile_operation(event, server_clock)
        } else if opcode == events.exit_afterlife {
            self.on_exit_afterlife(event, server_clock)
        } else if opcode == events.health_snapshot && self.practice.is_some() {
            self.on_agent_report(event)
        } else if opcode == events.skill_start && self.practice.is_some() {
            self.on_skill_start(event, server_clock)
        } else if opcode == events.skill_object_request && self.practice.is_some() {
            let request = match skills::ObjectRequest::parse(self.build, &event.message.body, world::LOCAL_PLAYER) {
                Ok(request) => request,
                Err(error) => return self.rejected(event, error),
            };
            match self.practice.as_mut()?.player.on_skill_object(self.build, &request, &mut self.ids) {
                Ok(reply) => reply.map(|reply| ("practice-skill-object", reply)),
                Err(error) => self.rejected(event, error),
            }
        } else {
            None
        }
    }

    fn on_skill_start(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match skills::StartRequest::parse(&event.message.body, world::LOCAL_PLAYER) {
            Ok(request) => {
                let reply = self.practice.as_mut()?.player.on_skill_start(self.build, &request, &mut self.ids, server_clock);
                self.log.event(if reply.is_some() { "practice-skill-start-replied" } else { "practice-skill-start-unimplemented" }, json!({"conn": self.conn,
                    "script": request.scripts[0].to_guid(), "instance": request.instance.to_guid(),
                    "argumentTypes": request.arguments.iter().map(|argument| &argument.type_name).collect::<Vec<_>>(),
                    "flags": request.flags, "reusedInstance": request.reused_instance}));
                reply.map(|reply| ("practice-skill-instance", reply))
            }
            Err(error) => self.rejected(event, error),
        }
    }

    fn on_input(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        let previous = self.practice.as_ref()?.player.input;
        let mirrored = self.mirror_input(&event.message.body, previous);
        let reply = self.on_practice_input(event, server_clock);
        match mirrored {
            Ok(None) => reply,
            Ok(Some(frames)) => {
                let (label, mut reply) = reply.unwrap_or(("practice-mirror", Vec::new()));
                reply.extend(frames);
                Some((label, reply))
            }
            Err(error) => {
                self.log.event("practice-mirror-unsupported", json!({"conn": self.conn, "error": format!("{error:#}")}));
                reply
            }
        }
    }

    fn on_practice_input(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        let practice = self.practice.as_mut()?;
        let before = practice.player.character();
        let previous_origin = practice.player.clock_origin();
        match practice.on_input(self.build, &event.message.body, &mut self.ids, server_clock) {
            Ok(reply) => {
                if let Some((input, elapsed)) = practice.player.clock_origin().filter(|origin| Some(*origin) != previous_origin) {
                    self.log.event("practice-clock-origin", json!({"conn": self.conn,
                        "inputClock": input as i64, "connectionElapsed": elapsed}));
                }
                if let Some(character) = practice.player.character().filter(|_| practice.player.character() != before) {
                    self.log.event("practice-character-request", json!({"conn": self.conn, "type": event.stream_type,
                        "character": character.to_guid(), "applied": false}));
                }
                reply.map(|reply| ("practice-input-checkpoint", reply))
            }
            Err(error) => {
                self.log.event("practice-input-unsupported", json!({"conn": self.conn, "type": event.stream_type,
                    "hex": hex::encode(&event.frame), "error": format!("{error:#}")}));
                None
            }
        }
    }

    fn on_player_ready(&mut self, server_clock: u64) -> Option<Outgoing> {
        let (label, enter_world) = match &mut self.practice {
            Some(practice) => ("practice-enter-world", practice.on_player_ready(self.build, &self.ids, server_clock)?),
            None => ("enter-world", events::enter_world(self.build)),
        };
        let mut reply = Vec::new();
        if !self.player.owned.is_empty() {
            reply.extend(events::owned_store_items(self.build, &self.player.owned, &mut self.ids));
        }
        for (slot, item) in equipped_cosmetics(self.build, &self.player.cosmetics) {
            reply.extend(events::equipped(self.build, slot, item, &mut self.ids));
        }
        let mut outfits: Vec<(Id, Id)> = self.player.outfits.iter().map(|(&character, &outfit)| (character, outfit)).collect();
        outfits.sort_by_key(|&(character, _)| character.to_guid());
        for (character, outfit) in outfits {
            let faction = crate::content::get().character(character).map_or(self.build.layout.faction_none, |known| known.faction);
            reply.extend(events::preferred_outfit(self.build, character, outfit, faction, 0, &mut self.ids));
        }
        // Opening faction selection builds its tiles from the ownership already received.
        reply.extend(enter_world);
        Some((label, reply))
    }

    fn on_profile_operation(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match loadout::selected(&event.message.body, self.build.custom_loadouts.count) {
            Ok(Some(Selection::Now(loadout))) => {
                self.log.event("practice-loadout-selected", json!({"conn": self.conn,
                    "loadout": format!("{loadout:?}")}));
                let reply = match self.practice.as_mut()?.on_loadout(self.build, loadout, &mut self.ids) {
                    Ok(reply) => reply?,
                    Err(error) => return self.rejected(event, error),
                };
                self.in_game_since.get_or_insert(server_clock);
                Some(("practice-match-start", reply))
            }
            Ok(Some(Selection::OnRespawn(loadout))) => {
                self.log.event("practice-respawn-loadout-selected", json!({"conn": self.conn,
                    "loadout": format!("{loadout:?}")}));
                match self.practice.as_mut()?.on_respawn_loadout(self.build, loadout, &mut self.ids, server_clock) {
                    Ok(reply) => reply.map(|reply| ("practice-loadout-change", reply)),
                    Err(error) => self.rejected(event, error),
                }
            }
            Ok(None) => None,
            Err(error) => self.rejected(event, error),
        }
    }

    /// The client requests a respawn; the server chooses its position.
    fn on_exit_afterlife(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match ExitAfterlife::request(&event.message.body, world::LOCAL_PLAYER) {
            Ok(request) if self.ids.index(request.other).is_some() => {
                // A loadout changed during play is granted before the spawn, like the first one.
                let reply = match &mut self.practice {
                    Some(practice) => match practice.respawn(self.build, crate::content::get().practice_zone.spawn, &mut self.ids, server_clock) {
                        Ok(reply) => reply,
                        Err(error) => return self.rejected(event, error),
                    },
                    None => request.message(self.build, &self.ids),
                };
                Some(("exit-afterlife", reply))
            }
            Ok(request) => {
                self.log.event("exit-afterlife-unknown-ids", json!({"conn": self.conn, "request": format!("{request:?}")}));
                None
            }
            Err(error) => self.rejected(event, error),
        }
    }

    fn rejected(&self, event: &ClientEvent, error: anyhow::Error) -> Option<Outgoing> {
        self.log.event("client-event-error", json!({"conn": self.conn, "type": event.stream_type,
            "delimiter": event.message.opcode, "error": format!("{error:#}")}));
        None
    }
}

/// Each slot's saved cosmetic, otherwise the build's default.
fn equipped_cosmetics(build: &Build, saved: &[(Slot, Id)]) -> Vec<(Slot, Id)> {
    Slot::ALL.into_iter().filter_map(|slot| {
        let item = saved.iter().find(|(saved, _)| *saved == slot).map(|&(_, item)| item);
        item.or_else(|| build.default_cosmetics.get(&slot).copied()).map(|item| (slot, item))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    #[test]
    fn ownership_reaches_the_client_before_practice_opens_faction_selection() {
        use crate::wire::FrameReader;
        for build in crate::build::all() {
            let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            let world = World { kind: WorldKind::Practice, map: crate::content::get().practice_zone.map };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            let folder = std::env::temp_dir().join(format!("battlecat-ownership-order-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let owned = Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap();
            let player = PlayerData { owned: vec![owned], ..PlayerData::default() };
            let mut game = Member::new(build, world, ids, admission, log, 1, practice::Settings::default(), player);
            let (_, frames) = game.on_player_ready(0).unwrap();
            let mut reader = FrameReader::default();
            reader.push(&frames);
            let messages: Vec<Message> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).collect();
            let at = |opcode| messages.iter().position(|message| message.opcode == opcode).unwrap();
            assert!(at(build.events.owned_store_items) < at(build.events.enter_world));
            assert!(at(build.events.owned_store_items) < at(build.events.game_mode_state));
            assert!(game.on_player_ready(1).is_none(), "a repeated ready event must not reopen selection");
        }
    }

    #[test]
    fn a_client_respawn_completes_at_the_server_spawn_instead_of_the_death_position() {
        use crate::wire::{FrameReader, Writer};
        for build in crate::build::all() {
            let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            let zone = &crate::content::get().practice_zone;
            let world = World { kind: WorldKind::Practice, map: zone.map };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            ids.add(&crate::game::match_info::practice_ids());
            let folder = std::env::temp_dir().join(format!("battlecat-respawn-test-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let mut game = Member::new(build, world, ids, admission, log, 1, practice::Settings::default(), PlayerData::default());
            game.on_player_ready(0).unwrap();
            game.practice.as_mut().unwrap().on_loadout(build, loadout::LoadoutId::Custom(0), &mut game.ids).unwrap().unwrap();
            let requested = ExitAfterlife { position: [1.0, 2.0, 3.0], angle: 1.25, kind: 0,
                ..ExitAfterlife::spawn(world::LOCAL_PLAYER, zone.spawn) };
            let mut raw = Writer::default();
            raw.id(requested.agent);
            for coordinate in requested.position { raw.float(coordinate); }
            raw.float(requested.angle); raw.int(requested.health); raw.int(requested.kind); raw.id(requested.other);
            raw.u64(requested.first); raw.u64(requested.second);
            let body = raw.into_bytes();
            let frame = crate::wire::message(build.events.exit_afterlife, &body);
            let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            let (_, frames) = game.handle(&event, 1000).expect("respawn response");
            let mut reader = FrameReader::default(); reader.push(&frames);
            let messages: Vec<Message> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).collect();
            let response = messages.last().unwrap();
            assert_eq!(response.opcode, build.events.exit_afterlife);
            let expected = ExitAfterlife::spawn(world::LOCAL_PLAYER, zone.spawn);
            assert_eq!(response.body, Message::parse(&expected.message(build, &game.ids)).unwrap().body);
            assert_ne!(expected.position, requested.position);
            assert_eq!(expected.kind, 0, "the local player needs the positional spawn variant");
            assert_eq!(expected.health, 0, "health is restored in the preceding snapshot");
            let input = match build.codec {
                crate::build::Codec::Season2 => vec![0, 1, 0, 2, 0, 0, 0, 0],
                crate::build::Codec::Season3 => vec![0, 1, 0, 3, 0, 0, 0],
            };
            let frame = crate::wire::message(build.events.input_batch, &input);
            let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            let (_, frames) = game.handle(&event, 1001).expect("spawn movement correction");
            let mut reader = FrameReader::default(); reader.push(&frames);
            let ack = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!(ack, Message::parse(&input::ack(build, world::LOCAL_PLAYER,
                input::Checkpoint { sequence: 1, clock: 0 }, 0, Some(zone.spawn), &game.ids)).unwrap(),
                "the movement correction must also use the server spawn, not the death position");
        }
    }

    #[test]
    fn saved_cosmetics_replace_the_builds_defaults() {
        for build in crate::build::all() {
            assert_eq!(equipped_cosmetics(build, &[]).len(), Slot::ALL.len(), "{} has a default for every slot", build.name);
        }
        let defaults = &season3().default_cosmetics;
        assert_eq!(equipped_cosmetics(season3(), &[]), Slot::ALL.map(|slot| (slot, defaults[&slot])));
        let echelon = Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap();
        assert_eq!(equipped_cosmetics(season3(), &[(Slot::PlayerCard, echelon)]),
            [(Slot::Pose, defaults[&Slot::Pose]), (Slot::PlayerCard, echelon), (Slot::EmojiPack, defaults[&Slot::EmojiPack])]);
    }
}
