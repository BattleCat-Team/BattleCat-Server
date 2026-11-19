//! Player bots that fill a match's open slots. A bot is a match member without a connection: the
//! server writes its client input and plays it through the same gameplay, relay and damage paths
//! as a player's, so teams, scores, the kill feed and respawns treat it as a player.

mod brain;
mod record;

pub use brain::Objective;

use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Context;

use crate::build::Build;
use crate::content::{self, BotDifficulty};
use crate::eventlog::EventLog;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message};

use super::loadout::LoadoutId;
use super::navigation::Ledges;
use super::match_world::Plan;
use super::world::{World, WorldKind};
use super::{ClientEvent, Member, practice};

pub use brain::{Brain, CROUCHED_SCALE, Roam, Soldier};

/// Bot connection numbers stay clear of QUIC's connection IDs.
static NEXT_CONN: AtomicUsize = AtomicUsize::new(1 << 62);
/// Hits taken this recently turn a bot to its shooter (the original `OnBeingShot`).
const ATTACKED_MS: u64 = 1500;
/// Input batches arrive on runtime stream 4.
const INPUT_STREAM: u16 = 4;
/// Clients send their agent reports on this stream.
const AGENT_STREAM: u16 = 3;

/// An individual bot's skill tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difficulty {
    Weak,
    Medium,
    Strong,
}

/// The host's bot setting (`server.ini [Matches] Bots`): either one fixed difficulty for every bot
/// or `Random`, which mixes difficulties while capping each team at one `Strong` bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Fixed(Difficulty),
    Random,
}

impl From<Difficulty> for Preset {
    fn from(difficulty: Difficulty) -> Self {
        Self::Fixed(difficulty)
    }
}

impl Difficulty {
    pub(super) fn values(self) -> BotDifficulty {
        let difficulties = &content::get().bots.difficulties;
        match self {
            Self::Weak => difficulties.weak,
            Self::Medium => difficulties.medium,
            Self::Strong => difficulties.strong,
        }
    }
}

/// Whether bots can play this build. Their input is written in the S3 client format.
pub fn supported(build: &Build) -> bool {
    build.matchmaking.player_bots
}

/// The looks, heroes, names and strong-bot counts a match's bots already use, for per-team limits.
#[derive(Default)]
pub struct Roster {
    looks: [Vec<usize>; 2],
    heroes: [Vec<usize>; 2],
    names: Vec<usize>,
    strong: [usize; 2],
}

/// What a bot plays: its name index, look and loadout, and the ability it may not choose.
struct Pick {
    name: usize,
    look: &'static content::BotLook,
    loadout: Id,
    blocked_ability: Option<Id>,
}

impl Roster {
    /// Picks a bot's difficulty for `team`: fixed for explicit presets, or random with at most one `Strong` bot per team.
    pub fn difficulty(&mut self, preset: Preset, team: usize, seed: u64) -> Difficulty {
        match preset {
            Preset::Fixed(difficulty) => difficulty,
            Preset::Random => {
                let mut x = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                let mixed = x ^ (x >> 31);
                if self.strong[team] < 1 {
                    match mixed % 3 {
                        0 => Difficulty::Weak,
                        1 => Difficulty::Medium,
                        _ => {
                            self.strong[team] += 1;
                            Difficulty::Strong
                        }
                    }
                } else if mixed % 2 == 0 {
                    Difficulty::Weak
                } else {
                    Difficulty::Medium
                }
            }
        }
    }

    /// One of the six heroes when `heroes` and the team still lacks one, otherwise an ally.
    /// Every bot on both teams takes a unique BattleCat Bot name.
    fn pick(&mut self, team: usize, heroes: bool, brain: &mut Brain) -> anyhow::Result<Pick> {
        let bots = &content::get().bots;
        let allies = &bots.allies;
        let names: Vec<usize> = (0..allies.names.len()).filter(|name| !self.names.contains(name)).collect();
        anyhow::ensure!(!names.is_empty(), "the bot allies have no name left");
        let name = names[brain.pick(names.len())];
        let open: Vec<usize> = (0..bots.heroes.len()).filter(|hero| heroes && !self.heroes[team].contains(hero)).collect();
        if !open.is_empty() {
            let index = open[brain.pick(open.len())];
            self.heroes[team].push(index);
            self.names.push(name);
            let hero = &bots.heroes[index];
            return Ok(Pick { name, look: &hero.look, loadout: hero.loadout,
                blocked_ability: Some(hero.blocked_ability) });
        }
        let looks: Vec<usize> = (0..allies.profiles.len())
            .filter(|look| self.looks[team].iter().filter(|used| *used == look).count() < allies.max_per_team).collect();
        anyhow::ensure!(!looks.is_empty(), "the bot allies have no look left");
        let look = looks[brain.pick(looks.len())];
        self.looks[team].push(look);
        self.names.push(name);
        Ok(Pick { name, look: &allies.profiles[look], loadout: allies.loadouts[brain.pick(allies.loadouts.len())], blocked_ability: None })
    }
}

/// A bot in roster place `index` of `plan`'s match (team `index % 2`, slot `index / 2`, as the proxy
/// places players), ready and with its faction, character and loadout chosen. `heroes` gives a team
/// without players the original's hero bots.
pub fn member(build: &'static Build, plan: Plan, index: usize, preset: impl Into<Preset>, heroes: bool, roster: &mut Roster, log: EventLog)
    -> anyhow::Result<Member> {
    let bots = &content::get().bots;
    let team = index % 2;
    let spawn = plan.loading.spawns.get(&plan.mode.key).context("the mode's initial spawns are not reconstructed")?[team]
        .get(index / 2).copied().context("the bot's slot has no spawn")?;
    let plan = Plan { team: if team == 0 { super::team::Team::Alpha } else { super::team::Team::Bravo }, slot: index / 2, spawn, ..plan };
    let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_nanos() as u64);
    let seed = (conn as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ time;
    let difficulty = roster.difficulty(preset.into(), team, seed);
    let mut brain = Brain::new(difficulty, seed);
    let pick = roster.pick(team, heroes, &mut brain)?;
    let look = pick.look;
    let admission = Admission::bot(&build.app_build_id, crate::tickets::Player {
        profile: format!("{}{:04x}{:08x}", bots.profile_prefix, pick.name, conn & 0xffff_ffff),
        name: bots.name(pick.name).to_owned() });
    let world = World { kind: WorldKind::Match, map: plan.map.world };
    let data = crate::backend::PlayerData { outfits: [(look.character, look.outfit)].into(), ..Default::default() };
    let mut member = Member::new(build, world, IdTable::default(), admission, log, conn, practice::Settings::default(),
        data, Vec::new()).with_match(plan);
    member.bootstrap()?;
    let now = member.server_clock();
    member.on_player_ready(now).context("a new bot is ready")?;

    let abilities: Vec<Id> = content::get().faction(look.faction).context("bot faction")?.abilities.iter().copied()
        .filter(|&ability| Some(ability) != pick.blocked_ability).collect();
    let ability = abilities[brain.pick(abilities.len())];
    let gameplay = member.gameplay.as_mut().expect("a match member plays");
    gameplay.player.choose_kit(look.faction, ability, look.character);
    gameplay.on_loadout(build, LoadoutId::Preset(pick.loadout), &mut member.ids)?;
    member.brain = Some(Box::new(brain));
    Ok(member)
}

/// The map's ledges and roam goals spread over the walkable area reachable from its respawn points.
pub fn roam(build: &'static Build, plan: &Plan) -> Roam {
    let Some(navigation) = super::navigation::for_map(build, plan.map) else { return Roam::new(Vec::new(), Ledges::default()) };
    let collision = super::collision::for_map(build, plan.map);
    let ledges = navigation.ledges(|from, to| collision.is_none_or(|collision| collision.obstacle(from, to).is_none()));
    let sectors = if plan.rules.elimination_draws.is_some() { &plan.loading.spawns[&plan.mode.key][..] } else { plan.respawns };
    let seeds: Vec<[f32; 3]> = sectors.iter().flatten().map(|spawn| spawn.position).collect();
    Roam::new(navigation.spread(&seeds, brain::ROAM_SPACING, &ledges), ledges)
}

/// The roam goals of a match, built on a thread while bots finish their spawn and lineup.
pub struct LazyRoam {
    roam: Roam,
    pending: Option<std::sync::mpsc::Receiver<Roam>>,
}

impl LazyRoam {
    pub fn start(build: &'static Build, plan: Plan) -> Self {
        let (sender, pending) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = sender.send(roam(build, &plan)); });
        Self { roam: Roam::new(Vec::new(), Ledges::default()), pending: Some(pending) }
    }

    /// Bots can send input while the goals are still being built.
    pub fn get(&mut self) -> &mut Roam {
        if let Some(pending) = &self.pending && let Ok(roam) = pending.try_recv() {
            self.roam = roam;
            self.pending = None;
        }
        &mut self.roam
    }
}

/// What a bot sees this tick: every other soldier with its team, feet, facing, life and active shields.
pub struct Snapshot {
    pub conn: usize,
    pub team: Option<super::team::Team>,
    pub position: [f32; 3],
    pub heading: f32,
    pub alive: bool,
    pub crouched: bool,
    pub shield_part: Option<Id>,
    pub aegis: bool,
}

impl Member {
    /// Advances the bot's spawn steps and writes its input since the previous tick; None when it sends nothing.
    /// `in_sight` tells whether map collision and smoke leave a line of sight from a standing soldier's feet position to
    /// another's, whose body has the given share of a standing one's height.
    pub(super) fn bot_input(&mut self, others: &[Snapshot], barriers: &[super::skills::Deployment],
        in_sight: impl Fn([f32; 3], [f32; 3], f32) -> bool, roam: &mut Roam) -> Vec<ClientEvent> {
        let Some(mut brain) = self.brain.take() else { return Vec::new() };
        let events = self.think(&mut brain, others, barriers, in_sight, roam);
        self.brain = Some(brain);
        events
    }

    fn think(&mut self, brain: &mut Brain, others: &[Snapshot], barriers: &[super::skills::Deployment],
        in_sight: impl Fn([f32; 3], [f32; 3], f32) -> bool, roam: &mut Roam) -> Vec<ClientEvent> {
        let (build, now, team) = (self.build, self.server_clock(), self.team);
        let (Some(plan), Some(gameplay)) = (self.match_plan(), self.gameplay.as_mut()) else { return Vec::new() };
        // A bot's client would finish each placement and spawn as soon as the server asks.
        gameplay.on_teleport_finished();
        gameplay.on_spawn_completed();
        if gameplay.dead() { gameplay.respawn_requested = true; }
        let player = &gameplay.player;
        let correction = player.position_correction;
        let position = correction.map_or(player.position.position, |spawn| spawn.position);
        let enemies: Vec<Soldier> = others.iter().filter(|other| other.team.is_some() && other.team != team).map(|other| Soldier {
            conn: other.conn,
            entity: self.remotes.get(&other.conn).and_then(Option::as_ref).map(|remote| remote.entity),
            position: other.position,
            heading: other.heading,
            alive: other.alive,
            crouched: other.crouched,
            shield_part: other.shield_part,
            aegis: other.aegis,
            in_sight: other.alive && in_sight(position, other.position, brain::body_scale(other.crouched)),
        }).collect();
        let mut attackers: Vec<_> = player.attackers.iter().filter(|attacker| now <= attacker.at + ATTACKED_MS).collect();
        attackers.sort_by_key(|attacker| std::cmp::Reverse(attacker.at));
        let weapon = player.inventory.held_weapon().and_then(|held| Some(brain::Held { item: held.item, item_type: held.item_type,
            clip: held.ammo.clip, reserve: held.ammo.reserve, capacity: held.capacity, combat: build.combat.weapons.get(&held.item_type)? }));
        let me = brain::Me { conn: self.conn, team, now, alive: player.alive(), active: gameplay.spawned() && gameplay.match_started,
            incarnation: player.incarnation, spawn: correction.unwrap_or(player.position),
            origin: correction.map_or(player.origin, |spawn| spawn.position), weapon,
            attackers: attackers.iter().map(|attacker| attacker.conn).collect() };
        let allies: Vec<[f32; 3]> = others.iter().filter(|other| other.alive && other.team.is_some() && other.team == team && other.conn != self.conn)
            .map(|other| other.position).collect();
        let world = brain::World { enemies: &enemies, allies: &allies, barriers, collision: super::collision::for_map(build, plan.map),
            navigation: super::navigation::for_map(build, plan.map) };
        let records = brain.think(&me, &world, roam);
        let event = |stream_type, opcode, body: Vec<u8>| ClientEvent { stream_type, frame: crate::wire::message(opcode, &body),
            message: Message { opcode, control: false, body } };
        let mut events = Vec::new();
        if !records.is_empty() { events.push(event(INPUT_STREAM, build.events.input_batch, record::batch(build, &records))); }
        // Observers animate a reload only from the agent report that starts it.
        if let Some((clip, reserve)) = brain.take_reload_started() {
            events.push(event(AGENT_STREAM, build.events.health_snapshot, super::agent_state::reload_report(super::world::LOCAL_PLAYER, clip, reserve)));
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_preset_mixes_difficulties_with_at_most_one_strong_bot_per_team() {
        let mut saw_weak = false;
        let mut saw_medium = false;
        let mut saw_strong = false;
        let mut both_teams_got_strong = false;
        for match_seed in 0..50u64 {
            let mut roster = Roster::default();
            let mut strong_counts = [0usize; 2];
            for slot in 0..12u64 {
                let team = (slot % 2) as usize;
                let d = roster.difficulty(Preset::Random, team, match_seed * 100 + slot);
                match d {
                    Difficulty::Weak => saw_weak = true,
                    Difficulty::Medium => saw_medium = true,
                    Difficulty::Strong => {
                        saw_strong = true;
                        strong_counts[team] += 1;
                    }
                }
            }
            assert!(strong_counts[0] <= 1, "team 0 had {} strong bots", strong_counts[0]);
            assert!(strong_counts[1] <= 1, "team 1 had {} strong bots", strong_counts[1]);
            if strong_counts[0] == 1 && strong_counts[1] == 1 {
                both_teams_got_strong = true;
            }
        }
        assert!(saw_weak && saw_medium && saw_strong && both_teams_got_strong,
            "expected all difficulties and independent per-team strong cap");
    }
}
