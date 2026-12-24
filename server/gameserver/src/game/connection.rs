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
        if Some(opcode) == self.build.events.legacy_opt_in {
            return Some(legacy_opt_in(&event.message.body));
        }
        if Some(opcode) == self.build.events.prestige_start_request {
            return Some(prestige_start_request(&event.message.body));
        }
        if Some(opcode) == self.build.events.prestige_unlock_gear {
            return Some(prestige_unlock_request(&event.message.body));
        }
        events::equip_request(self.build, &event.message).map(|request| request.map(|(slot, item)| Choice::Cosmetic(slot, item)))
    }

    /// The custom playlist, which the session saves for the player's next menu.
    pub fn custom_playlists(&self, event: &ClientEvent) -> Option<anyhow::Result<Option<Vec<crate::wire::Id>>>> {
        (Some(event.message.opcode) == self.build.events.custom_playlists).then(|| super::playlists::custom(&event.message.body))
    }

    /// A loadout selection, which the session remembers for the player's next world.
    pub fn loadout_selection(&self, event: &ClientEvent) -> Option<loadout::LoadoutId> {
        if event.message.opcode != self.build.events.profile_operation { return None; }
        match loadout::selected(&event.message.body, self.build.custom_loadouts.count).ok()?? {
            // A loadout only some rounds offer is none to open the next world's menu on.
            loadout::Selection::Now(loadout::LoadoutId::Preset(id)) | loadout::Selection::OnRespawn(loadout::LoadoutId::Preset(id))
                if !crate::content::get().loadouts.iter().any(|loadout| loadout.id == id) => None,
            loadout::Selection::Now(selected) | loadout::Selection::OnRespawn(selected) => Some(selected),
        }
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

/// A legacy opt-in request (S3 530, serializer `2431920`): the cancelled group, then the started one.
fn legacy_opt_in(body: &[u8]) -> anyhow::Result<Choice> {
    use crate::wire::Id;
    let mut r = crate::wire::Reader::new(body);
    let group = |id: Id| (id != Id::NULL).then_some(id);
    let cancelled = group(r.raw_id()?);
    let started = group(r.raw_id()?);
    r.finish()?;
    Ok(Choice::LegacyOptIn { cancelled, started })
}

/// Client request to start the next Prestige track (S3 566 / S2 562, serializer `2248120`).
fn prestige_start_request(body: &[u8]) -> anyhow::Result<Choice> {
    let mut r = crate::wire::Reader::new(body);
    let action = r.int()?;
    anyhow::ensure!(action == 1, "unexpected prestige start action {action}");
    r.finish()?;
    Ok(Choice::PrestigeStart(None))
}

/// Client request to unlock a prestige-locked item with a Prestige Token (S3 565 / S2 561, serializer `22480c0`).
/// Only the requested item UID is read; lock status, list membership and token count are validated by the backend.
fn prestige_unlock_request(body: &[u8]) -> anyhow::Result<Choice> {
    use crate::wire::Id;
    let mut r = crate::wire::Reader::new(body);
    let item = r.raw_id()?;
    let _unlock_all_vault = r.boolean()?;
    let _is_vault = r.boolean()?;
    let _tokens = r.uint()?;
    r.finish()?;
    anyhow::ensure!(item != Id::NULL, "prestige unlock item must not be null");
    Ok(Choice::PrestigeUnlock { item, result: None })
}
