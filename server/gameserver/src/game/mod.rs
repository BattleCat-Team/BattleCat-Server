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

use std::sync::Arc;

use serde_json::json;

use crate::build::Build;
use crate::eventlog::EventLog;
use crate::session::Outgoing;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message, hex};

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
    /// Store UIDs the player owns (server.ini [Unlocks]), sent once the player is ready.
    owned_store_items: Arc<[Id]>,
    log: EventLog,
    conn: usize,
}

impl Game {
    pub fn new(build: &'static Build, world: World, ids: IdTable, admission: Admission, log: EventLog, conn: usize,
        settings: practice::Settings, owned_store_items: Arc<[Id]>) -> Self {
        let practice = (world.kind == WorldKind::Practice).then(|| Practice::new(settings));
        Self { build, ids, admission, practice, in_game_since: None, owned_store_items, log, conn }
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
        if !self.owned_store_items.is_empty() {
            reply.extend(events::owned_store_items(self.build, &self.owned_store_items, &mut self.ids));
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
