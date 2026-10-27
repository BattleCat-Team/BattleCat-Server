//! Practice Zone instance: PlayerReady -> faction/loadout selection -> in game.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;

use crate::build::{Build, Codec};
use crate::wire::{Id, IdTable};

use crate::content;

use super::actions::{BasicAction, Echo, FACTION_ON_RESPAWN, FactionUpdate};
use super::clock::Clock;
use super::events::{self, ExitAfterlife};
use super::input::{self, Checkpoint};
use super::inventory::Inventory;
use super::loadout::{CustomLoadout, LoadoutId};
use super::match_info::{self, GameModeState};
use super::skills::StartRequest;
use super::world::LOCAL_PLAYER;
use super::{navmesh, practice_stations, world_layers};

use super::abilities::{Abilities, Refill};
use super::skills;
use super::talents::Talents;

const INITIAL_HEALTH: i32 = 100;
/// Persistent world script, outside the inventory's item-instance range (0x100 and up).
const REFILL_INSTANCE: Id = Id { low: 2, ..LOCAL_PLAYER };
/// A placed ability is ready again when the original Practice graph resets its native cooldown
/// (docs/abilities.md); the HUD shows it ready from then on.
const ABILITY_REFILL_MS: u64 = 225;
/// The ultimate is ready again before the client's native short recharge allows another use.
const ULTIMATE_REFILL_MS: u64 = 1000;
const GADGET_REFILL_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    /// Waiting for the client's PlayerReady.
    #[default]
    AwaitingPlayer,
    /// The faction/loadout menu is open.
    SelectingLoadout,
    Playing,
}

/// When a loadout, faction, ability or character chosen during play takes effect
/// (server.ini [Practice] LoadoutChange).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoadoutChange {
    /// At once, without waiting for a respawn.
    #[default]
    Immediate,
    /// At the next respawn, as the client announces ("Changes apply on respawn").
    Respawn,
}

/// Host settings of Practice sessions (server.ini [Practice]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Time limit of the session.
    pub session: Duration,
    pub loadout_change: LoadoutChange,
}

impl Default for Settings {
    fn default() -> Self {
        Self { session: Duration::from_secs(60 * 60), loadout_change: LoadoutChange::Immediate }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Practice {
    stations: practice_stations::Stations,
    settings: Settings,
    phase: Phase,
    input: Option<Checkpoint>,
    /// Rebase client movement at the next fresh input checkpoint after a respawn.
    position_correction: Option<content::Spawn>,
    clock: Clock,
    /// Sequences of the newest echoed basic, navigation and weapon actions.
    action: Option<u32>,
    navigation: Option<u32>,
    weapon: Option<u32>,
    weapon_state: Option<u32>,
    equip: Option<u32>,
    loadout: Option<LoadoutId>,
    loadout_contents: Option<content::Loadout>,
    /// A loadout changed during play, granted at the next respawn.
    respawn_loadout: Option<LoadoutId>,
    custom_loadouts: HashMap<usize, CustomLoadout>,
    /// Newest confirmed character change and the sequence of its request.
    character: Option<(Id, u32)>,
    /// Newest faction and ability choice and the sequence of its request.
    faction: Option<(i32, Id, u32)>,
    /// The faction, ability and character this client last received.
    applied: Option<Applied>,
    inventory: Inventory,
    abilities: Abilities,
    talents: Talents,
    /// Character -> the player's preferred outfit, worn instead of the character's default.
    outfits: HashMap<Id, Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Applied {
    faction: i32,
    ability: Id,
    character: Option<Id>,
}

impl Default for Practice {
    fn default() -> Self {
        Self::new(Settings::default(), HashMap::new())
    }
}

impl Practice {
    pub fn new(settings: Settings, outfits: HashMap<Id, Id>) -> Self {
        let refill = Refill { ability_ms: ABILITY_REFILL_MS, ultimate_ms: ULTIMATE_REFILL_MS,
            gadget_ms: GADGET_REFILL_MS };
        Self { stations: practice_stations::Stations::default(), settings, phase: Phase::default(), input: None, position_correction: None, clock: Clock::default(), action: None, navigation: None,
            weapon: None, weapon_state: None, equip: None, loadout: None, respawn_loadout: None, character: None,
            faction: None, applied: None, inventory: Inventory::default(), abilities: Abilities::new(refill),
            talents: Talents::default(), outfits, custom_loadouts: HashMap::new(), loadout_contents: None }
    }

    pub fn set_custom_loadouts(&mut self, loadouts: HashMap<usize, CustomLoadout>) {
        self.custom_loadouts = loadouts;
    }

    pub fn save_loadout(&mut self, index: usize, loadout: CustomLoadout) {
        self.custom_loadouts.insert(index, loadout);
    }

    /// The outfit the character wears from its next selection on.
    pub fn prefer_outfit(&mut self, character: Id, outfit: Id) {
        self.outfits.insert(character, outfit);
    }

    pub fn clock_origin(&self) -> Option<(u64, u64)> {
        self.clock.origin()
    }

    /// The character the player confirmed last, applied with its default outfit.
    pub fn character(&self) -> Option<Id> {
        self.character.map(|(character, _)| character)
    }

    /// A skill graph the client started for its own prediction.
    pub fn on_skill_start(&mut self, build: &Build, request: &StartRequest, ids: &mut IdTable, now: u64) -> Option<Vec<u8>> {
        if self.phase != Phase::Playing {
            return None;
        }
        self.abilities.on_skill_start(build, &mut self.inventory, request, ids, now)
    }

    pub fn on_skill_object(&mut self, build: &Build, request: &skills::ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        self.playing()?;
        self.abilities.on_object(build, request, ids)
    }

    /// Agent snapshots carry the input clock in S2 and the server clock in S3.
    fn snapshot_clock(&self, build: &Build, server_clock: u64) -> i64 {
        (if build.codec == Codec::Season2 { self.clock.now(server_clock) } else { server_clock }) as i64
    }

    /// PlayerReady confirms the local agent exists: initialize it, then enable the world.
    /// Vitals precede everything else, even when the first input batch is unsupported.
    pub fn on_player_ready(&mut self, build: &Build, ids: &IdTable, server_clock: u64) -> Option<Vec<u8>> {
        if self.phase != Phase::AwaitingPlayer {
            return None;
        }
        let mut reply = events::health_snapshot(build, LOCAL_PLAYER, self.snapshot_clock(build, server_clock), INITIAL_HEALTH, ids);
        reply.extend(events::stamina_snapshot(build, LOCAL_PLAYER, build.practice.initial_stamina, ids));
        reply.extend(world_layers::practice(build, ids));
        reply.extend(navmesh::practice(build));
        reply.extend(events::enter_world(build));
        // No time limit: the client confirms its loadout as soon as the menu opens, which starts the session.
        reply.extend(match_info::game_mode_state(build, GameModeState::FactionAndLoadoutSelection, Duration::ZERO, Duration::ZERO));
        self.phase = Phase::SelectingLoadout;
        Some(reply)
    }

    /// The first loadout confirmation starts the session. MatchInfo needs the loaded PvP
    /// manager; sending ShootingRange at PlayerReady auto-equips the current loadout and
    /// skips the visible faction menu, so the mode is applied only now. The client confirms
    /// its current loadout when the menu opens and the chosen one afterwards: a later
    /// selection replaces the granted weapons.
    pub fn on_loadout(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        if self.phase == Phase::AwaitingPlayer {
            return Ok(None);
        }
        let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
        if self.loadout == Some(loadout) && self.loadout_contents.as_ref() == Some(&contents) { return Ok(None); }
        let granted = self.grant(build, &contents, ids)?;
        self.loadout = Some(loadout);
        self.respawn_loadout = None;
        if self.phase == Phase::Playing {
            return Ok(Some(granted));
        }
        self.phase = Phase::Playing;
        let mut reply = match_info::practice(build, ids);
        reply.extend(match_info::game_mode_state(build, GameModeState::InGame, self.settings.session, Duration::ZERO));
        // The loadout's weapons enter the inventory before the spawn, with their initial ammo.
        reply.extend(granted);
        reply.extend(ExitAfterlife::spawn(LOCAL_PLAYER, content::get().practice_zone.spawn).message(build, ids));
        reply.extend(self.stations.initialize(build, ids, content::get().practice_zone.spawn.position));
        // The original Practice graph removes native cooldowns after 225 ms and restores supplies.
        let script = content::get().practice_zone.refill_script;
        reply.extend(events::announce(build, ids, &[script, REFILL_INSTANCE]));
        reply.extend(skills::start(build, LOCAL_PLAYER, script, REFILL_INSTANCE, ids));
        Ok(Some(reply))
    }

    /// A loadout changed during play is granted at once or waits for the next respawn,
    /// depending on the host setting.
    pub fn on_respawn_loadout(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        if self.phase != Phase::Playing {
            return Ok(None);
        }
        let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
        self.respawn_loadout = (self.loadout != Some(loadout) || self.loadout_contents.as_ref() != Some(&contents)).then_some(loadout);
        match self.settings.loadout_change {
            LoadoutChange::Immediate => Ok(Some(self.on_respawn(build, ids, server_clock)?).filter(|reply| !reply.is_empty())),
            LoadoutChange::Respawn => Ok(None),
        }
    }

    /// Grants a loadout and applies a faction choice made during play; the caller sends the
    /// spawn afterwards.
    pub fn on_respawn(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        let mut frames = match self.respawn_loadout {
            Some(loadout) => {
                let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
                let frames = self.grant(build, &contents, ids)?;
                self.loadout = Some(loadout);
                self.respawn_loadout = None;
                frames
            }
            None => Vec::new(),
        };
        frames.extend(self.abilities.stop_ultimate(build, ids));
        frames.extend(self.apply_faction(build, ids, server_clock));
        Ok(frames)
    }

    /// An actual spawn restores vitals and supplies; immediate loadout changes do not.
    pub fn respawn(&mut self, build: &Build, spawn: content::Spawn, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        self.respawn_loadout = Some(self.respawn_loadout.or(self.loadout).context("the player has no selected loadout")?);
        let mut frames = self.on_respawn(build, ids, server_clock)?;
        frames.extend(self.admin_heal(build, ids, server_clock)?);
        frames.extend(events::stamina_snapshot(build, LOCAL_PLAYER, build.practice.initial_stamina, ids));
        frames.extend(ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, ids));
        frames.extend(self.stations.position(build, ids, spawn.position));
        self.position_correction = Some(spawn);
        Ok(frames)
    }

    /// Applies the newest faction, ability and character choice. The client only requests
    /// them (kinds 1 and 5); the server grants the faction's skills, then sets the faction with
    /// both skill items, the character and its default outfit with immediate FactionUpdateActions.
    /// Unchanged parts are not resent.
    fn apply_faction(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let Some((faction, requested, _)) = self.faction else { return Vec::new() };
        let Some(data) = content::get().faction(faction) else { return Vec::new() };
        let Some(ability) = data.ability(requested) else { return Vec::new() };
        let wanted = Applied { faction, ability, character: self.character() };
        let previous = self.applied;
        if previous == Some(wanted) {
            return Vec::new();
        }
        let mut frames = Vec::new();
        if previous.is_none_or(|applied| (applied.faction, applied.ability) != (faction, ability)) {
            frames.extend(self.abilities.end_skill_uses(build, ids));
            frames.extend(self.inventory.grant_skills(build, LOCAL_PLAYER, ability, data.ultimate, ids));
            let skills = self.inventory.skill_items().expect("granted skills");
            let update = FactionUpdate { ability, skills, skill_modules: self.inventory.skill_modules(),
                ..FactionUpdate::new(FactionUpdate::FACTION, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        // Ability and character changes within a faction keep its passive talents running.
        if previous.is_none_or(|applied| applied.faction != faction) {
            frames.extend(self.talents.apply(build, data, &mut self.inventory, ids));
            // As at a spawn, the player starts the new faction at its full health.
            let health = max_health(build, Some(faction));
            frames.extend(events::health_snapshot(build, LOCAL_PLAYER, self.snapshot_clock(build, server_clock), health, ids));
        }
        if let Some(character) = wanted.character.filter(|&character| previous.is_none_or(|applied| applied.character != Some(character))) {
            let outfit = self.outfits.get(&character).copied()
                .or_else(|| content::get().character(character).and_then(|character| character.default_outfit));
            frames.extend(events::announce(build, ids, &[Some(character), outfit].into_iter().flatten().collect::<Vec<_>>()));
            let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
            if let Some(outfit) = outfit {
                let update = FactionUpdate { outfit, ..FactionUpdate::new(FactionUpdate::OUTFIT, faction) };
                frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
                frames.extend(self.inventory.grant_outfit(build, LOCAL_PLAYER, outfit, ids));
            }
        }
        self.applied = Some(wanted);
        frames
    }

    fn resolve(&self, build: &Build, loadout: LoadoutId) -> Option<content::Loadout> {
        Some(match loadout {
            LoadoutId::Preset(id) => content::get().loadout(id)?.clone(),
            LoadoutId::Custom(index) => {
                if index >= build.custom_loadouts.count { return None; }
                self.custom_loadouts.get(&index).cloned()
                    .unwrap_or_else(|| CustomLoadout::new(&build.custom_loadouts.default)).inventory()?
            }
        })
    }

    fn grant(&mut self, build: &Build, loadout: &content::Loadout, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        let granted = self.inventory.grant(build, LOCAL_PLAYER, loadout, ids)?;
        self.loadout_contents = Some(loadout.clone());
        let mut frames = self.abilities.stop_ultimate(build, ids);
        frames.extend(granted);
        self.abilities.end_gadget_refill();
        Ok(frames)
    }

    /// Acknowledges the newest input record and echoes newly accepted actions. A batch that
    /// fails to decode leaves the session unchanged.
    pub fn on_input(&mut self, build: &Build, body: &[u8], ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        let batch = input::decode(build, body, LOCAL_PLAYER, self.input)?;
        let checkpoint = batch.newest(self.input);
        let clock = match checkpoint {
            Some(checkpoint) => self.clock.observe(checkpoint.clock, server_clock),
            None => self.clock.now(server_clock),
        };
        for request in &batch.faction_requests {
            // A delayed request cannot replace a newer selection.
            if let Some(character) = request.confirmed_character()
                && self.character.is_none_or(|(_, sequence)| request.sequence > sequence)
            {
                self.character = Some((character, request.sequence));
            }
            if request.kind == FACTION_ON_RESPAWN && self.faction.is_none_or(|(_, _, sequence)| request.sequence > sequence) {
                self.faction = Some((request.faction, request.ability, request.sequence));
            }
        }
        let mut echoes = Vec::new();
        let mut confirmed = Vec::new();
        let mut confirm_ammo = false;
        if self.phase == Phase::Playing {
            echoes.extend(self.stations.targets.tick(build, ids, server_clock, self.snapshot_clock(build, server_clock)));
            echoes.extend(self.abilities.tick(build, &mut self.inventory, ids, server_clock, clock));
            // Records arrive on streams 3 and 4 and are retransmitted; echo each action once.
            for action in &batch.actions {
                if self.action.is_none_or(|newest| action.sequence > newest) {
                    echoes.extend(BasicAction { clock: clock as i64, ..*action }.message(build.events.agent_action, ids, build.codec));
                    self.action = Some(action.sequence);
                }
            }

            for action in &batch.navigation_actions {
                if newer(&mut self.navigation, action.echo.sequence) {
                    confirmed.push((build.events.navigation_action, action.echo.clone().at_clock(clock)));
                }
            }

            let mut weapons: Vec<_> = batch.weapon_actions.iter().collect();
            weapons.sort_by_key(|action| action.echo.sequence);
            for action in weapons {
                if self.weapon.is_none_or(|newest| action.echo.sequence > newest)
                    && let Some((before, bonus)) = self.inventory.weapon(action.item)
                    && let Some(confirm) = self.inventory.on_weapon(action)
                {
                    // This client already predicted its shots and reload transitions.
                    // Confirm the input and authoritative ammo without replaying its effects.
                    self.weapon = Some(action.echo.sequence);
                    confirm_ammo |= confirm;
                    let after = self.inventory.weapon(action.item).unwrap().0;
                    let rounds = before.clip - after.clip;
                    if rounds > 0 && action.reload_state == 0 {
                        let record_stats = self.stations.inside_classic();
                        echoes.extend(self.stations.targets.on_shot(build, action, rounds, bonus, record_stats,
                            ids, server_clock, self.snapshot_clock(build, server_clock)));
                    }
                }
            }

            for state in &batch.weapon_states {
                if self.inventory.owns(state.item, state.item_type) && newer(&mut self.weapon_state, state.echo.sequence) {
                    confirm_ammo = true;
                }
            }
            for request in &batch.equip_requests {
                if self.inventory.accepts(request) && newer(&mut self.equip, request.echo.sequence) {
                    echoes.extend(self.abilities.on_equip(build, request.item, ids, server_clock));
                    confirmed.push((build.events.inventory_equip, request.confirmation().at_clock(clock)));
                }
            }
            echoes.extend(self.abilities.on_throws(build, &mut self.inventory, &batch.throws, ids, server_clock, clock));
        }
        confirmed.sort_by_key(|(_, echo)| echo.sequence);
        echoes.extend(Self::confirm(build, ids, confirmed));
        if confirm_ammo {
            self.inventory.replenish_reserves();
            echoes.extend(self.inventory.snapshot(build, LOCAL_PLAYER, ids));
        }
        if self.phase == Phase::Playing && self.settings.loadout_change == LoadoutChange::Immediate {
            echoes.extend(self.apply_faction(build, ids, server_clock));
        }
        let Some(checkpoint) = checkpoint else {
            return Ok((!echoes.is_empty()).then_some(echoes));
        };
        if self.phase == Phase::Playing && self.position_correction.is_none()
            && let Some(position) = batch.world_position(build.codec, self.input, checkpoint, content::get().practice_zone.spawn.position)
        {
            echoes.extend(self.stations.position(build, ids, position));
        }
        let mut reply = input::ack(build, LOCAL_PLAYER, checkpoint, clock, self.position_correction.take(), ids);
        reply.extend(echoes);
        self.input = Some(checkpoint);
        Ok(Some(reply))
    }
}

impl Practice {
    /// Echoes accepted actions in sequence order. Hit targets and navigated objects may be new
    /// to the session table.
    fn confirm(build: &Build, ids: &mut IdTable, confirmed: Vec<(u16, Echo)>) -> Vec<u8> {
        let wanted: Vec<Id> = confirmed.iter().flat_map(|(_, echo)| echo.ids()).collect();
        let mut frames = events::announce(build, ids, &wanted);
        for (delimiter, echo) in confirmed {
            frames.extend(echo.message(delimiter, ids, build.codec));
        }
        frames
    }
}

/// Admin commands (game/admin.rs).
impl Practice {
    pub fn admin_state(&self) -> serde_json::Value {
        serde_json::json!({
            "phase": format!("{:?}", self.phase),
            "loadout": self.loadout.map(|loadout| match loadout {
                LoadoutId::Preset(id) => serde_json::Value::String(id.to_guid()),
                LoadoutId::Custom(index) => serde_json::json!({"custom": index}),
            }),
            "faction": self.applied.map(|applied| applied.faction),
            "ability": self.applied.map(|applied| applied.ability.to_guid()),
            "character": self.character().map(Id::to_guid),
            "firingRange": self.stations.targets.state(),
            "ammunition": self.inventory.ammunition().iter().map(|(item, ammo)|
                serde_json::json!({"item": item.to_guid(), "clip": ammo.clip, "reserve": ammo.reserve})).collect::<Vec<_>>(),
        })
    }

    fn playing(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.phase == Phase::Playing, "the player has not spawned yet");
        Ok(())
    }

    pub fn admin_health(&self, build: &Build, health: i32, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        Ok(events::health_snapshot(build, LOCAL_PLAYER, self.snapshot_clock(build, server_clock), health, ids))
    }

    pub fn admin_heal(&self, build: &Build, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.admin_health(build, max_health(build, self.applied.map(|applied| applied.faction)), ids, server_clock)
    }

    pub fn admin_refill(&mut self, build: &Build, ids: &IdTable) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        self.inventory.refill_magazines();
        self.inventory.replenish_reserves();
        let mut frames = self.inventory.snapshot(build, LOCAL_PLAYER, ids);
        frames.extend(self.inventory.replenish_gadget(build, LOCAL_PLAYER, ids));
        Ok(frames)
    }

    /// A new time left for the session, `played` after it began.
    pub fn admin_time_left(&self, build: &Build, time_left: Duration, played: Duration) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        Ok(match_info::game_mode_state(build, GameModeState::InGame, played + time_left, played))
    }
}

fn max_health(build: &Build, faction: Option<i32>) -> i32 {
    faction.and_then(|faction| build.faction_max_health.get(&faction).copied()).unwrap_or(INITIAL_HEALTH)
}

/// Advances `newest` when `sequence` is newer.
fn newer(newest: &mut Option<u32>, sequence: u32) -> bool {
    let advanced = newest.is_none_or(|newest| sequence > newest);
    if advanced {
        *newest = Some(sequence);
    }
    advanced
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::content::items;
    use crate::game::actions::BasicAction;
    use crate::wire::{FrameReader, Message, Reader, Writer};

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&match_info::practice_ids());
        ids
    }

    fn playing() -> Practice {
        Practice { phase: Phase::Playing, ..Practice::default() }
    }

    fn link_aegis_prediction(practice: &mut Practice, build: &Build, table: &mut IdTable) {
        let skill = practice.abilities.equipped.unwrap();
        let mut request = skills::ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
        request.source = skill.resources()[1];
        request.object = Id { low: skill.instance.low.wrapping_add(0x10000000), high: skill.instance.high };
        let frames = practice.on_skill_object(build, &request, table).unwrap().unwrap();
        assert_eq!(opcodes(&frames), [build.events.id_table, build.events.object_state]);
    }

    fn messages(frames: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        let mut result = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            result.push(Message::parse(&frame).unwrap());
        }
        result
    }

    /// The five classic range targets and the eleven challenge silhouettes.
    const TARGETS: usize = 16;

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        messages(frames).iter().map(|message| message.opcode).collect()
    }

    /// Body of the first frame.
    fn body(frames: &[u8]) -> Vec<u8> {
        messages(frames).swap_remove(0).body
    }

    #[test]
    fn owned_weapon_input_updates_ammunition_once_without_replaying_its_effects() {
        let body = Message::parse(&fixture!("season2-m4a1-shot-input")).unwrap().body;
        let batch = input::decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
        assert!(!batch.weapon_actions.is_empty());
        let mut table = ids();
        let mut practice = Practice::default();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let previous_ids = table.next_index();
        let reply = practice.on_input(season2(), &body, &mut table, 4000).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[33].as_slice(), &[14; TARGETS + 1]].concat()); // Initial health snapshots.
        assert_eq!(table.next_index(), previous_ids, "hit IDs are not needed for local ammo replication");
        let before = practice.clone();
        assert!(practice.on_input(season2(), &body, &mut table, 4100).unwrap().is_none());
        assert_eq!(practice, before);
    }

    #[test]
    fn a_granted_aegis_selection_and_return_to_the_rifle_are_confirmed_once() {
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let phantoms = content::get().faction(8).unwrap();
        practice.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let captured = Message::parse(&fixture!("season2-aegis-equip-input")).unwrap();
        let batch = input::decode(season2(), &captured.body, LOCAL_PLAYER, None).unwrap();
        let request = &batch.equip_requests[0];
        assert_eq!((request.item_type, request.slot, request.counter), (phantoms.ultimate, 4, 8));
        let reply = practice.on_input(season2(), &captured.body, &mut table, 100).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&season2().events.inventory_equip));
        assert!(practice.on_input(season2(), &captured.body, &mut table, 101).unwrap().is_none());
        let mut foreign = request.clone();
        foreign.item = Id::NULL;
        assert!(!practice.inventory.accepts(&foreign));
        let mut foreign = request.clone();
        foreign.item_type = items::MAG_BARRIER;
        assert!(!practice.inventory.accepts(&foreign));
        let mut foreign = request.clone();
        foreign.slot = 3;
        assert!(!practice.inventory.accepts(&foreign));
        let returned = Message::parse(&fixture!("season2-aegis-return-weapon-input")).unwrap();
        let reply = practice.on_input(season2(), &returned.body, &mut table, 5000).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&season2().events.inventory_equip));
        assert!(!opcodes(&reply).contains(&34), "there is no tracked skill to stop");
        assert!(practice.on_input(season2(), &returned.body, &mut table, 5001).unwrap().is_none());
        practice.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        assert!(!practice.inventory.accepts(request), "replaced skill instances cannot be selected");
    }

    #[test]
    fn aegis_return_to_weapon_stops_only_the_owned_active_instance_once() {
        let mut practice = Practice::default();
        let mut table = ids();
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let mut request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
        assert!(practice.on_skill_start(season2(), &request, &mut table, 0).is_none());
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        assert!(practice.on_skill_start(season2(), &request, &mut table, 0).is_none(), "Aegis was not granted");
        let phantoms = content::get().faction(8).unwrap();
        practice.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let reply = practice.on_skill_start(season2(), &request, &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply), [23, 37, 23, 37],
            "start the dome graph without creating a second object beside its local prediction");
        link_aegis_prediction(&mut practice, season2(), &mut table);
        let skill = practice.abilities.equipped.unwrap();
        assert!(practice.on_skill_start(season2(), &request, &mut table, 1).is_none());
        let selected = Message::parse(&fixture!("season2-aegis-equip-input")).unwrap();
        let reply = practice.on_input(season2(), &selected.body, &mut table, 100).unwrap().unwrap();
        assert!(!opcodes(&reply).contains(&34), "equipping Aegis does not cancel it");
        assert_eq!(practice.abilities.equipped.map(|skill| skill.instance), Some(skill.instance));
        let returned = Message::parse(&fixture!("season2-aegis-return-weapon-input")).unwrap();
        let reply = practice.on_input(season2(), &returned.body, &mut table, 5000).unwrap().unwrap();
        let frames = messages(&reply);
        let equip = frames.iter().position(|frame| frame.opcode == season2().events.inventory_equip).unwrap();
        assert!(frames[..equip].iter().any(|frame| frame.opcode == 398), "a weapon change removes the dome at once");
        let stop = messages(&skill.stop(LOCAL_PLAYER, &table, season2()));
        assert!(frames.windows(stop.len()).position(|window| window == stop).unwrap() < equip);
        assert!(practice.abilities.equipped.is_none());
        assert!(practice.on_input(season2(), &returned.body, &mut table, 5001).unwrap().is_none());
        let late = skills::ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
        let count = table.next_index();
        assert!(practice.on_skill_object(season2(), &late, &mut table).is_err(), "an ended use cannot create another object");
        assert_eq!(table.next_index(), count);
        assert!(practice.on_skill_start(season2(), &request, &mut table, 5002).is_none(), "finished instances cannot be replayed");
        assert_eq!(practice.abilities.ultra_refill.map(|refill| (refill.item, refill.at)), Some((skill.item, 6000)));
        assert_eq!(opcodes(&practice.on_input(season2(), &returned.body, &mut table, 6000).unwrap().unwrap()), [14]);
        request.instance.low += 1;
        request.instance.high = LOCAL_PLAYER.high;
        assert!(practice.on_skill_start(season2(), &request, &mut table, 10_001).is_none(), "client cannot reserve server IDs");
        request.instance.high = skill.instance.high;
        assert!(practice.on_skill_start(season2(), &request, &mut table, 10_001).is_some(), "a subsequent use gets its own instance");
        link_aegis_prediction(&mut practice, season2(), &mut table);
        let reply = practice.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply), [398, 34, 14]);
        assert!(practice.abilities.equipped.is_none());
    }

    #[test]
    fn both_builds_end_aegis_after_fifteen_seconds_and_refill_once_in_practice() {
        let frame = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        for (build, input) in [(season2(), fixture!("season2-aegis-equip-input")),
                               (season3(), fixture!("season3-locomotion-input"))] {
            let mut practice = Practice::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
            practice.inventory.grant_skills(build, LOCAL_PLAYER, items::MAG_BARRIER, content::get().faction(8).unwrap().ultimate, &mut table);
            practice.on_skill_start(build, &request, &mut table, 1000).unwrap();
            link_aegis_prediction(&mut practice, build, &mut table);
            let body = Message::parse(&input).unwrap().body;
            practice.on_input(build, &body, &mut table, 15_999).unwrap();
            assert!(practice.abilities.equipped.is_some());
            let reply = practice.on_input(build, &body, &mut table, 16_000).unwrap().unwrap();
            assert!(opcodes(&reply).contains(&build.events.skill_stop));
            assert!(!opcodes(&reply).contains(&build.events.object_removal), "the dome waits for the break effect");
            assert!(practice.abilities.equipped.is_none());
            let before = practice.clone();
            assert!(practice.on_input(build, &body, &mut table, 16_001).unwrap().is_none());
            assert_eq!(practice, before);
            assert!(practice.on_skill_start(build, &request, &mut table, 16_999).is_none());
            assert!(practice.on_input(build, &body, &mut table, 16_999).unwrap().is_none());
            let reply = practice.on_input(build, &body, &mut table, 17_000).unwrap().unwrap();
            assert_eq!(opcodes(&reply), [build.events.object_removal, build.events.health_snapshot],
                "without a weapon change the dome goes after the removal delay");
            assert!(practice.abilities.ultra_refill.is_none());
            assert!(practice.on_input(build, &body, &mut table, 17_001).unwrap().is_none());

        }
    }

    #[test]
    fn rapid_practice_reuse_cancels_rejected_predictions_and_accepts_ready_starts_without_an_input_tick() {
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        for build in [season2(), season3()] {
            let mut request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
            let mut practice = Practice::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
            practice.inventory.grant_skills(build, LOCAL_PLAYER, items::MAG_BARRIER, content::get().faction(8).unwrap().ultimate, &mut table);
            practice.on_skill_start(build, &request, &mut table, 0).unwrap();
            let active = practice.abilities.equipped;
            request.instance.low += 1;
            let stop = build.events.skill_stop;
            let reply = practice.on_skill_start(build, &request, &mut table, 100).unwrap();
            assert_eq!(opcodes(&reply), [build.events.id_table, stop]);
            assert_eq!(practice.abilities.equipped, active, "a rejected new prediction cannot replace the active graph");
            practice.abilities.finish_ultimate(build, &table, 1000, true);
            request.instance.low += 1;
            let reply = practice.on_skill_start(build, &request, &mut table, 1999).unwrap();
            assert_eq!(opcodes(&reply), [build.events.id_table, stop]);
            assert!(practice.abilities.equipped.is_none());
            assert!(practice.abilities.ultra_refill.is_some());
            request.instance.low += 1;
            let reply = practice.on_skill_start(build, &request, &mut table, 2000).unwrap();
            let expected = vec![build.events.id_table, build.events.health_snapshot, build.events.skill_start,
                build.events.id_table, build.events.skill_start];
            assert_eq!(opcodes(&reply), expected);
            assert_eq!(practice.abilities.equipped.unwrap().instance, request.instance);
            assert!(practice.abilities.ultra_refill.is_none());
            assert!(practice.on_skill_start(build, &request, &mut table, 2001).is_none(), "duplicate packets cannot restart a graph");
        }
    }

    #[test]
    fn season2_frag_is_handed_over_once_and_replenished_after_five_seconds() {
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let frame = Message::parse(&fixture!("season2-frag-throw-input")).unwrap();
        let reply = practice.on_input(season2(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&543));
        assert!(!opcodes(&reply).contains(&37));
        assert_eq!(practice.abilities.grenades.len(), 1);
        assert_eq!(practice.abilities.gadget_refill_at, Some(5100));
        let frag = practice.abilities.grenades[0];
        assert_eq!((frag.handover_at, frag.explode_at), (1001, 3594));
        let repeated = Message::parse(&fixture!("season2-frag-throw-retransmit-input")).unwrap();
        practice.on_input(season2(), &repeated.body, &mut table, 101).unwrap();
        assert_eq!(practice.abilities.grenades, [frag], "a retransmitted throw must not consume another grenade");
        assert_eq!(practice.abilities.gadget_refill_at, Some(5100));
        assert!(practice.on_input(season2(), &repeated.body, &mut table, 1000).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season2(), &repeated.body, &mut table, 1001).unwrap().unwrap()), [23, 37]);
        assert!(practice.abilities.grenades.is_empty());
        assert!(practice.on_input(season2(), &repeated.body, &mut table, 5099).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season2(), &repeated.body, &mut table, 5100).unwrap().unwrap()), [14]);
        assert!(practice.on_input(season2(), &repeated.body, &mut table, 5101).unwrap().is_none());
        let mut unarmed = playing();
        let reply = unarmed.on_input(season2(), &frame.body, &mut ids(), 100).unwrap().unwrap();
        assert!(!opcodes(&reply).contains(&543) && unarmed.abilities.grenades.is_empty());
    }

    #[test]
    fn season3_owned_frag_is_confirmed_once_and_replenished_after_the_practice_delay() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let reply = practice.on_input(season3(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[36].as_slice(), &[17; TARGETS], &[26, 547]].concat()); // Initial target health precedes the throw.
        let state = practice.clone();
        assert!(practice.on_input(season3(), &frame.body, &mut table, 101).unwrap().is_none());
        assert_eq!(practice, state, "retransmissions neither consume twice nor postpone resupply");
        let frag = practice.abilities.grenades[0];
        assert!(frag.handover_at < frag.explode_at && frag.explode_at < 5099);
        assert!(practice.on_input(season3(), &frame.body, &mut table, frag.handover_at - 1).unwrap().is_none());
        let handover = practice.on_input(season3(), &frame.body, &mut table, frag.handover_at).unwrap().unwrap();
        assert_eq!(opcodes(&handover), [26, 40]);
        assert!(practice.abilities.grenades.is_empty());
        assert!(practice.on_input(season3(), &frame.body, &mut table, frag.handover_at + 1).unwrap().is_none());
        assert!(practice.on_input(season3(), &frame.body, &mut table, frag.explode_at).unwrap().is_none());
        assert!(practice.on_input(season3(), &frame.body, &mut table, 5099).unwrap().is_none());
        let refill = practice.on_input(season3(), &frame.body, &mut table, 5100).unwrap().unwrap();
        assert_eq!(opcodes(&refill), [17]);
        assert_eq!(practice.abilities.gadget_refill_at, None);
        assert!(practice.on_input(season3(), &frame.body, &mut table, 5200).unwrap().is_none());

        let mut unarmed = playing();
        let mut table = ids();
        let reply = unarmed.on_input(season3(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36], "unowned objects are not announced or created");
        assert_eq!((unarmed.abilities.thrown, unarmed.abilities.gadget_refill_at), (None, None));
        assert!(unarmed.abilities.grenades.is_empty());
    }

    #[test]
    fn season3_frag_confirmation_accepts_fresh_object_ids_and_changing_throw_counters() {
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let captures = [fixture!("season3-frag-throw-counter-1"), fixture!("season3-frag-throw-counter-3")];
        for (index, capture) in captures.iter().enumerate() {
            let frame = Message::parse(capture).unwrap();
            let reply = practice.on_input(season3(), &frame.body, &mut table, 100 + index as u64).unwrap().unwrap();
            let expected = if index == 0 { [[36].as_slice(), &[17; TARGETS], &[26, 547]].concat() } else { vec![36, 26, 547] };
            assert_eq!(opcodes(&reply), expected, "target health is initialized only once");
            let before = practice.clone();
            assert!(practice.on_input(season3(), &frame.body, &mut table, 200 + index as u64).unwrap().is_none());
            assert_eq!(practice, before);
        }
        let frame = Message::parse(&captures[1]).unwrap();
        let refill = practice.on_input(season3(), &frame.body, &mut table, 5101).unwrap().unwrap();
        assert_eq!(opcodes(&refill), [26, 40, 26, 40, 17]);
        assert!(practice.abilities.grenades.is_empty());
        assert!(practice.on_input(season3(), &frame.body, &mut table, 5102).unwrap().is_none());
    }

    #[test]
    fn season2_barrier_uses_its_native_routes_and_practice_resupply() {
        let frame = Message::parse(&fixture!("season2-barrier-throw-input")).unwrap();
        let mut practice = playing();
        let mut table = ids();
        let ultimate = content::get().faction(1).unwrap().ultimate;
        practice.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, ultimate, &mut table);
        let first = practice.on_input(season2(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&first), [33, 23, 14, 23, 543]);
        let before = practice.clone();
        assert!(practice.on_input(season2(), &frame.body, &mut table, 100).unwrap().is_none());
        assert_eq!(practice, before);
        assert_eq!(opcodes(&practice.on_input(season2(), &frame.body, &mut table, 200).unwrap().unwrap()), [37, 24]);
        assert_eq!(opcodes(&practice.on_input(season2(), &frame.body, &mut table, 201).unwrap().unwrap()), [14, 36]);
        assert!(practice.on_input(season2(), &frame.body, &mut table, 324).unwrap().is_none());
        assert!(practice.on_input(season2(), &frame.body, &mut table, 325).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season2(), &frame.body, &mut table, 10_200).unwrap().unwrap()), [76]);
        assert!(practice.on_input(season2(), &frame.body, &mut table, 10_424).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season2(), &frame.body, &mut table, 10_425).unwrap().unwrap()), [14]);
        assert!(practice.abilities.deployment.is_none() && practice.abilities.deployment_refill.is_none());
    }

    #[test]
    fn barrier_uses_require_ownership_and_expire_before_one_cooldown_refill() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut practice = Practice { phase: Phase::Playing,
            ..Practice::default() };
        let mut table = ids();
        let phantoms = content::get().faction(1).unwrap();
        practice.inventory.grant_skills(season3(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let (item, _) = practice.inventory.ability().unwrap();
        let raw_id = |id| { let mut w = Writer::default(); w.raw_id(id); w.into_bytes() };
        let (old, new) = (raw_id(request.item), raw_id(item));
        assert_eq!(old.len(), new.len());
        let mut body = frame.body;
        let at = body.windows(old.len()).position(|bytes| bytes == old).unwrap();
        body[at..at + old.len()].copy_from_slice(&new);
        let mut unarmed = playing();
        assert_eq!(opcodes(&unarmed.on_input(season3(), &body, &mut ids(), 100).unwrap().unwrap()), [36]);
        assert!(unarmed.abilities.deployment.is_none());

        let reply = practice.on_input(season3(), &body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36, 26, 17, 26, 547]);
        let land = 100 + request.end.elapsed_ms as u64;
        let refill_at = land + 10_000 + ABILITY_REFILL_MS;
        assert_eq!(practice.abilities.deployment_refill, Some((item, refill_at)));
        let before = practice.clone();
        assert!(practice.on_input(season3(), &body, &mut table, 100).unwrap().is_none());
        assert_eq!(practice, before);
        assert_eq!(opcodes(&practice.on_input(season3(), &body, &mut table, land).unwrap().unwrap()), [40, 27]);
        assert_eq!(opcodes(&practice.on_input(season3(), &body, &mut table, land + 1).unwrap().unwrap()), [17, 39]);
        assert!(practice.on_input(season3(), &body, &mut table, 5099).unwrap().is_none());
        assert!(practice.on_input(season3(), &body, &mut table, 5100).unwrap().is_none());
        assert!(practice.on_input(season3(), &body, &mut table, 5101).unwrap().is_none());
        assert!(practice.on_input(season3(), &body, &mut table, land + 9999).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season3(), &body, &mut table, land + 10_000).unwrap().unwrap()), [79]);
        assert!(practice.abilities.deployment.is_none());
        assert!(practice.on_input(season3(), &body, &mut table, refill_at - 1).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season3(), &body, &mut table, refill_at).unwrap().unwrap()), [17]);
        assert!(practice.abilities.deployment_refill.is_none());
    }

    #[test]
    fn season2_refill_during_the_throw_animation_must_not_replace_the_wall() {
        let captures = messages(&fixture!("season2-barrier-refill-burst"));
        let mut practice = playing();
        let mut table = ids();
        let preset = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
        practice.inventory.grant(season2(), LOCAL_PLAYER, preset, &mut table).unwrap();
        let ultimate = content::get().faction(1).unwrap().ultimate;
        practice.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, ultimate, &mut table);
        let mut entity = None;
        let mut confirmations = 0;
        for (index, frame) in captures.iter().enumerate() {
            let batch = input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap();
            assert_eq!(batch.throws[0].counter, 9 + index as u8);
            let reply = practice.on_input(season2(), &frame.body, &mut table, 1000 + 245 * index as u64).unwrap().unwrap();
            let current = practice.abilities.deployment.unwrap().entity;
            assert_eq!(current, *entity.get_or_insert(current), "the same animation must not repeatedly replace the wall");
            let sent = opcodes(&reply);
            confirmations += sent.iter().filter(|&&op| op == season2().events.throw_confirmation).count();
            assert!(!sent.contains(&season2().events.remove_entity));
        }
        assert_eq!(confirmations, 1);
        let refill_at = practice.abilities.deployment_refill.unwrap().1;
        let last = &captures.last().unwrap().body;
        assert_eq!(opcodes(&practice.on_input(season2(), last, &mut table, refill_at - 225).unwrap().unwrap()), [76]);
        assert!(practice.on_input(season2(), last, &mut table, refill_at - 1).unwrap().is_none());
        assert_eq!(opcodes(&practice.on_input(season2(), last, &mut table, refill_at).unwrap().unwrap()), [14]);
        assert!(practice.abilities.deployment.is_none(), "late retries must not create another wall after refill");
    }

    #[test]
    fn invalid_fuses_do_not_consume_a_grenade() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut inventory = Inventory::default();
        let preset = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
        inventory.grant(season3(), LOCAL_PLAYER, preset, &mut ids()).unwrap();
        let before = inventory;
        for fuse in [-1, 3501, i64::MAX] {
            request.fuse_ms = fuse;
            assert!(inventory.consume_throw(&request).is_none());
            assert_eq!(inventory, before);
        }
        request.fuse_ms = 3500;
        assert!(inventory.consume_throw(&request).is_some());
    }

    #[test]
    fn captured_reload_updates_ammo_once_and_rejects_ungranted_weapon_actions() {
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        // The captures come from a bare M4A1 (30 rounds) as the first granted instance.
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout {
            primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() },
            ..preset.clone()
        };
        practice.inventory = Inventory::default();
        practice.inventory.grant(season2(), LOCAL_PLAYER, &bare, &mut table).unwrap();
        for captured in [fixture!("season2-m4a1-shot-input"), fixture!("season2-m4a1-reload-start-input"),
                         fixture!("season2-m4a1-reload-complete-input")] {
            let frame = Message::parse(&captured).unwrap();
            let reply = practice.on_input(season2(), &frame.body, &mut table, 200).unwrap().unwrap();
            assert!(opcodes(&reply).contains(&14), "accepted ammunition changes need a snapshot");
            assert!(!opcodes(&reply).contains(&541), "local weapon effects must not be replayed");
            let before = practice.clone();
            assert!(practice.on_input(season2(), &frame.body, &mut table, 201).unwrap().is_none());
            assert_eq!(practice, before);
        }
        let snapshot = Message::parse(&practice.inventory.snapshot(season2(), LOCAL_PLAYER, &table)).unwrap();
        let mut r = Reader::new(&snapshot.body);
        assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
        assert_eq!((r.byte().unwrap(), r.u64().unwrap()), (2, 0x400000));
        assert_eq!(r.uint().unwrap(), 2);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 30);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 15);
        assert_eq!(r.uint().unwrap(), 2);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 120, "Practice replenishes the reserve after reloading");
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 60);
        assert_eq!(r.uint().unwrap(), 0);
        r.finish().unwrap();
        // An old manual diagnostic instance is not owned by this fresh session.
        let foreign = Message::parse(&fixture!("season2-weapon-input-two-projectiles")).unwrap();
        let before_inventory = practice.inventory;
        let reply = practice.on_input(season2(), &foreign.body, &mut table, 202).unwrap().unwrap_or_default();
        assert!(!opcodes(&reply).contains(&541) && !opcodes(&reply).contains(&14));
        assert_eq!(practice.inventory, before_inventory);
    }

    #[test]
    fn ready_initializes_vitals_before_entering_the_world() {
        for build in all() {
            let mut practice = Practice::default();
            let reply = practice.on_player_ready(build, &ids(), 199).unwrap();
            let mut expected = vec![build.events.health_snapshot];
            expected.push(build.events.health_snapshot);
            let event = &messages(&reply)[1];
            let mut r = Reader::new(&event.body);
            assert_eq!(r.uint().unwrap(), 1, "local player table index");
            assert_eq!(r.byte().unwrap(), 2);
            assert_eq!(r.u64().unwrap(), 0x20);
            assert_eq!(r.int().unwrap(), build.practice.initial_stamina);
            r.finish().unwrap();
            if !build.practice.mutex_layers.is_empty() {
                expected.push(build.events.generic_command);
            }
            if !build.practice.navmesh_states.is_empty() {
                expected.push(build.events.navmesh_sync);
            }
            expected.extend([build.events.enter_world, build.events.game_mode_state]);
            assert_eq!(opcodes(&reply), expected);
            let expected = if build.codec == Codec::Season2 { vec![1, 2, 16, 0, 200, 1, 0] }
                else { vec![1, 2, 16, 142, 3, 200, 1, 0] };
            assert_eq!(body(&reply), expected);
            assert_eq!(practice.input, None);
            assert!(practice.on_player_ready(build, &ids(), 200).is_none());
        }
    }

    #[test]
    fn selection_starts_only_a_ready_practice_once() {
        for build in all() {
            let mut practice = Practice::default();
            let selected = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
            assert!(practice.on_loadout(build, selected.into(), &mut ids()).unwrap().is_none());
            assert_eq!(practice.loadout, None);
            practice.on_player_ready(build, &ids(), 199).unwrap();
            assert!(practice.on_loadout(build, Id { low: 42, high: 7 }.into(), &mut ids()).is_err());
            assert_eq!(practice.loadout, None, "unknown loadouts cannot start gameplay");
            let reply = practice.on_loadout(build, selected.into(), &mut ids()).unwrap().unwrap();
            let sent = opcodes(&reply);
            assert_eq!(sent[..2], [build.events.match_info, build.events.game_mode_state]);
            assert!(sent.contains(&build.events.exit_afterlife));
            assert!(sent.contains(&build.events.inventory_add));
            if !build.practice.range_targets.is_empty() {
                assert!(sent.contains(&build.events.object_state));
            }
            assert!(sent.contains(&build.events.skill_start));
            let start = messages(&reply).pop().unwrap();
            assert_eq!(start.opcode, build.events.skill_start);
            assert_eq!(practice.loadout, Some(selected.into()));
            assert!(practice.on_loadout(build, selected.into(), &mut ids()).unwrap().is_none());
            assert!(practice.on_loadout(build, Id { low: 43, high: 7 }.into(), &mut ids()).is_err());
        }
    }

    #[test]
    fn the_chosen_loadout_replaces_the_one_confirmed_when_the_menu_opened() {
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        // Live: the client confirmed Assault when the menu opened, then the player's MP5.
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        let reply = practice.on_loadout(season2(), smg.into(), &mut table).unwrap().unwrap();
        let sent = opcodes(&reply);
        assert_eq!(sent[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(sent.iter().filter(|&&opcode| opcode == 534).count(), 11);
        assert_eq!(practice.loadout, Some(smg.into()));
        assert!(practice.on_loadout(season2(), smg.into(), &mut table).unwrap().is_none());
    }

    #[test]
    fn a_loadout_changed_during_play_waits_for_the_respawn_when_configured() {
        let mut practice = Practice::new(Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() }, HashMap::new());
        let mut table = ids();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
        assert_eq!(practice.respawn_loadout, None, "only a running session can change its loadout");
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
        assert_eq!(practice.loadout, Some(assault.into()));
        let reply = practice.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply)[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(practice.loadout, Some(smg.into()));
        assert!(practice.on_respawn(season2(), &mut table, 0).unwrap().is_empty());
        // Changing back to the granted loadout leaves nothing to apply.
        practice.on_respawn_loadout(season2(), assault.into(), &mut table, 0).unwrap();
        practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap();
        assert!(practice.on_respawn(season2(), &mut table, 0).unwrap().is_empty());
    }

    #[test]
    fn a_loadout_changed_during_play_applies_at_once_by_default() {
        let mut practice = Practice::default();
        let mut table = ids();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        let reply = practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().unwrap();
        let sent = opcodes(&reply);
        assert_eq!(sent[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(sent.iter().filter(|&&opcode| opcode == 534).count(), 11);
        assert_eq!((practice.loadout, practice.respawn_loadout), (Some(smg.into()), None));
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
    }

    #[test]
    fn saved_custom_loadouts_are_granted_with_their_attachments_on_selection_and_respawn() {
        for build in all() {
            let mut practice = Practice::new(Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() }, HashMap::new());
            let mut table = ids();
            let mut saved = CustomLoadout::new(&build.custom_loadouts.default);
            let assault = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
            saved.loadout.primary.attachments.clone_from(&assault.primary.modifiers);
            practice.save_loadout(2, saved);
            practice.on_player_ready(build, &table, 0).unwrap();
            let first = practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            assert!(opcodes(&first).contains(&build.events.inventory_add));
            let before = practice.inventory;
            assert!(practice.on_respawn_loadout(build, LoadoutId::Custom(2), &mut table, 0).unwrap().is_none());
            assert_eq!(practice.inventory, before);
            let reply = practice.on_respawn(build, &mut table, 0).unwrap();
            assert!(opcodes(&reply).contains(&build.events.inventory_destroy));
            assert_eq!(practice.loadout, Some(LoadoutId::Custom(2)));
            assert_ne!(practice.inventory, before);
            let ammo = practice.inventory.ammunition();
            assert!(ammo.iter().any(|(_, ammo)| ammo.clip == 35), "the saved Quick Mag affects ammunition");
            // Editing the active slot changes its next grant even though the index is unchanged.
            practice.save_loadout(2, CustomLoadout::new(&build.custom_loadouts.default));
            assert!(practice.on_respawn_loadout(build, LoadoutId::Custom(2), &mut table, 0).unwrap().is_none());
            assert_eq!(practice.respawn_loadout, Some(LoadoutId::Custom(2)));
            practice.on_respawn(build, &mut table, 0).unwrap();
            assert!(practice.inventory.ammunition().iter().any(|(_, ammo)| ammo.clip == 30));
            let before = practice.clone();
            let mut invalid = CustomLoadout::new(&build.custom_loadouts.default);
            invalid.loadout.primary.item = Id::NULL;
            practice.save_loadout(3, invalid);
            assert!(practice.on_loadout(build, LoadoutId::Custom(3), &mut table).is_err());
            assert_eq!(practice.inventory, before.inventory);
            assert_eq!(practice.loadout, before.loadout);
        }
    }

    #[test]
    fn native_custom_uid_selection_grants_the_saved_famas_with_its_skin() {
        let build = season3();
        let mut practice = Practice::default();
        let mut table = ids();
        let mut saved = CustomLoadout::new(&build.custom_loadouts.default);
        saved.loadout.primary.item = Id::from_guid("F0F399BA62BCC8700002BDDE3A3F63E5").unwrap();
        saved.loadout.primary.attachments = [
            "1C727621623BA03B0002BB9FF0B01F63", // muzzle
            "6ACD23B05FCE7DD10003210DA8CCB4BE", // optic
            "2C75626666476A080004A777F2853A5E", // camo
        ].map(|id| Id::from_guid(id).unwrap()).to_vec();
        practice.save_loadout(1, saved.clone());
        practice.on_player_ready(build, &table, 0).unwrap();
        let preset = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(build, preset.into(), &mut table).unwrap().unwrap();
        let before = practice.inventory;
        let selection = super::super::loadout::selected(&fixture!("custom-loadout-select-raw"), build.custom_loadouts.count).unwrap();
        let Some(super::super::loadout::Selection::OnRespawn(selected)) = selection else { panic!("native custom choice") };
        let frames = practice.on_respawn_loadout(build, selected, &mut table, 0).unwrap().expect("saved custom loadout applies immediately");
        assert_eq!(practice.loadout, Some(LoadoutId::Custom(1)));
        assert_ne!(practice.inventory, before);
        assert!(opcodes(&frames).contains(&build.events.inventory_add));
        assert!(opcodes(&frames).contains(&build.events.inventory_destroy));
        assert_eq!(practice.loadout_contents, saved.inventory());
        assert!(practice.inventory.ammunition().iter().any(|(_, ammo)| ammo.clip == 36 && ammo.reserve == 144));
        for item in &saved.loadout.primary.attachments { assert!(table.index(*item).is_some()); }
    }

    #[test]
    fn saved_acr_with_six_attachments_can_replace_a_preset_and_respawn() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-acr.json")).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Practice::new(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.save_loadout(1, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
                let before = practice.inventory;
                let selection = super::super::loadout::selected(&fixture!("custom-loadout-select-raw"), build.custom_loadouts.count).unwrap();
                let Some(super::super::loadout::Selection::OnRespawn(selected)) = selection else { panic!("native custom choice") };
                let changed = practice.on_respawn_loadout(build, selected, &mut table, 200).unwrap();
                if change == LoadoutChange::Respawn {
                    assert!(changed.is_none());
                    assert_eq!(practice.inventory, before);
                } else {
                    assert!(changed.is_some());
                }
                practice.respawn(build, content::get().practice_zone.spawn, &mut table, 300).unwrap();
                assert_eq!(practice.loadout, Some(LoadoutId::Custom(1)));
                assert_eq!(practice.loadout_contents, saved.inventory());
                assert_ne!(practice.inventory, before);
                assert!(practice.inventory.ammunition().iter().any(|(_, ammo)| *ammo == content::Ammo { clip: 35, reserve: 140 }));
                for weapon in [&saved.loadout.primary, &saved.loadout.secondary] {
                    assert!(table.index(weapon.item).is_some());
                    for item in &weapon.attachments { assert!(table.index(*item).is_some()); }
                }
            }
        }
    }

    #[test]
    fn saved_famas_and_pistol_with_replaced_muzzle_can_be_selected_and_respawned() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-famas.json")).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Practice::new(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.save_loadout(0, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                let preset = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
                practice.on_loadout(build, preset.into(), &mut table).unwrap().unwrap();
                let selected = LoadoutId::Custom(0);
                let mut conflicting = saved.clone();
                conflicting.loadout.secondary.attachments.insert(0, Id::from_guid("6ACD23B05FB814AD00031ECF77EBB332").unwrap());
                practice.save_loadout(0, conflicting);
                let inventory = practice.inventory;
                assert!(practice.on_loadout(build, selected, &mut table).unwrap_err().to_string().contains("more than one attachment in socket 3"));
                assert_eq!(practice.inventory, inventory, "a conflicting grant cannot replace the active weapons");
                practice.save_loadout(0, saved.clone());
                let changed = practice.on_respawn_loadout(build, selected, &mut table, 100).unwrap();
                if change == LoadoutChange::Immediate {
                    assert!(opcodes(&changed.unwrap()).contains(&build.events.inventory_add));
                    assert_eq!(practice.loadout_contents, saved.inventory());
                } else {
                    assert!(changed.is_none());
                    assert_eq!(practice.loadout, Some(preset.into()));
                }
                practice.respawn(build, content::get().practice_zone.spawn, &mut table, 200).unwrap();
                assert_eq!(practice.loadout, Some(selected));
                assert_eq!(practice.loadout_contents, saved.inventory());
                for weapon in [&saved.loadout.primary, &saved.loadout.secondary] {
                    for item in &weapon.attachments { assert!(table.index(*item).is_some()); }
                }
            }
        }
    }

    #[test]
    fn custom_loadout_changes_and_respawns_remove_the_active_aegis_dome() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-acr.json")).unwrap();
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Practice::new(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.save_loadout(1, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
                practice.faction = Some((8, items::MAG_BARRIER, 1));
                practice.apply_faction(build, &mut table, 10);
                practice.on_skill_start(build, &request, &mut table, 100).unwrap();
                link_aegis_prediction(&mut practice, build, &mut table);
                let skill = practice.abilities.equipped.unwrap();
                let removal = messages(&skill.remove_object(&table, build));
                let changed = practice.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 200).unwrap();
                if change == LoadoutChange::Respawn {
                    assert!(changed.is_none());
                    assert_eq!(practice.abilities.equipped, Some(skill));
                } else {
                    let frames = messages(&changed.unwrap());
                    assert_eq!(frames[0], removal[0]);
                    assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.object_removal).count(), 1);
                    assert!(practice.abilities.equipped.is_none());
                }
                let spawn = content::get().practice_zone.spawn;
                let frames = practice.respawn(build, spawn, &mut table, 300).unwrap();
                let frames = messages(&frames);
                if change == LoadoutChange::Respawn {
                    assert_eq!(frames[0], removal[0]);
                    assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.object_removal).count(), 1);
                } else {
                    assert!(!frames.iter().any(|frame| frame.opcode == build.events.object_removal));
                }
                assert!(practice.abilities.equipped.is_none());
                assert!(practice.abilities.object_removal.is_none());
                assert_eq!(practice.loadout, Some(LoadoutId::Custom(1)));
                assert_eq!(practice.loadout_contents, saved.inventory());
                assert!(practice.inventory.ammunition().iter().any(|(_, ammo)| *ammo == content::Ammo { clip: 35, reserve: 140 }));
                let completed = ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, &table);
                assert_eq!(frames.last(), Some(&Message::parse(&completed).unwrap()));
            }
        }
    }

    #[test]
    fn a_rejected_loadout_reports_the_weapon_and_preserves_the_active_inventory() {
        let build = season3();
        let mut practice = Practice::default();
        let mut table = ids();
        practice.on_player_ready(build, &table, 0).unwrap();
        practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
        let mut invalid = CustomLoadout::new(&build.custom_loadouts.default);
        invalid.loadout.primary.item = Id::NULL;
        practice.save_loadout(1, invalid);
        let before = practice.clone();
        let count = table.next_index();
        let error = practice.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 200).unwrap_err();
        assert!(error.to_string().contains("no ammunition data for weapon 00000000000000000000000000000000"));
        assert_eq!(practice.inventory, before.inventory);
        assert_eq!(practice.abilities, before.abilities);
        assert_eq!(practice.loadout, before.loadout);
        assert_eq!(practice.respawn_loadout, Some(LoadoutId::Custom(1)), "a failed grant does not discard the pending selection");
        assert_eq!(table.next_index(), count);
    }

    #[test]
    fn admin_vitals_and_respawn_require_a_spawned_player() {
        for build in all() {
            let mut practice = Practice::default();
            let mut table = ids();
            for ready in [false, true] {
                if ready { practice.on_player_ready(build, &table, 0).unwrap(); }
                assert!(practice.admin_health(build, 0, &table, 100).is_err());
                assert!(practice.admin_heal(build, &table, 100).is_err());
                assert!(practice.admin_refill(build, &table).is_err());
                assert!(practice.respawn(build, content::get().practice_zone.spawn, &mut table, 100).is_err());
            }
        }
    }

    #[test]
    fn kill_heal_and_respawn_use_faction_health_and_fresh_ammunition() {
        for build in all() {
            let mut practice = Practice::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            let health = |frames: &[u8]| {
                let event = messages(frames).into_iter().find(|message| message.opcode == build.events.health_snapshot
                    && message.body.get(2) == Some(&0x10)).expect("health snapshot");
                let mut r = Reader::new(&event.body);
                r.uint().unwrap(); r.byte().unwrap(); assert_eq!(r.u64().unwrap(), 0x10);
                r.i64().unwrap();
                r.int().unwrap()
            };
            assert_eq!(health(&practice.admin_health(build, 0, &table, 100).unwrap()), 0);
            assert_eq!(health(&practice.admin_heal(build, &table, 200).unwrap()), INITIAL_HEALTH);
            practice.applied = Some(Applied { faction: 8, ability: items::MAG_BARRIER, character: None });
            let maximum = build.faction_max_health[&8];
            assert_eq!(health(&practice.admin_heal(build, &table, 300).unwrap()), maximum);
            let before = practice.inventory;
            let frames = practice.respawn(build, content::get().practice_zone.spawn, &mut table, 400).unwrap();
            assert_eq!(health(&frames), maximum);
            assert_ne!(practice.inventory, before, "respawn grants new instances even with the same loadout");
            assert_eq!(practice.inventory.ammunition().iter().map(|(_, ammo)| *ammo).collect::<Vec<_>>(),
                [content::Ammo { clip: 30, reserve: 120 }, content::Ammo { clip: 15, reserve: 60 }]);
            assert_eq!(messages(&frames).last().unwrap().opcode, build.events.exit_afterlife, "equipment and vitals precede spawn");
        }
    }

    #[test]
    fn respawns_correct_movement_once_at_the_next_fresh_valid_checkpoint() {
        for build in all() {
            let mut practice = Practice::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            let batch = |sequence: u8| match build.codec {
                Codec::Season2 => vec![0, 1, 0, sequence * 2, 0, 0, 0, 0],
                Codec::Season3 => vec![0, 1, 0, sequence * 2 + 1, 0, 0, 0],
            };
            practice.on_input(build, &batch(1), &mut table, 0).unwrap().unwrap();
            for (sequence, spawn) in [(2, content::get().practice_zone.spawn),
                                     (4, content::Spawn { position: [1.0, 2.0, 3.0], angle: 1.25 })] {
                practice.respawn(build, spawn, &mut table, 0).unwrap();
                let before = practice.clone();
                assert!(practice.on_input(build, &[0], &mut table, 0).is_err());
                assert_eq!(practice, before, "malformed input cannot discard the pending correction");
                assert!(practice.on_input(build, &batch(sequence - 1), &mut table, 0).unwrap().is_none());
                assert_eq!(practice.position_correction, Some(spawn), "retransmitted input cannot consume it");
                let reply = practice.on_input(build, &batch(sequence), &mut table, 0).unwrap().unwrap();
                assert_eq!(messages(&reply)[0], Message::parse(&input::ack(build, LOCAL_PLAYER,
                    Checkpoint { sequence: sequence.into(), clock: 0 }, 0, Some(spawn), &table)).unwrap());
                assert_eq!(practice.position_correction, None);
                let reply = practice.on_input(build, &batch(sequence + 1), &mut table, 0).unwrap().unwrap();
                assert_eq!(messages(&reply)[0], Message::parse(&input::ack(build, LOCAL_PLAYER,
                    Checkpoint { sequence: (sequence + 1).into(), clock: 0 }, 0, None, &table)).unwrap());
            }
        }
    }

    #[test]
    fn session_states_carry_their_configured_time_left() {
        let settings = Settings { session: Duration::from_secs(600), ..Settings::default() };
        let mut practice = Practice::new(settings, HashMap::new());
        let mut table = ids();
        let state = |frames: &[u8]| -> Vec<u8> {
            messages(frames).into_iter().find(|message| message.opcode == season2().events.game_mode_state).unwrap().body
        };
        let ready = practice.on_player_ready(season2(), &table, 0).unwrap();
        assert_eq!(state(&ready), Message::parse(&match_info::game_mode_state(season2(),
            GameModeState::FactionAndLoadoutSelection, Duration::ZERO, Duration::ZERO)).unwrap().body);
        let start = practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        assert_eq!(state(&start), Message::parse(&match_info::game_mode_state(season2(),
            GameModeState::InGame, settings.session, Duration::ZERO)).unwrap().body);
    }

    #[test]
    fn weapon_changes_are_confirmed_once_without_resetting_ammunition() {
        let mut practice = Practice::default();
        let mut ids = ids();
        practice.on_player_ready(season2(), &ids, 199).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(season2(), assault.into(), &mut ids).unwrap().unwrap();
        // Captured while an older server had added the M9 without equipping it, so the request
        // names slot 0. This server equips it in slot 2: acknowledged, but not confirmed.
        let stale = Message::parse(&fixture!("season2-equip-input-m9")).unwrap();
        let reply = practice.on_input(season2(), &stale.body, &mut ids, 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[33].as_slice(), &[14; TARGETS]].concat()); // Initial target health.
        // The diagnostic M4A1 clone was never granted by this server session: its input
        // is acknowledged, but must not create or equip an unsolicited item.
        let clone = Message::parse(&fixture!("season2-equip-input-m4a1-mods")).unwrap();
        let reply = practice.on_input(season2(), &clone.body, &mut ids, 202).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
    }

    #[test]
    fn season2_acknowledgements_share_the_input_epoch_and_handle_rebases() {
        let mut practice = Practice::default();
        // Frame 10, offset -12, trailing baseline 2000.
        let batch = [0, 1, 0, 20, 0, 23, 0, 160, 31];
        let reply = practice.on_input(season2(), &batch, &mut ids(), 2100).unwrap().unwrap();
        assert_eq!(body(&reply), [1, 20, 136, 31, 0, 0, 0]);
        assert_eq!(practice.input, Some(Checkpoint { sequence: 10, clock: 1988 }));
        let corrected = [0, 1, 0, 22, 0, 9, 0, 208, 15];
        practice.on_input(season2(), &corrected, &mut ids(), 2200).unwrap().unwrap();
        assert_eq!(practice.input, Some(Checkpoint { sequence: 11, clock: 995 }));
        assert_eq!(practice.on_input(season2(), &batch, &mut ids(), 0).unwrap(), None);
        assert_eq!(practice.input, Some(Checkpoint { sequence: 11, clock: 995 }));
    }

    #[test]
    fn basic_actions_are_echoed_once_across_both_input_streams() {
        let action = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 163, kind: 9 };
        let mut batch = Writer::default();
        batch.uint(0);
        batch.byte(1);
        batch.byte(64);
        batch.int(1);
        batch.uint(0);
        batch.int(199);
        batch.boolean(false);
        batch.byte(1);
        batch.uint(1);
        batch.raw_id(action.agent);
        batch.i64(action.clock);
        batch.uint(action.sequence);
        batch.int(action.kind);
        batch.byte(0);
        batch.i64(0);
        let batch = batch.into_bytes();
        let mut practice = playing();
        let reply = practice.on_input(season2(), &batch, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(practice.action, Some(163));
        assert!(practice.on_input(season2(), &batch, &mut ids(), 201).unwrap().is_none());
        for length in 0..batch.len() {
            let mut truncated = playing();
            assert!(truncated.on_input(season2(), &batch[..length], &mut ids(), 200).is_err());
            assert_eq!(truncated, playing());
        }
    }

    #[test]
    fn actions_are_not_echoed_before_the_session_starts() {
        let input = Message::parse(&fixture!("season2-landing-input")).unwrap();
        let mut practice = Practice::default();
        let reply = practice.on_input(season2(), &input.body, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
        assert_eq!(practice.action, None);
        let mut started = playing();
        let reply = started.on_input(season2(), &input.body, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(started.action, Some(163));
        assert_eq!(messages(&reply)[1].body.last(), Some(&18), "landing kind");
    }

    #[test]
    fn captured_faction_requests_keep_input_advancing_and_record_the_character() {
        // Checked with the unmodified native registry-17 decoder: its booleans share the
        // batch's byte sequence across all three requests and both items.
        let character = Id { low: 8488504800590224999, high: 842423798969915 };
        let mut practice = playing();
        let mut table = ids();
        for (index, frame) in [fixture!("season2-faction-input-0"), fixture!("season2-faction-input-1")].into_iter().enumerate() {
            let input = Message::parse(&frame).unwrap();
            let reply = practice.on_input(season2(), &input.body, &mut table, 0).unwrap().unwrap();
            // The first choice is applied: faction skills, then faction, character and outfit
            // actions. The repeated choice changes nothing.
            if index == 0 {
                assert_eq!(opcodes(&reply), [33, 23, 533, 533, 536, 536, 12, 23, 37, 14, 23, 12, 12, 23, 533, 536]);
            } else {
                assert_eq!(opcodes(&reply), [33]);
            }
            assert_eq!(practice.character(), Some(character));
            assert!(practice.on_input(season2(), &input.body, &mut ids(), 0).unwrap().is_none());
            for length in 0..input.body.len() {
                let mut truncated = Practice::default();
                assert!(truncated.on_input(season2(), &input.body[..length], &mut ids(), 0).is_err(), "length {length}");
                assert_eq!(truncated, Practice::default());
            }
        }
    }

    #[test]
    fn faction_choices_wait_for_the_respawn_when_the_host_says_so() {
        let input = Message::parse(&fixture!("season2-faction-input-0")).unwrap();
        let settings = Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() };
        let mut practice = Practice { phase: Phase::Playing, ..Practice::new(settings, HashMap::new()) };
        let mut table = ids();
        let reply = practice.on_input(season2(), &input.body, &mut table, 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
        let respawn = practice.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&respawn), [23, 533, 533, 536, 536, 12, 23, 37, 14, 23, 12, 12, 23, 533, 536]);
        assert!(practice.on_respawn(season2(), &mut table, 0).unwrap().is_empty(), "applied once");
        // The S3 action list has its own registry and inherited actor header.
        let mut practice = Practice { phase: Phase::Playing, faction: practice.faction, ..Practice::default() };
        assert!(!practice.apply_faction(season3(), &mut ids(), 0).is_empty());
    }

    #[test]
    fn faction_talents_restart_only_when_the_faction_changes() {
        let phantoms = content::get().faction(8).unwrap();
        let script = phantoms.talents[0].script.unwrap();
        for build in [season2(), season3()] {
            let mut practice = playing();
            let mut table = ids();
            practice.faction = Some((8, phantoms.abilities[0], 1));
            let frames = messages(&practice.apply_faction(build, &mut table, 0));
            let starts: Vec<_> = frames.iter().filter(|frame| frame.opcode == build.events.skill_start).collect();
            assert_eq!(starts.len(), 1, "{} starts the Phantoms talent", build.name);
            let health = frames.iter().find(|frame| frame.opcode == build.events.health_snapshot).unwrap();
            let expected = build.faction_max_health.get(&8).copied().unwrap_or(INITIAL_HEALTH);
            let mut r = Reader::new(&health.body);
            let (_actor, _flags, _mask, _clock) = (r.varint().unwrap(), r.byte().unwrap(), r.varint().unwrap(), r.i64().unwrap());
            assert_eq!(r.int().unwrap(), expected, "{} Phantoms health", build.name);
            assert_eq!(u32::from(starts[0].body[1]), table.index(script).unwrap(), "the talent script follows the actor");
            // Another ability of the same faction keeps the passive running.
            practice.faction = Some((8, phantoms.abilities[1], 2));
            let frames = opcodes(&practice.apply_faction(build, &mut table, 0));
            assert!(!frames.contains(&build.events.skill_start) && !frames.contains(&build.events.skill_stop));
            // A new faction stops the old talent before starting its own.
            practice.faction = Some((0, content::get().faction(0).unwrap().abilities[0], 3));
            let frames = opcodes(&practice.apply_faction(build, &mut table, 0));
            let stop = frames.iter().position(|&op| op == build.events.skill_stop).unwrap();
            let start = frames.iter().position(|&op| op == build.events.skill_start).unwrap();
            assert!(stop < start, "{}", build.name);
        }
    }

    #[test]
    fn a_delayed_faction_request_cannot_restore_an_older_character() {
        let first = Message::parse(&fixture!("season2-faction-input-0")).unwrap();
        let second = Message::parse(&fixture!("season2-faction-input-1")).unwrap();
        let original = Id { low: 8488504800590224999, high: 842423798969915 };
        let newer = Id { low: original.low + 1, ..original };
        let encode = |id| {
            let mut w = Writer::default();
            w.raw_id(id);
            w.into_bytes()
        };
        let (encoded_original, encoded_newer) = (encode(original), encode(newer));
        assert_eq!(encoded_original.len(), encoded_newer.len());
        let mut newer_body = second.body.clone();
        let mut replacements = 0;
        for offset in 0..=newer_body.len() - encoded_original.len() {
            if newer_body[offset..offset + encoded_original.len()] == encoded_original {
                newer_body[offset..offset + encoded_original.len()].copy_from_slice(&encoded_newer);
                replacements += 1;
            }
        }
        assert_eq!(replacements, 2, "confirmed and preferred character requests");
        let mut practice = Practice::default();
        practice.on_input(season2(), &first.body, &mut ids(), 0).unwrap();
        practice.on_input(season2(), &newer_body, &mut ids(), 0).unwrap();
        assert_eq!(practice.character(), Some(newer));
        let before = practice.clone();
        assert!(practice.on_input(season2(), &first.body, &mut ids(), 0).unwrap().is_none());
        assert_eq!(practice, before);
    }

    #[test]
    fn season3_rejected_input_cannot_delay_or_repeat_the_ready_health_update() {
        let mut practice = Practice::default();
        let reply = practice.on_input(season3(), &[200, 1, 1, 0, 21, 0, 2, 0], &mut ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36]);
        let ready = practice.on_player_ready(season3(), &ids(), 199).unwrap();
        assert_eq!(opcodes(&ready)[0], 17);
        let state = practice.clone();
        assert!(practice.on_input(season3(), &[], &mut ids(), 0).is_err());
        assert_eq!(practice, state);
        let reply = practice.on_input(season3(), &[200, 1, 1, 0, 23, 0, 4, 0], &mut ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36]);
        assert!(practice.on_player_ready(season3(), &ids(), 200).is_none());
        let ack = body(&reply);
        let mut r = Reader::new(&ack);
        assert_eq!((r.varint().unwrap(), r.int().unwrap()), (1, 11));
    }
}
