//! Game layer: the world a connection joins and the handling of its client events.

mod abilities;
mod actions;
pub mod admin;
mod clock;
mod events;
mod input;
mod inventory;
mod loadout;
mod match_info;
mod navmesh;
mod playlists;
pub mod practice;
mod practice_stations;
mod talents;
mod props;
mod skills;
pub mod world;
mod world_info;
mod world_layers;

use serde_json::json;

use crate::backend::{OUTFIT, PlayerData, Slot};
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::session::Outgoing;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message, hex};

use actions::FactionRequest;
use events::ExitAfterlife;
use loadout::Selection;
use practice::Practice;
use world::{World, WorldKind};

/// A client event read from one of the runtime streams.
pub struct ClientEvent {
    pub stream_type: u16,
    pub frame: Vec<u8>,
    pub message: Message,
}

/// A choice the session saves with the backend before confirming it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Cosmetic(Slot, Id),
    /// A character's preferred outfit, from a faction request with this faction and sequence.
    Outfit { character: Id, outfit: Id, faction: i32, sequence: u32 },
}

impl Choice {
    /// The backend's key of the choice.
    pub fn key(&self) -> String {
        match self {
            Choice::Cosmetic(slot, _) => slot.name().to_owned(),
            Choice::Outfit { character, .. } => format!("{OUTFIT}{}", character.to_guid()),
        }
    }

    pub fn item(&self) -> Id {
        match *self {
            Choice::Cosmetic(_, item) | Choice::Outfit { outfit: item, .. } => item,
        }
    }
}

/// What a session's game task handles, in arrival order.
pub enum Input {
    Client(ClientEvent),
    Admin(admin::Command, tokio::sync::oneshot::Sender<anyhow::Result<serde_json::Value>>),
}

/// Per-connection game state. Events from all runtime streams are handled in order.
pub struct Game {
    build: &'static Build,
    ids: IdTable,
    admission: Admission,
    practice: Option<Practice>,
    /// Session time at which the match began (the first loadout); its played time sets a new time left.
    in_game_since: Option<u64>,
    /// The player's owned store items and equipped cosmetics (backend), sent once the player is ready.
    player: PlayerData,
    log: EventLog,
    conn: usize,
}

impl Game {
    pub fn new(build: &'static Build, world: World, ids: IdTable, admission: Admission, log: EventLog, conn: usize,
        settings: practice::Settings, player: PlayerData) -> Self {
        let practice = (world.kind == WorldKind::Practice).then(|| Practice::new(settings, player.outfits.clone()));
        Self { build, ids, admission, practice, in_game_since: None, player, log, conn }
    }

    /// The verified player's profile ID; anonymous joins have none.
    pub fn profile(&self) -> Option<&str> {
        self.admission.player.as_ref().map(|player| player.profile.as_str())
    }

    pub fn build(&self) -> &'static Build {
        self.build
    }

    /// A cosmetic or preferred-outfit request, which the session checks and saves with the
    /// backend first. None for other events.
    pub fn choice_request(&self, event: &ClientEvent) -> Option<anyhow::Result<Choice>> {
        if event.message.opcode == self.build.events.agent_actions {
            let requests = match FactionRequest::read_list(self.build, &event.message.body, world::LOCAL_PLAYER) {
                Ok(requests) => requests,
                Err(error) => return Some(Err(error)),
            };
            // The newest choice in the list counts.
            return requests.iter().rev().find_map(|request| request.preferred_outfit().map(|(character, outfit)|
                Ok(Choice::Outfit { character, outfit, faction: request.faction, sequence: request.sequence })));
        }
        events::equip_request(self.build, &event.message).map(|request| request.map(|(slot, item)| Choice::Cosmetic(slot, item)))
    }

    /// Confirms a saved choice, so the client applies it.
    pub fn confirm(&mut self, choice: Choice) -> Outgoing {
        self.log.event("cosmetic-equipped", json!({"conn": self.conn, "key": choice.key(), "item": choice.item().to_guid()}));
        match choice {
            Choice::Cosmetic(slot, item) => ("cosmetic-equipped", events::equipped(self.build, slot, item, &mut self.ids)),
            Choice::Outfit { character, outfit, faction, sequence } => {
                self.player.outfits.insert(character, outfit);
                if let Some(practice) = &mut self.practice {
                    practice.prefer_outfit(character, outfit);
                }
                ("outfit-preferred", events::preferred_outfit(self.build, character, outfit, faction, sequence, &mut self.ids))
            }
        }
    }

    pub fn choice_refused(&self, event: &ClientEvent, error: anyhow::Error) -> Option<Outgoing> {
        self.rejected(event, error)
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
        } else if opcode == events.skill_start && self.practice.is_some() {
            self.on_skill_start(event, server_clock)
        } else {
            None
        }
    }

    fn on_skill_start(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match skills::StartRequest::parse(&event.message.body, world::LOCAL_PLAYER) {
            Ok(request) => {
                let reply = self.practice.as_mut()?.on_skill_start(self.build, &request, &mut self.ids, server_clock);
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
        let practice = self.practice.as_mut()?;
        let before = practice.character();
        let previous_origin = practice.clock_origin();
        match practice.on_input(self.build, &event.message.body, &mut self.ids, server_clock) {
            Ok(reply) => {
                if let Some((input, elapsed)) = practice.clock_origin().filter(|origin| Some(*origin) != previous_origin) {
                    self.log.event("practice-clock-origin", json!({"conn": self.conn,
                        "inputClock": input as i64, "connectionElapsed": elapsed}));
                }
                if let Some(character) = practice.character().filter(|_| practice.character() != before) {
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
        let (label, mut reply) = match &mut self.practice {
            Some(practice) => ("practice-enter-world", practice.on_player_ready(self.build, &self.ids, server_clock)?),
            None => ("enter-world", events::enter_world(self.build)),
        };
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
        Some((label, reply))
    }

    fn on_profile_operation(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match loadout::selected(&event.message.body) {
            Ok(Some(Selection::Now(loadout))) => {
                self.log.event("practice-loadout-selected", json!({"conn": self.conn,
                    "loadoutLow": loadout.low, "loadoutHigh": loadout.high}));
                let reply = self.practice.as_mut()?.on_loadout(self.build, loadout, &mut self.ids)?;
                self.in_game_since.get_or_insert(server_clock);
                Some(("practice-match-start", reply))
            }
            Ok(Some(Selection::OnRespawn(loadout))) => {
                self.log.event("practice-respawn-loadout-selected", json!({"conn": self.conn,
                    "loadoutLow": loadout.low, "loadoutHigh": loadout.high}));
                self.practice.as_mut()?.on_respawn_loadout(self.build, loadout, &mut self.ids, server_clock)
                    .map(|reply| ("practice-loadout-change", reply))
            }
            Ok(None) => None,
            Err(error) => self.rejected(event, error),
        }
    }

    /// Respawn requests are echoed as the spawn, as the original server confirmed them.
    fn on_exit_afterlife(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Outgoing> {
        match ExitAfterlife::parse(&event.message.body) {
            Ok(request) if self.ids.index(request.agent).is_some() && self.ids.index(request.other).is_some() => {
                // A loadout changed during play is granted before the spawn, like the first one.
                let mut reply = match &mut self.practice {
                    Some(practice) => practice.on_respawn(self.build, &mut self.ids, server_clock),
                    None => Vec::new(),
                };
                reply.extend(request.message(self.build, &self.ids));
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
