//! A player's connection outside their world: requests that need the backend or proxy first.
//! The session awaits those calls in arrival order, so the world never waits for them.

use std::collections::HashMap;

use serde_json::json;

use crate::build::Build;
use crate::eventlog::EventLog;

use super::actions::FactionRequest;
use super::loadout::{self, CustomLoadout, Edit};
use super::{ClientEvent, Choice, events, world};

pub struct Connection {
    build: &'static Build,
    profile: String,
    gameplay: bool,
    /// The player's saved custom loadouts, which edits apply to.
    loadouts: HashMap<usize, CustomLoadout>,
    returning_to_menu: bool,
    log: EventLog,
    conn: usize,
}

impl Connection {
    pub fn new(build: &'static Build, profile: String, gameplay: bool, loadouts: HashMap<usize, CustomLoadout>,
        log: EventLog, conn: usize) -> Self {
        Self { build, profile, gameplay, loadouts, returning_to_menu: false, log, conn }
    }

    pub fn conn(&self) -> usize {
        self.conn
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn build(&self) -> &'static Build {
        self.build
    }

    pub fn leave_match_request(&self, event: &ClientEvent) -> Option<anyhow::Result<i32>> {
        if event.message.opcode != self.build.events.leave_match || self.returning_to_menu { return None; }
        Some((|| {
            anyhow::ensure!(self.gameplay, "only gameplay worlds can return to the menu");
            let mut reader = crate::wire::Reader::new(&event.message.body);
            let reason = reader.int()?;
            reader.finish()?;
            anyhow::ensure!((0..=5).contains(&reason), "invalid match exit reason {reason}");
            Ok(reason)
        })())
    }

    pub fn menu_return_requested(&mut self, reason: i32) {
        self.returning_to_menu = true;
        self.log.event("leave-match-menu-requested", json!({"conn": self.conn, "reason": reason, "profile": self.profile}));
    }

    /// A cosmetic, preferred-outfit or custom loadout request, which the session checks and saves
    /// with the backend first. None for other events.
    pub fn choice_request(&self, event: &ClientEvent) -> Option<anyhow::Result<Choice>> {
        let opcode = event.message.opcode;
        let edit = if opcode == self.build.events.profile_operation {
            Edit::parse(&event.message.body, self.build.custom_loadouts.count)
        } else if opcode == self.build.events.change_loadout_name {
            Some(loadout::rename_request(&event.message.body, self.build.custom_loadouts.count)
                .map(|(index, name)| Edit::rename(index, name, self.custom_loadout(index))))
        } else {
            None
        };
        if let Some(edit) = edit {
            return Some(edit.and_then(|edit| {
                let loadout = edit.apply(&self.custom_loadout(edit.index))?;
                Ok(Choice::Loadout(Box::new((edit, loadout))))
            }));
        }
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

    /// Records a choice the backend saved; later edits apply to it.
    pub fn saved(&mut self, choice: &Choice) {
        if let Choice::Loadout(saved) = choice {
            self.loadouts.insert(saved.0.index, saved.1.clone());
        }
    }

    /// The player's custom loadout at `index`, or the build's default before they edited it.
    fn custom_loadout(&self, index: usize) -> CustomLoadout {
        self.loadouts.get(&index).cloned().unwrap_or_else(|| CustomLoadout::new(&self.build.custom_loadouts.default))
    }

    pub fn refused(&self, event: &ClientEvent, error: anyhow::Error) {
        self.log.event("client-event-error", json!({"conn": self.conn, "type": event.stream_type,
            "delimiter": event.message.opcode, "error": format!("{error:#}")}));
    }
}
