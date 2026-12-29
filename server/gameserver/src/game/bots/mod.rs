//! Player bots that fill a match's open slots. A bot is a match member without a connection: the
//! server writes its client input and plays it through the same gameplay, relay and damage paths
//! as a player's, so teams, scores, the kill feed and respawns treat it as a player.

mod brain;
mod member;
pub(super) use brain::cover_crossing;
pub(super) use member::Scene;
#[cfg(test)]
pub(super) use member::held_weapon;
pub(super) mod record;

pub use brain::{Objective, Pickup, Post, Task};
pub use brain::{OBJECTIVE_LEASH, zone_holds};

use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Context;

use crate::build::Build;
use crate::content::{self, BotDifficulty};
use crate::eventlog::EventLog;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message};

use super::loadout::LoadoutId;
use super::collision::Collision;
use super::navigation::Ledges;
use super::match_world::Plan;
use super::world::{World, WorldKind};
use super::{ClientEvent, Member, practice};

pub use brain::{Brain, CROUCHED_SCALE, ControlMode, Drill, ForceUse, Roam, Soldier};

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
/// or `Random`, which mixes difficulties and balances the teams with them.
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

const TIERS: [Difficulty; 3] = [Difficulty::Weak, Difficulty::Medium, Difficulty::Strong];
/// The bots' skill ratings by tier, on the players' scale: 100 for each kill per death in simulated matches between bots,
/// which is also about what a player has who kills bots at that rate.
const TIER_RATINGS: [f32; 3] = [85., 100., 110.];
/// What a player without a known rating counts for: the matchmaker's rating of a newcomer.
const NEWCOMER_RATING: u32 = 150;

/// The most steps of difficulty between the average bots of the two teams.
const MAX_TIER_GAP: f32 = 1.;

/// Whether a team may have this mix of bots: several are never all weak or all strong.
fn varied(mix: [usize; 3]) -> bool {
    let bots = mix.iter().sum::<usize>();
    bots < 2 || (mix[0] < bots && mix[2] < bots)
}

/// The steps of difficulty between the average bots of two teams, none if a team has no bots.
fn tier_gap(mixes: [[usize; 3]; 2]) -> f32 {
    let [alpha, bravo] = mixes.map(|[weak, medium, strong]| (medium + 2 * strong) as f32 / (weak + medium + strong) as f32);
    let gap = (alpha - bravo).abs();
    if gap.is_nan() { 0. } else { gap }
}

/// The strengths that `bots` bots of each team need so that both teams are as strong as each other, given the total
/// rating of each team's players, as far as `varied` and `MAX_TIER_GAP` allow: a strong player still wants teammates
/// that hold their own. Among equally good answers, the one nearest to the usual mix.
fn balanced(players: [f32; 2], bots: [usize; 2]) -> [[usize; 3]; 2] {
    let mixes = |count: usize| {
        (0..=count).flat_map(move |weak| (0..=count - weak).map(move |strong| [weak, count - weak - strong, strong])).filter(|&mix| varied(mix)).map(move |mix| {
            let rating: f32 = mix.iter().zip(TIER_RATINGS).map(|(&bots, rating)| bots as f32 * rating).sum();
            let usual = [1., 3., 2.].map(|share: f32| share * count as f32 / 6.);
            (mix, rating, mix.iter().zip(usual).map(|(&bots, usual)| (bots as f32 - usual).abs()).sum::<f32>())
        })
    };
    let cost = |alpha: f32, bravo: f32, unusual: f32| (players[0] + alpha - players[1] - bravo).abs() + unusual;
    mixes(bots[0]).flat_map(|(alpha, first, odd)| mixes(bots[1]).map(move |(bravo, second, other)| ([alpha, bravo], cost(first, second, odd + other))))
        .filter(|&(mixes, _)| tier_gap(mixes) <= MAX_TIER_GAP)
        .min_by(|a, b| a.1.total_cmp(&b.1)).map(|(mixes, _)| mixes).unwrap_or_default()
}

/// Each team's total rating, players and bots.
#[cfg(test)]
pub fn strengths<'a>(members: impl Iterator<Item = &'a Member>) -> [f32; 2] {
    let mut strengths = [0.; 2];
    for member in members {
        let rating = member.match_plan().and_then(|plan| plan.rating).unwrap_or(NEWCOMER_RATING) as f32;
        strengths[member.team.expect("a team") as usize] += member.brain.as_ref().map_or(rating, |brain| TIER_RATINGS[brain.tier() as usize]);
    }
    strengths
}

/// Makes a random mix of bots offset the teams' difference in players and skill. Returns whether a bot changed.
pub fn balance<'a>(members: impl Iterator<Item = &'a mut Member>) -> bool {
    let mut players = [0.; 2];
    let mut brains: [Vec<&mut Brain>; 2] = Default::default();
    for member in members {
        let Some(team) = member.team.map(|team| team as usize) else { continue };
        let rating = member.match_plan().and_then(|plan| plan.rating).unwrap_or(NEWCOMER_RATING);
        match &mut member.brain {
            Some(brain) => brains[team].push(brain),
            None => players[team] += rating as f32,
        }
    }
    let wanted = balanced(players, [brains[0].len(), brains[1].len()]);
    let mut changed = false;
    for (brains, mut open) in brains.into_iter().zip(wanted) {
        // Bots whose tier is still wanted keep it.
        let moved: Vec<_> = brains.into_iter().filter(|brain| {
            let place = &mut open[brain.tier() as usize];
            let keeps = *place > 0;
            *place -= keeps as usize;
            !keeps
        }).collect();
        let free = open.into_iter().zip(TIERS).flat_map(|(count, tier)| std::iter::repeat_n(tier, count));
        for (brain, tier) in moved.into_iter().zip(free) {
            brain.set_tier(tier);
            changed = true;
        }
    }
    changed
}

/// Whether bots can play this build. Their input is written in the S3 client format.
pub fn supported(build: &Build) -> bool {
    build.matchmaking.player_bots
}

/// The looks, heroes, names, difficulty counts and sniper counts a match's bots already use, for per-team limits.
#[derive(Default)]
pub struct Roster {
    looks: [Vec<usize>; 2],
    heroes: [Vec<usize>; 2],
    names: Vec<usize>,
    strong: [usize; 2],
    medium: [usize; 2],
    weak: [usize; 2],
    snipers: [usize; 2],
}

/// What one bot takes of its match's roster, so a later bot keeps the team's limits.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    name: usize,
    look: Result<usize, usize>,
    sniper: bool,
}

/// What a bot plays: its name index, its hero (`Ok`) or ally (`Err`) index, and that look.
struct Pick {
    name: usize,
    index: Result<usize, usize>,
    look: &'static content::BotLook,
}

impl Roster {
    /// The roster of the bots that still play, for bots that join a running match.
    pub fn of<'a>(members: impl Iterator<Item = &'a Member>) -> Self {
        let mut roster = Self::default();
        for member in members {
            let Some((brain, team)) = member.brain.as_ref().zip(member.team) else { continue };
            let Some(place) = brain.place else { continue };
            let team = team as usize;
            match brain.tier() {
                Difficulty::Weak => roster.weak[team] += 1,
                Difficulty::Medium => roster.medium[team] += 1,
                Difficulty::Strong => roster.strong[team] += 1,
            }
            roster.names.push(place.name);
            match place.look { Ok(hero) => roster.heroes[team].push(hero), Err(look) => roster.looks[team].push(look) }
            roster.snipers[team] += place.sniper as usize;
        }
        roster
    }

    /// Picks a bot's difficulty for `team`: fixed for explicit presets, or a balanced random mix
    /// (up to 2 Strong, 3 Medium, 1 Weak per 6-slot team) drawn without replacement.
    pub fn difficulty(&mut self, preset: Preset, team: usize, seed: u64) -> Difficulty {
        match preset {
            Preset::Fixed(difficulty) => difficulty,
            Preset::Random => {
                let mut x = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                let mixed = (x ^ (x >> 31)) as usize;
                let rem_s = 2usize.saturating_sub(self.strong[team]);
                let rem_m = 3usize.saturating_sub(self.medium[team]);
                let rem_w = 1usize.saturating_sub(self.weak[team]);
                let total = rem_s + rem_m + rem_w;
                if total == 0 {
                    return if mixed.is_multiple_of(2) { Difficulty::Medium } else { Difficulty::Weak };
                }
                let pick = mixed % total;
                if pick < rem_s {
                    self.strong[team] += 1;
                    Difficulty::Strong
                } else if pick < rem_s + rem_m {
                    self.medium[team] += 1;
                    Difficulty::Medium
                } else {
                    self.weak[team] += 1;
                    Difficulty::Weak
                }
            }
        }
    }

    /// A distinct hero for an all-bot team, otherwise an ally look.
    /// Every bot on both teams takes a unique `[BOT] <name>` from `bots.json`.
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
            return Ok(Pick { name, index: Ok(index), look: &hero.look });
        }
        let looks: Vec<usize> = (0..allies.profiles.len())
            .filter(|look| self.looks[team].iter().filter(|used| *used == look).count() < allies.max_per_team).collect();
        anyhow::ensure!(!looks.is_empty(), "the bot allies have no look left");
        let look = looks[brain.pick(looks.len())];
        self.looks[team].push(look);
        self.names.push(name);
        Ok(Pick { name, index: Err(look), look: &allies.profiles[look] })
    }
}

/// A bot in roster place `index` of `plan`'s match (team `index % 2`, slot `index / 2`),
/// ready and with its faction, character and loadout chosen. `heroes` gives a team
/// without players the original's hero bots.
pub fn member(build: &'static Build, plan: Plan, index: usize, preset: impl Into<Preset>, heroes: bool, roster: &mut Roster, log: EventLog)
    -> anyhow::Result<Member> {
    let team = index % 2;
    let side = if team == 0 { super::team::Team::Alpha } else { super::team::Team::Bravo };
    // The first sector belongs to the side that attacks first, which is Bravo in Defuse.
    let sector = usize::from(side != super::match_world::first_attacker(plan.rules));
    let spawn = plan.loading.spawns.get(plan.mode.base()).context("the mode's initial spawns are not reconstructed")?[sector]
        .get(index / 2).copied().context("the bot's slot has no spawn")?;
    let plan = Plan { team: side, slot: index / 2, spawn, ..plan };
    recruit(build, Some(plan), side, spawn, preset, heroes, roster, log)
}

/// A bot of `side` that does a drill at `spawn` in the Practice Zone, ready and with its kit chosen.
pub fn practice_member(build: &'static Build, side: super::team::Team, spawn: content::Spawn, drill: Drill, roster: &mut Roster, log: EventLog) -> anyhow::Result<Member> {
    let mut member = recruit(build, None, side, spawn, Preset::Fixed(Difficulty::Medium), false, roster, log)?;
    member.brain.as_mut().expect("a bot").set_drill(drill);
    let gameplay = member.gameplay.as_mut().expect("a bot plays");
    gameplay.player.set_infinite_ammo(build, true, &member.ids); // A bot has no client: nothing to send.
    Ok(member)
}

/// A bot of a match with its `plan`, or of the Practice Zone.
#[allow(clippy::too_many_arguments)]
fn recruit(build: &'static Build, plan: Option<Plan>, side: super::team::Team, spawn: content::Spawn, preset: impl Into<Preset>, heroes: bool,
    roster: &mut Roster, log: EventLog) -> anyhow::Result<Member> {
    let bots = &content::get().bots;
    let team = side as usize;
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
    let world = match plan {
        Some(plan) => World { kind: WorldKind::Match, map: plan.map.world },
        None => World { kind: WorldKind::Practice, map: content::get().practice_zone.map },
    };
    let data = crate::backend::PlayerData { outfits: [(look.character, look.outfit)].into(), ..Default::default() };
    let mut member = Member::new(build, world, IdTable::default(), admission, log, conn, practice::Settings::default(),
        data, Vec::new());
    if let Some(plan) = plan { member = member.with_match(plan); }
    member.team = Some(side);
    member.bootstrap()?;
    let now = member.server_clock();
    member.on_player_ready(now).context("a new bot is ready")?;
    if plan.is_none() { member.gameplay.as_mut().expect("a bot plays").place_practice_bot(spawn); }

    let abilities: Vec<Id> = content::get().faction(look.faction).context("bot faction")?.abilities.iter().copied()
        .filter(|ability| build.ability_mechanics.contains(ability))
        // Hijack needs a player's device to work on; in Practice a bot shows its ability without one.
        .filter(|&ability| plan.is_some() || !matches!(content::get().ability(ability).and_then(|data| data.mechanic), Some(content::Mechanic::Hijack(_)))).collect();
    anyhow::ensure!(!abilities.is_empty(), "bot faction {} has no supported ability", look.faction);
    let ability = abilities[brain.pick(abilities.len())];
    let snipers = roster.snipers[team];
    let loadout = bot_loadout(build, bots, difficulty, plan.as_ref().map_or(0., map_span), team, roster, &mut brain);
    brain.place = Some(Place { name: pick.name, look: pick.index, sniper: roster.snipers[team] > snipers });
    let gameplay = member.gameplay.as_mut().expect("a match member plays");
    gameplay.player.choose_kit(look.faction, ability, look.character);
    gameplay.player.set_bot_loadout(loadout);
    gameplay.on_loadout(build, LoadoutId::Admin, &mut member.ids)?;
    member.brain = Some(Box::new(brain));
    Ok(member)
}

fn is_sniper(build: &Build, item: Id) -> bool {
    build.combat.weapons.get(&item).is_some_and(|w| w.bullets_per_round == 1 && w.rpm < 60.)
}

/// Horizontal diagonal span (metres) of a map's spawn points, used to scale sniper frequency by map size.
fn map_span(plan: &Plan) -> f32 {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    let mut count = 0usize;
    let spawns = plan.loading.spawns.values().flat_map(|teams| teams.iter().flatten())
        .chain(plan.respawns.iter().flatten());
    for sp in spawns {
        min_x = min_x.min(sp.position[0]);
        max_x = max_x.max(sp.position[0]);
        min_z = min_z.min(sp.position[2]);
        max_z = max_z.max(sp.position[2]);
        count += 1;
    }
    if count < 2 { return 180.; }
    (max_x - min_x).hypot(max_z - min_z)
}

fn bot_loadout(build: &Build, bots: &content::Bots, difficulty: Difficulty, span: f32, team: usize,
    roster: &mut Roster, brain: &mut Brain) -> content::Loadout {
    // Tiny CQB maps (e.g. Rockefeller Center ~104m): no snipers.
    // Small/medium/large maps: progressively lower sniper weight and cap at 1 sniper per team.
    let (sniper_weight, max_snipers) = if span < 115. {
        (0usize, 0usize)
    } else if span < 135. {
        (15, 1)
    } else if span < 250. {
        (35, 1)
    } else {
        (60, 1)
    };
    let allow_sniper = roster.snipers[team] < max_snipers && sniper_weight > 0;
    let mods_for = |weapon: &content::BotWeapon| match difficulty {
        Difficulty::Weak => weapon.weak.clone(),
        Difficulty::Medium => weapon.medium.clone(),
        Difficulty::Strong => weapon.strong.clone(),
    };
    let pick_primary = |pool: &[content::BotWeapon], brain: &mut Brain| -> (content::LoadoutWeapon, bool) {
        let weights: Vec<usize> = pool.iter().map(|w| {
            if is_sniper(build, w.item) {
                if allow_sniper { sniper_weight } else { 0 }
            } else {
                100
            }
        }).collect();
        let total: usize = weights.iter().sum();
        let weapon = if total > 0 {
            let mut roll = brain.pick(total);
            let mut chosen = &pool[0];
            for (w, &weight) in pool.iter().zip(&weights) {
                if roll < weight {
                    chosen = w;
                    break;
                }
                roll -= weight;
            }
            chosen
        } else {
            &pool[brain.pick(pool.len())]
        };
        (content::LoadoutWeapon { item_type: weapon.item, modifiers: mods_for(weapon) }, is_sniper(build, weapon.item))
    };
    let pick_weapon = |pool: &[content::BotWeapon], brain: &mut Brain| -> content::LoadoutWeapon {
        let weapon = &pool[brain.pick(pool.len())];
        content::LoadoutWeapon { item_type: weapon.item, modifiers: mods_for(weapon) }
    };
    let (primary, picked_sniper) = pick_primary(&bots.weapons.primaries, brain);
    if picked_sniper { roster.snipers[team] += 1; }
    let secondary = pick_weapon(&bots.weapons.secondaries, brain);
    let gadget = (!bots.weapons.gadgets.is_empty()).then(|| bots.weapons.gadgets[brain.pick(bots.weapons.gadgets.len())]);
    content::Loadout { id: Id::NULL, primary, secondary, gadget }
}

/// The map's ledges and roam goals spread over the walkable area reachable from its respawn points.
pub fn roam(build: &'static Build, plan: &Plan) -> Roam {
    let Some(navigation) = super::navigation::for_map(build, plan.map) else { return Roam::new(Vec::new(), Ledges::default()) };
    let collision = super::collision::for_map(build, plan.map, 0);
    let ledges = navigation.ledges(|from, to| collision.as_ref().is_none_or(|collision| collision.obstacle(from, to).is_none()));
    let sectors = if plan.rules.one_life() { &plan.loading.spawns[plan.mode.base()][..] } else { plan.respawns };
    let seeds: Vec<[f32; 3]> = sectors.iter().flatten().map(|spawn| spawn.position).collect();
    let open = super::collision::for_map(build, plan.map, super::collision::Openings { checkpoints: usize::MAX, spawns: usize::MAX });
    let solid = |from, to| open.as_ref().is_some_and(|open| open.obstacle(from, to).is_some());
    Roam::new(navigation.ground_spread(&seeds, brain::ROAM_SPACING, &ledges, &solid), ledges)
}

/// The roam goals of a match, built on a thread while bots finish their spawn and lineup.
pub struct LazyRoam {
    started: std::time::Instant,
    roam: Roam,
    pending: Option<std::sync::mpsc::Receiver<Roam>>,
}

impl LazyRoam {
    /// Without goals, for bots that stay where they are.
    pub fn idle() -> Self {
        Self { started: super::time::now(), roam: Roam::new(Vec::new(), Ledges::default()), pending: None }
    }

    pub fn start(build: &'static Build, plan: Plan) -> Self {
        let (sender, pending) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = sender.send(roam(build, &plan)); });
        Self { started: super::time::now(), roam: Roam::new(Vec::new(), Ledges::default()), pending: Some(pending) }
    }

    /// Milliseconds since the match's bots started: the clock their shared knowledge runs on.
    pub fn clock(&self) -> u64 {
        super::time::since(self.started).as_millis() as u64
    }

    /// Bots can send input while the goals are still being built.
    pub fn get(&mut self) -> &mut Roam {
        if let Some(pending) = &self.pending && let Ok(roam) = pending.try_recv() {
            self.roam = roam;
            self.pending = None;
        }
        &mut self.roam
    }

    /// Blocks until the roam goals and ledges are ready (used by the match simulator).
    pub fn wait(&mut self) {
        if let Some(pending) = self.pending.take() && let Ok(roam) = pending.recv() {
            self.roam = roam;
        }
    }
}

/// What a bot sees this tick: every other soldier with its team, feet, facing, life, health and active shields.
pub struct Snapshot {
    pub conn: usize,
    /// A person plays it, rather than a bot.
    pub player: bool,
    pub team: Option<super::team::Team>,
    pub position: [f32; 3],
    pub heading: f32,
    pub alive: bool,
    pub health_ratio: f32,
    pub crouched: bool,
    pub shield_part: Option<Id>,
    pub aegis: bool,
    /// Digital Ghillie Suit (active camo) is currently active on this soldier.
    pub cloaked: bool,
    /// Revealed by Intel Suit / Sonar Goggles pulse.
    pub revealed: bool,
}

/// An active deployed device in the match (for bot EMP / Lockout / Hijack awareness).
#[derive(Debug, Clone, Copy)]
pub struct DeviceSnapshot {
    pub owner_conn: usize,
    pub controller_conn: usize,
    pub team: Option<super::team::Team>,
    pub instance: Id,
    pub position: [f32; 3],
    /// Where rounds hit it, while it can be shot.
    pub aim: Option<[f32; 3]>,
    /// The soldier this device is actively pursuing (Legion drone, hunting Spiderbot).
    pub pursuing: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bots_make_up_for_the_players_of_the_other_team() {
        assert_eq!(balanced([0., 0.], [6, 6]), [[1, 3, 2]; 2], "teams of bots keep the usual mix");
        assert_eq!(balanced([350., 350.], [5, 5])[0], balanced([350., 350.], [5, 5])[1]);
        for (players, bots) in [([350., 0.], [5, 6]), ([200., 0.], [5, 6]), ([0., 900.], [6, 3]), ([500., 0.], [2, 2]), ([300., 0.], [1, 1])] {
            let mixes = balanced(players, bots);
            assert_eq!(mixes.map(|mix| mix.iter().sum::<usize>()), bots);
            assert!(mixes.into_iter().all(varied) && tier_gap(mixes) <= MAX_TIER_GAP, "{players:?}: {mixes:?}");
            let average = |mix: [usize; 3]| mix[2] as f32 - mix[0] as f32;
            assert!((average(mixes[0]) < average(mixes[1])) == (players[0] > players[1]), "the stronger players get the weaker bots: {mixes:?}");
        }
        let strength = |players: f32, mix: [usize; 3]| players + mix.iter().zip(TIER_RATINGS).map(|(&bots, rating)| bots as f32 * rating).sum::<f32>();
        for (players, bots) in [([300., 250.], [5, 5]), ([150., 0.], [5, 6]), ([400., 360.], [4, 4])] {
            let mixes = balanced(players, bots);
            assert!((strength(players[0], mixes[0]) - strength(players[1], mixes[1])).abs() <= 5., "{players:?}: {mixes:?}");
            assert_eq!(mixes.map(|mix| mix.iter().sum::<usize>()), bots);
        }
        assert_eq!(balanced([900., 100.], [0, 0]), [[0; 3]; 2], "full teams have no bots to change");
    }

    #[test]
    fn random_preset_mixes_difficulties_with_two_strong_three_medium_one_weak() {
        for match_seed in 0..50u64 {
            let mut roster = Roster::default();
            let mut counts = [[0usize; 3]; 2];
            for slot in 0..12u64 {
                let team = (slot % 2) as usize;
                let d = roster.difficulty(Preset::Random, team, match_seed * 100 + slot);
                counts[team][d as usize] += 1;
            }
            for team in 0..2 {
                assert_eq!(counts[team], [1, 3, 2], "team {team} expected [1 weak, 3 medium, 2 strong]");
            }
        }
    }

    #[test]
    fn every_bot_weapon_and_tier_attachment_set_is_valid_and_sensible() {
        use crate::game::{inventory::Inventory, world::LOCAL_PLAYER};
        let bots = &content::get().bots;
        let build = crate::build::season3();
        assert!(bots.weapons.primaries.len() >= 29, "expected all 29 released primary weapons");
        assert!(bots.weapons.secondaries.len() >= 6, "expected all 6 released secondary weapons");
        assert_eq!(bots.weapons.gadgets.len(), 6, "expected all 6 released gadgets");
        let secondary_fallback = &bots.weapons.secondaries[0];
        let primary_fallback = &bots.weapons.primaries[0];
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for tier in [Difficulty::Weak, Difficulty::Medium, Difficulty::Strong] {
            let mods_for = |w: &content::BotWeapon| match tier {
                Difficulty::Weak => w.weak.clone(),
                Difficulty::Medium => w.medium.clone(),
                Difficulty::Strong => w.strong.clone(),
            };
            for primary in &bots.weapons.primaries {
                let mods = mods_for(primary);
                assert!(build.combat.weapons.contains_key(&primary.item), "missing combat stats for {}", primary.name);
                let is_shotgun = build.combat.weapons[&primary.item].bullets_per_round > 1;
                if is_shotgun {
                    // Shotguns must never receive an optic attachment (socket 0 is Optic on all shotguns).
                    for &m in &mods {
                        let (socket, _) = content::get().socket(primary.item, m)
                            .unwrap_or_else(|| panic!("shotgun {} ({tier:?}) invalid mod {}", primary.name, m.to_guid()));
                        assert_ne!(socket, 0, "shotgun {} ({tier:?}) must not equip an optic ({})", primary.name, m.to_guid());
                    }
                }
                let loadout = content::Loadout {
                    id: Id::NULL,
                    primary: content::LoadoutWeapon { item_type: primary.item, modifiers: mods },
                    secondary: content::LoadoutWeapon { item_type: secondary_fallback.item, modifiers: mods_for(secondary_fallback) },
                    gadget: Some(bots.weapons.gadgets[0]),
                };
                let mut inv = Inventory::default();
                inv.grant(build, LOCAL_PLAYER, &loadout, &mut ids)
                    .unwrap_or_else(|e| panic!("primary {} ({tier:?}) failed grant: {e:#}", primary.name));
            }
            for secondary in &bots.weapons.secondaries {
                let mods = mods_for(secondary);
                assert!(build.combat.weapons.contains_key(&secondary.item), "missing combat stats for {}", secondary.name);
                let loadout = content::Loadout {
                    id: Id::NULL,
                    primary: content::LoadoutWeapon { item_type: primary_fallback.item, modifiers: mods_for(primary_fallback) },
                    secondary: content::LoadoutWeapon { item_type: secondary.item, modifiers: mods },
                    gadget: Some(bots.weapons.gadgets[0]),
                };
                let mut inv = Inventory::default();
                inv.grant(build, LOCAL_PLAYER, &loadout, &mut ids)
                    .unwrap_or_else(|e| panic!("secondary {} ({tier:?}) failed grant: {e:#}", secondary.name));
            }
        }
    }

    #[test]
    fn bot_loadouts_ban_snipers_on_tiny_maps_and_cap_them_per_team_on_larger_maps() {
        use super::super::match_world::Placement;
        let build = crate::build::season3();
        let bots = &content::get().bots;
        let match_id = "11111111-1111-4111-8111-111111111111";
        let signed = Id::from_guid(&match_id.replace('-', "")).unwrap();
        let admit = |map: &str, mode: &str| Plan::admit(build, signed, Placement { party: false, searched: true, rating: None,
            id: match_id.to_owned(), map: map.to_owned(), mode: mode.to_owned(), playlist: None,
            capacity: 12, roster_size: 12, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let rock_plan = admit("rockefeller-center", "tdm");
        for seed in 0..40u64 {
            let mut roster = Roster::default();
            for slot in 0..12u64 {
                let mut brain = Brain::new(Difficulty::Medium, seed * 100 + slot);
                let loadout = bot_loadout(build, bots, Difficulty::Medium, map_span(&rock_plan), (slot % 2) as usize, &mut roster, &mut brain);
                assert!(!is_sniper(build, loadout.primary.item_type), "Rockefeller Center should not assign sniper primaries");
            }
        }
        let zoo_plan = admit("national-zoo", "escort");
        let mut saw_sniper = false;
        for seed in 0..40u64 {
            let mut roster = Roster::default();
            let mut counts = [0usize; 2];
            for slot in 0..12u64 {
                let team = (slot % 2) as usize;
                let mut brain = Brain::new(Difficulty::Medium, seed * 100 + slot);
                let loadout = bot_loadout(build, bots, Difficulty::Medium, map_span(&zoo_plan), team, &mut roster, &mut brain);
                if is_sniper(build, loadout.primary.item_type) {
                    counts[team] += 1;
                    saw_sniper = true;
                }
            }
            assert!(counts[0] <= 1 && counts[1] <= 1, "at most 1 sniper per team, got {counts:?}");
        }
        assert!(saw_sniper, "large maps should still occasionally assign snipers");
    }
}
