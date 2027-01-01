//! Bomb! (`scr_pvp_gm_017`, `GameMode_017`): one side carries a detonator to either of two terminals and plants it by
//! holding an interaction; the other side defuses the armed terminal the same way before its fuse ends.
//!
//! Teams have one life per round and swap roles every round, or once (Defuse, `scr_pvp_gm_020`). The attackers win when the terminal explodes, or when
//! every defender is down; the defenders win when the round's time runs out before a plant, when they defuse, or when
//! every attacker is down before a plant. Attackers lost after the plant do not end the round.

use std::time::{Duration, Instant};

use crate::build::{BombRules, BombSites, Build};
use crate::wire::{Id, IdTable, Reader, Writer};
use super::team::Team;
use super::world::LOCAL_PLAYER;

/// The detonator's collection radius is authored (`GameModeDynamicPropManager` pin 110, 0.6 m) from the soldier's
/// volume; from the feet's centre that is a capsule radius more.
const CAPSULE_RADIUS: f32 = 0.4;
const PICKUP_HEIGHT: f32 = 2.;
/// How far a soldier may stand from a terminal's axis while holding its interaction (server policy; the client applies
/// its own prompt range first).
pub const REACH: f32 = 3.;
const REACH_HEIGHT: f32 = 2.5;
/// Session-scoped IDs of the detonators (a new prop each time it lies down), the terminals and their site records.
const FIRST_DETONATOR: u64 = 0xC_0000_0000;
const FIRST_TERMINAL: u64 = 0xC_1000_0000;
const FIRST_SITE: u64 = 0xC_2000_0000;
const FIRST_PICKUP: u64 = 0xC_3000_0000;
/// Object state section of bomb sites (`D1A40E0`: container bit 29).
const BOMB_SITES: u32 = 1 << 29;
/// The interactions of `gm017_hold_interaction_setting.propinteraction`, by component index.
const PLANT: u8 = 0;
const DEFUSE: u8 = 1;
/// The `player_drone_flamethrower_proxy` NPC, an agent without a model, hitbox or name. The client starts scripts
/// on agents only (`C925320`), so one stands at the terminal to play the explosion.
const BLAST_NPC: Id = Id { low: 0x4EF8_D987_5EE3_B9CD, high: 0x0003_558C_6319_78D8 };
/// Entity handles of those agents (32 bits, clear of [`super::escort::PAYLOAD`] and the dynamic NPC handles).
const FIRST_BLAST: u64 = 0x7E00_0000;
/// `scr_pvp_gm_017_SpawnTerminalVFX`, the explosion at the armed terminal.
const EXPLOSION_SCRIPT: Id = Id { low: 0x7720_D958_64B5_8F23, high: 0x0003_04B0_859C_453F };

/// `PvPBombSiteState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteState {
    Inactive = 0,
    Active = 1,
    Armed = 2,
    Disarmed = 3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// Before the round starts and after it ends.
    Idle,
    /// The attackers have the detonator, or it lies at a place.
    Live(Detonator),
    /// `planter` armed `site`.
    Planted { site: usize, planter: usize },
    Defused { site: usize },
    Exploded { site: usize },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Detonator {
    Lying([f32; 3]),
    Carried(usize),
}

/// A soldier holding a terminal's interaction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hold {
    pub conn: usize,
    pub site: usize,
    since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Collected { conn: usize },
    Dropped { conn: usize, at: [f32; 3] },
    HoldStarted { conn: usize, site: usize },
    HoldAbandoned { conn: usize, site: usize },
    Planted { conn: usize, site: usize },
    Defused { conn: usize, site: usize },
}

/// How a round ended: the value of `RoundEndConditionMet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundEnd {
    TimeExpired = 0,
    Exploded = 1,
    Defused = 2,
    AttackersDown = 3,
    DefendersDown = 4,
    DefendersDownAfterPlant = 5,
}

/// Defuse: an Ultra pickup and the soldier holding its interaction.
#[derive(Debug, Clone, Copy, PartialEq)]
struct UltraPickup {
    prop: Id,
    position: [f32; 3],
    holder: Option<(usize, Instant)>,
}

/// A living soldier: connection, team and feet.
pub type Soldier = (usize, Team, [f32; 3]);

pub struct Bomb {
    rules: &'static BombRules,
    data: &'static BombSites,
    attacker: Team,
    stage: Stage,
    hold: Option<Hold>,
    detonators: u64,
    /// Where the carrier last stood on ground others can reach.
    carrier_ground: Option<[f32; 3]>,
    /// How this round ended, once it has.
    ended: Option<RoundEnd>,
    ultra_pickups: Vec<UltraPickup>,
    laid_pickups: u64,
}

impl Bomb {
    pub fn new(data: &'static BombSites, rules: &'static BombRules, attacker: Team) -> Self {
        Self { rules, data, attacker, stage: Stage::Idle, hold: None, detonators: 0, carrier_ground: None, ended: None,
            ultra_pickups: Vec::new(), laid_pickups: 0 }
    }

    /// Lays the Ultra pickups of round `round` (from 0): each in another sector, at a place that `random` picks below
    /// its argument (`scr_pvp_pick_up_manager`).
    pub fn lay_pickups(&mut self, round: usize, mut random: impl FnMut(usize) -> usize) {
        self.ultra_pickups.clear();
        let Some(rules) = &self.rules.ultra_pickups else { return };
        let mut sectors: Vec<_> = self.data.ultra_sectors.iter().filter(|places| !places.is_empty()).collect();
        for _ in 0..rules.per_round.get(round).copied().unwrap_or(0) {
            if sectors.is_empty() { break; }
            let places = sectors.swap_remove(random(sectors.len()));
            self.laid_pickups += 1;
            self.ultra_pickups.push(UltraPickup { prop: Id { low: FIRST_PICKUP | self.laid_pickups, ..LOCAL_PLAYER },
                position: places[random(places.len())], holder: None });
        }
    }

    /// Takes the remaining pickups away; returns their props.
    pub fn clear_pickups(&mut self) -> Vec<Id> {
        self.ultra_pickups.drain(..).map(|pickup| pickup.prop).collect()
    }

    /// `soldier` starts or stops holding the pickup `prop`; false when it is none.
    pub fn work_pickup(&mut self, now: Instant, (conn, _, feet): Soldier, prop: Id, working: bool) -> bool {
        let Some(pickup) = self.ultra_pickups.iter_mut().find(|pickup| pickup.prop == prop) else { return false };
        if working {
            if pickup.holder.is_none() && at_pickup(feet, pickup.position) { pickup.holder = Some((conn, now)); }
        } else if pickup.holder.is_some_and(|(holder, _)| holder == conn) {
            pickup.holder = None;
        }
        true
    }

    /// The pickups collected this tick, with their collectors.
    pub fn take_pickups(&mut self, now: Instant, soldiers: &[Soldier]) -> Vec<(Id, usize)> {
        let Some(rules) = &self.rules.ultra_pickups else { return Vec::new() };
        let mut taken = Vec::new();
        self.ultra_pickups.retain_mut(|pickup| {
            let Some((conn, since)) = pickup.holder else { return true };
            if !soldiers.iter().any(|&(other, _, feet)| other == conn && at_pickup(feet, pickup.position)) {
                pickup.holder = None;
                return true;
            }
            if now.saturating_duration_since(since) < Duration::from_millis(rules.hold_ms) { return true; }
            taken.push((pickup.prop, conn));
            false
        });
        taken
    }

    /// The lying pickups, their interactions open to both teams.
    pub fn show_pickups(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let Some(rules) = self.rules.ultra_pickups.as_ref().filter(|_| !self.ultra_pickups.is_empty()) else { return Vec::new() };
        let props: Vec<Id> = self.ultra_pickups.iter().map(|pickup| pickup.prop).collect();
        let mut frames = super::events::announce(build, ids, &props);
        let spawns: Vec<_> = self.ultra_pickups.iter().map(|pickup| (pickup.prop, pickup.position)).collect();
        frames.extend(super::trophy::spawn_props(build, &rules.prop, &spawns, ids));
        frames.extend(super::trophy::dynamic_props(build, &props, true, 0, ids));
        let mut w = Writer::with_ids(ids);
        super::zone_control::write_components(&mut w, &props.iter().map(|&prop| (prop, 0, true)).collect::<Vec<_>>());
        frames.extend(w.into_message(build.events.object_state));
        frames
    }

    pub fn hide_pickups(build: &Build, props: &[Id], ids: &IdTable) -> Vec<u8> {
        let props: Vec<Id> = props.iter().copied().filter(|&prop| ids.index(prop).is_some()).collect();
        if props.is_empty() { return Vec::new(); }
        let mut frames = super::trophy::remove_props(build, &props, ids);
        frames.extend(super::trophy::dynamic_props(build, &props, false, 0, ids));
        frames
    }

    pub fn rules(&self) -> &'static BombRules { self.rules }

    pub fn attacker(&self) -> Team { self.attacker }

    pub fn fuse(&self) -> Duration { Duration::from_millis(self.rules.fuse_ms) }

    /// Prepares the next round, in which `attacker` attacks.
    pub fn start_round(&mut self, attacker: Team) {
        self.attacker = attacker;
        self.stage = Stage::Idle;
        self.hold = None;
        self.carrier_ground = None;
        self.ended = None;
    }

    /// Play starts: the detonator lies at its authored place and both sites are active.
    pub fn open(&mut self) {
        self.lay(self.data.detonator);
    }

    fn lay(&mut self, at: [f32; 3]) {
        self.detonators += 1;
        self.carrier_ground = None;
        self.stage = Stage::Live(Detonator::Lying(at));
    }

    pub fn carrier(&self) -> Option<usize> {
        match self.stage { Stage::Live(Detonator::Carried(conn)) => Some(conn), _ => None }
    }

    /// Where the detonator lies.
    pub fn lying(&self) -> Option<[f32; 3]> {
        match self.stage { Stage::Live(Detonator::Lying(at)) => Some(at), _ => None }
    }

    pub fn armed(&self) -> Option<usize> {
        match self.stage { Stage::Planted { site, .. } => Some(site), _ => None }
    }

    /// The terminal that players without living teammates may watch: the planted one, until the next round.
    pub fn watchable(&self) -> Option<Id> {
        match self.stage {
            Stage::Planted { site, .. } | Stage::Defused { site } | Stage::Exploded { site } => Some(Self::terminal_prop(site)),
            Stage::Idle | Stage::Live(_) => None,
        }
    }

    pub fn hold(&self) -> Option<Hold> { self.hold }

    /// The terminals' solid bodies (`pr_gm_017_002.mphys`: 0.96 m square, 2.34 m high), which the map's collision lacks.
    pub fn bodies(&self) -> [crate::build::SpawnZone; 2] {
        const HALF: f32 = 0.48;
        [0, 1].map(|site| {
            let terminal = &self.data.terminals[site];
            let ([x, y, z], (sin, cos)) = (terminal.position, terminal.angle.sin_cos());
            let polygon = [(-HALF, -HALF), (HALF, -HALF), (HALF, HALF), (-HALF, HALF)]
                .map(|(side, along)| [x + cos * side + sin * along, z - sin * side + cos * along]).to_vec();
            crate::build::SpawnZone { floor: y, height: 2.34, polygon }
        })
    }

    /// Both spawns stay closed until play starts; the props' own team roles play no part.
    pub fn gates(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let gates: Vec<_> = self.data.gates.iter().map(|&gate| (gate, "None")).collect();
        super::object_state::spawn_barriers(build, &gates, self.stage == Stage::Idle, ids)
    }

    /// Where the detonator lies when play starts.
    pub fn detonator_home(&self) -> [f32; 3] { self.data.detonator }
    pub fn terminal(&self, site: usize) -> [f32; 3] { self.data.terminals[site].position }

    #[cfg(test)]
    pub fn planter(&self) -> Option<usize> {
        match self.stage { Stage::Planted { planter, .. } => Some(planter), _ => None }
    }

    /// Who wins when the running time ends: the attackers once the fuse burns.
    pub fn expiry_winner(&self) -> Team {
        if self.armed().is_some() { self.attacker } else { self.attacker.opponent() }
    }

    /// The winner of a round whose teams have these many soldiers left (Alpha, Bravo); none while it goes on.
    pub fn knockout(&self, standing: [usize; 2]) -> Option<(Team, RoundEnd)> {
        let (attackers, defenders) = (standing[self.attacker as usize], standing[self.attacker.opponent() as usize]);
        match (self.armed().is_some(), attackers, defenders) {
            (true, _, 0) => Some((self.attacker, RoundEnd::DefendersDownAfterPlant)),
            (true, _, _) => None,
            // Attackers who fall together with the last defender have not planted.
            (false, 0, _) => Some((self.attacker.opponent(), RoundEnd::AttackersDown)),
            (false, _, 0) => Some((self.attacker, RoundEnd::DefendersDown)),
            _ => None,
        }
    }

    /// The round is over: play stops, and an armed terminal whose fuse ran out explodes. `end` is known for a knockout.
    pub fn finish(&mut self, end: Option<RoundEnd>) -> RoundEnd {
        if let Some(ended) = self.ended { return ended; }
        let end = end.unwrap_or(match self.stage {
            Stage::Planted { .. } => RoundEnd::Exploded,
            Stage::Defused { .. } => RoundEnd::Defused,
            _ => RoundEnd::TimeExpired,
        });
        self.stage = match self.stage {
            Stage::Planted { site, .. } if end == RoundEnd::Exploded => Stage::Exploded { site },
            Stage::Live(_) => Stage::Idle,
            stage => stage,
        };
        self.hold = None;
        self.ended = Some(end);
        end
    }

    pub fn exploded(&self) -> Option<usize> {
        match self.stage { Stage::Exploded { site } => Some(site), _ => None }
    }

    /// The terminal `conn` of `team` may work on where they stand: the carrier either one, a defender the armed one.
    pub fn workable(&self, (conn, team, feet): Soldier) -> Option<usize> {
        let near = |site: usize| {
            let at = self.terminal(site);
            horizontal(feet, at) <= REACH && (feet[1] - at[1]).abs() <= REACH_HEIGHT
        };
        match self.stage {
            Stage::Live(Detonator::Carried(carrier)) if carrier == conn => (0..self.data.terminals.len()).find(|&site| near(site)),
            Stage::Planted { site, .. } if team != self.attacker => Some(site).filter(|&site| near(site)),
            _ => None,
        }
    }

    /// `soldier` starts holding the interaction of the terminal beside them; one soldier works at a time.
    pub fn begin(&mut self, now: Instant, soldier: Soldier) -> Option<Change> {
        if self.hold.is_some() { return None; }
        let site = self.workable(soldier)?;
        self.hold = Some(Hold { conn: soldier.0, site, since: now });
        Some(Change::HoldStarted { conn: soldier.0, site })
    }

    pub fn abandon(&mut self, conn: usize) -> Option<Change> {
        let hold = self.hold.filter(|hold| hold.conn == conn)?;
        self.hold = None;
        Some(Change::HoldAbandoned { conn, site: hold.site })
    }

    fn hold_time(&self) -> Duration {
        Duration::from_millis(if self.armed().is_some() { self.rules.defuse_ms } else { self.rules.plant_ms })
    }

    /// The carrier died, left or teleported: the detonator lies where they last stood on reachable ground.
    pub fn lose(&mut self, conn: usize, feet: [f32; 3], reachable: impl Fn([f32; 3]) -> bool) -> Vec<Change> {
        let mut changes: Vec<Change> = self.abandon(conn).into_iter().collect();
        if self.carrier() != Some(conn) { return changes; }
        let at = if reachable(feet) { feet } else { self.carrier_ground.unwrap_or(self.data.detonator) };
        self.lay(at);
        changes.push(Change::Dropped { conn, at });
        changes
    }

    /// Collects the detonator and completes the running interaction.
    pub fn tick(&mut self, now: Instant, soldiers: &[Soldier], reachable: impl Fn([f32; 3]) -> bool) -> Vec<Change> {
        let mut changes = Vec::new();
        if let Some(at) = self.lying() {
            let radius = self.rules.pickup_radius + CAPSULE_RADIUS;
            let collector = soldiers.iter().filter(|&&(_, team, feet)| team == self.attacker && horizontal(feet, at) <= radius
                && (feet[1] - at[1]).abs() <= PICKUP_HEIGHT).min_by(|a, b| horizontal(a.2, at).total_cmp(&horizontal(b.2, at)));
            if let Some(&(conn, _, _)) = collector {
                self.stage = Stage::Live(Detonator::Carried(conn));
                changes.push(Change::Collected { conn });
            }
        }
        if let Some(carrier) = self.carrier()
            && let Some(&(_, _, feet)) = soldiers.iter().find(|&&(conn, _, _)| conn == carrier)
            && reachable(feet) { self.carrier_ground = Some(feet); }
        let Some(hold) = self.hold else { return changes };
        let working = soldiers.iter().find(|&&(conn, _, _)| conn == hold.conn).and_then(|&soldier| self.workable(soldier));
        if working != Some(hold.site) {
            changes.extend(self.abandon(hold.conn));
        } else if now.saturating_duration_since(hold.since) >= self.hold_time() {
            self.hold = None;
            let (conn, site) = (hold.conn, hold.site);
            if self.armed().is_some() {
                self.stage = Stage::Defused { site };
                changes.push(Change::Defused { conn, site });
            } else {
                self.stage = Stage::Planted { site, planter: conn };
                changes.push(Change::Planted { conn, site });
            }
        }
        changes
    }

    fn state(&self, site: usize) -> SiteState {
        let of = |used: usize, state| if used == site { state } else { SiteState::Inactive };
        match self.stage {
            Stage::Idle => SiteState::Inactive,
            Stage::Live(_) => SiteState::Active,
            Stage::Planted { site: used, .. } | Stage::Exploded { site: used } => of(used, SiteState::Armed),
            Stage::Defused { site: used } => of(used, SiteState::Disarmed),
        }
    }

    fn detonator_prop(&self) -> Id {
        Id { low: FIRST_DETONATOR | (self.detonators & 0xFFF_FFFF), ..LOCAL_PLAYER }
    }

    pub fn terminal_prop(site: usize) -> Id {
        Id { low: FIRST_TERMINAL | site as u64, ..LOCAL_PLAYER }
    }

    /// The interaction event of a client (S3 257: agent, prop, a byte, state, component byte, progress, a sequence number,
    /// six flags, a label): the terminal and whether the player starts holding (state 0) or lets go (2, then 1).
    pub fn read_interaction(body: &[u8]) -> anyhow::Result<(Id, bool)> {
        let mut r = Reader::new(body);
        anyhow::ensure!(r.raw_id()? == LOCAL_PLAYER, "an interaction of another soldier");
        let prop = r.raw_id()?;
        r.byte()?;
        Ok((prop, r.int()? == 0))
    }

    /// Another soldier starts or stops holding a terminal's interaction (S3 257, agent handler `1159b80`): the
    /// receiver's client gives the terminal's component this user and plays the hold on the soldier. The tail is a
    /// player's own, recorded at terminal A.
    pub fn interaction(build: &Build, agent: Id, site: usize, defusing: bool, working: bool, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.interaction else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(agent);
        w.id(Self::terminal_prop(site));
        w.byte(0);
        w.int(if working { 0 } else { 2 });
        w.byte(if defusing { DEFUSE } else { PLANT });
        w.float(if working { 1.0 } else { 0.0 });
        w.raw(&[1, 3, 0, 0, 1, 1, 0]);
        w.into_message(opcode)
    }

    /// The site of a terminal prop a client names.
    pub fn site_of(&self, prop: Id) -> Option<usize> {
        (0..self.data.terminals.len()).find(|&site| Self::terminal_prop(site) == prop)
    }

    fn site_element(site: usize) -> Id {
        Id { low: FIRST_SITE | site as u64, ..LOCAL_PLAYER }
    }

    /// Everything a soldier entering the match sees: both terminals, their states and prompts, and a lying detonator.
    pub fn show(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let sites = 0..self.data.terminals.len();
        let named: Vec<Id> = sites.clone().flat_map(|site| [Self::terminal_prop(site), Self::site_element(site)])
            .chain(self.data.gates.iter().copied()).collect();
        let mut frames = super::events::announce(build, ids, &named);
        let terminals: Vec<_> = sites.map(|site| {
            let terminal = &self.data.terminals[site];
            (Self::terminal_prop(site), terminal.position, terminal.angle)
        }).collect();
        frames.extend(super::trophy::spawn_turned_props(build, &self.rules.terminal_prop, &terminals, ids));
        frames.extend(self.gates(build, ids));
        frames.extend(self.sites(build, ids));
        frames.extend(self.show_detonator(build, ids));
        frames.extend(self.place_blast(build, ids));
        frames.extend(self.show_pickups(build, ids));
        frames
    }

    /// The states of both sites and which of their interactions are open.
    pub fn sites(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write_sites(&mut w);
        let mut frames = w.into_message(build.events.object_state);
        let mut w = Writer::with_ids(ids);
        super::zone_control::write_components(&mut w, &self.prompts());
        frames.extend(w.into_message(build.events.object_state));
        frames.extend(super::spectating::register(build, self.watchable().as_slice(), ids));
        frames
    }

    /// Bomb site records (72 bytes, `232C1B0`): the element, the terminal it belongs to, its position, its place in
    /// the list and its state.
    fn write_sites(&self, w: &mut Writer<'_>) {
        w.uint(0); // Persistent state group.
        w.uint(BOMB_SITES);
        w.uint(u32::try_from(self.data.terminals.len()).expect("terminal count"));
        for (site, terminal) in self.data.terminals.iter().enumerate() {
            w.id(Self::site_element(site));
            w.id(Self::terminal_prop(site));
            for value in terminal.position { w.float(value); }
            w.int(site as i32);
            w.int(self.state(site) as i32);
        }
        w.boolean(false); // No resource preprocessing.
    }

    /// Terminal interactions as (prop, component, enabled): planting is open while an attacker carries the detonator,
    /// defusing at the armed terminal.
    fn prompts(&self) -> Vec<(Id, u8, bool)> {
        (0..self.data.terminals.len()).flat_map(|site| [
            (Self::terminal_prop(site), PLANT, self.carrier().is_some()),
            (Self::terminal_prop(site), DEFUSE, self.armed() == Some(site)),
        ]).collect()
    }

    /// The lying detonator as a script prop that attackers may collect.
    pub fn show_detonator(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let Some(at) = self.lying() else { return Vec::new() };
        let prop = self.detonator_prop();
        let mut frames = super::events::announce(build, ids, &[prop]);
        frames.extend(super::trophy::spawn_props(build, &self.rules.detonator_prop, &[(prop, at)], ids));
        frames.extend(super::trophy::team_props(build, &[prop], true, 0, &[self.attacker], ids));
        frames
    }

    /// Removes the latest detonator prop, once collected or when a round ends.
    pub fn hide_detonator(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let prop = self.detonator_prop();
        if ids.index(prop).is_none() { return Vec::new(); }
        let mut frames = super::trophy::remove_props(build, &[prop], ids);
        frames.extend(super::trophy::team_props(build, &[prop], false, 0, &[self.attacker], ids));
        frames
    }

    /// The carrier as the mode's tracked entity (S3 489), without which the client offers no plant; none clears it.
    pub fn tracked(&self, build: &Build, ids: &IdTable, agent: impl Fn(usize) -> Option<Id>) -> Vec<u8> {
        super::hot_shot::tracked_soldier(build, ids, self.carrier().and_then(|conn| Some((agent(conn)?, self.attacker))))
    }

    /// The agent the explosion plays on, a new one for each detonator.
    fn blast(&self) -> Id { Id { low: FIRST_BLAST | (self.detonators & 0xFF_FFFF), ..LOCAL_PLAYER } }

    /// Puts that agent at the armed terminal when the fuse starts, so that every client has it by the explosion.
    pub fn place_blast(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let Some(site) = self.armed() else { return Vec::new() };
        let terminal = &self.data.terminals[site];
        let mut frames = super::events::announce(build, ids, &[Id::NULL, BLAST_NPC, self.blast(), EXPLOSION_SCRIPT]);
        frames.extend(super::npc::Npc { entity: self.blast(), template: BLAST_NPC,
            spawn: crate::content::Spawn { position: terminal.position, angle: terminal.angle },
            owner: Id::NULL, instance: Id::NULL }.create(build, ids));
        frames
    }

    /// The explosion at the armed terminal; `round` makes its instance unique.
    pub fn explosion(&self, build: &Build, round: i32, ids: &mut IdTable) -> Vec<u8> {
        if self.exploded().is_none() || ids.index(self.blast()).is_none() { return Vec::new(); }
        let instance = Id { low: FIRST_SITE | 0x1_0000 | (round as u64 & 0xFFFF), ..LOCAL_PLAYER };
        let mut frames = super::events::announce(build, ids, &[instance]);
        frames.extend(super::skills::StartRequest { actor: self.blast(), scripts: [EXPLOSION_SCRIPT, Id::NULL, Id::NULL],
            instance, arguments: Vec::new(), flags: 0, reused_instance: false }.message(ids, build));
        frames
    }

    /// Takes the last round's agent away again, for clients that have it.
    pub fn clear_blast(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if ids.index(self.blast()).is_none() { return Vec::new(); }
        super::events::remove_entity(build, self.blast(), ids)
    }
}

fn at_pickup(feet: [f32; 3], at: [f32; 3]) -> bool {
    horizontal(feet, at) <= REACH && (feet[1] - at[1]).abs() <= REACH_HEIGHT
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[2] - b[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    fn bomb() -> Bomb {
        let build = season3();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "bomb").unwrap().rules.as_ref().unwrap();
        let data = build.matchmaking.maps.iter().find(|map| map.key == "arena").unwrap().loading.as_ref().unwrap().bomb.as_ref().unwrap();
        let mut bomb = Bomb::new(data, rules.bomb.as_ref().unwrap(), Team::Alpha);
        bomb.start_round(Team::Alpha);
        bomb.open();
        bomb
    }

    #[test]
    fn defuse_lays_ultra_pickups_in_different_sectors_for_whoever_holds_them() {
        let build = season3();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "defuse").unwrap().rules.as_ref().unwrap();
        let data = build.matchmaking.maps.iter().find(|map| map.key == "animus-glitch-109").unwrap().loading.as_ref().unwrap().bomb.as_ref().unwrap();
        let mut bomb = Bomb::new(data, rules.bomb.as_ref().unwrap(), Team::Bravo);
        for (round, count) in [2, 2, 2, 3, 2, 2, 2, 3, 3].into_iter().enumerate() {
            bomb.lay_pickups(round, |choices| choices - 1);
            let sectors: std::collections::HashSet<_> = bomb.ultra_pickups.iter()
                .map(|pickup| data.ultra_sectors.iter().position(|places| places.contains(&pickup.position)).unwrap()).collect();
            assert_eq!((bomb.ultra_pickups.len(), sectors.len()), (count, count), "round {round}");
        }
        let (now, first) = (Instant::now(), bomb.ultra_pickups[0]);
        let (near, far) = ((4, Team::Alpha, first.position), (4, Team::Alpha, [0.; 3]));
        let hold = Duration::from_millis(rules.bomb.as_ref().unwrap().ultra_pickups.as_ref().unwrap().hold_ms);
        assert!(!bomb.work_pickup(now, near, Bomb::terminal_prop(0), true), "a terminal is no pickup");
        assert!(bomb.work_pickup(now, near, first.prop, true));
        assert_eq!(bomb.take_pickups(now + hold / 2, &[near]), []);
        assert_eq!(bomb.take_pickups(now + hold / 2, &[far]), [], "walking off lets go");
        assert_eq!(bomb.take_pickups(now + hold, &[near]), []);
        bomb.work_pickup(now, near, first.prop, true);
        assert_eq!(bomb.take_pickups(now + hold, &[near]), [(first.prop, 4)]);
        assert_eq!(bomb.clear_pickups().len(), 2);
    }

    fn collected(now: Instant) -> Bomb {
        let mut bomb = bomb();
        let at = bomb.lying().unwrap();
        assert_eq!(bomb.tick(now, &[(1, Team::Alpha, at)], |_| true), [Change::Collected { conn: 1 }]);
        bomb
    }

    fn planted(now: Instant) -> Bomb {
        let mut bomb = collected(now);
        let soldier = (1, Team::Alpha, bomb.terminal(1));
        assert_eq!(bomb.begin(now, soldier), Some(Change::HoldStarted { conn: 1, site: 1 }));
        assert_eq!(bomb.tick(now + Duration::from_secs(5), &[soldier], |_| true), [Change::Planted { conn: 1, site: 1 }]);
        bomb
    }

    #[test]
    fn only_attackers_collect_the_detonator() {
        let now = Instant::now();
        let mut bomb = bomb();
        let at = bomb.lying().unwrap();
        assert!(bomb.tick(now, &[(7, Team::Bravo, at)], |_| true).is_empty());
        assert_eq!(bomb.tick(now, &[(7, Team::Bravo, at), (1, Team::Alpha, at)], |_| true), [Change::Collected { conn: 1 }]);
        assert_eq!((bomb.carrier(), bomb.lying()), (Some(1), None));
    }

    #[test]
    fn a_plant_takes_the_whole_hold_and_the_carrier() {
        let now = Instant::now();
        let mut bomb = collected(now);
        let terminal = bomb.terminal(0);
        assert_eq!(bomb.begin(now, (2, Team::Alpha, terminal)), None, "a teammate without the detonator");
        assert_eq!(bomb.begin(now, (1, Team::Alpha, [terminal[0] + REACH + 1., terminal[1], terminal[2]])), None, "too far away");
        let soldier = (1, Team::Alpha, terminal);
        assert!(bomb.begin(now, soldier).is_some());
        assert!(bomb.tick(now + Duration::from_millis(4900), &[soldier], |_| true).is_empty());
        assert_eq!(bomb.abandon(1), Some(Change::HoldAbandoned { conn: 1, site: 0 }));
        assert!(bomb.tick(now + Duration::from_secs(6), &[soldier], |_| true).is_empty(), "letting go starts over");
        assert!(bomb.begin(now + Duration::from_secs(6), soldier).is_some());
        assert_eq!(bomb.tick(now + Duration::from_secs(11), &[soldier], |_| true), [Change::Planted { conn: 1, site: 0 }]);
        assert_eq!([bomb.state(0), bomb.state(1)], [SiteState::Armed, SiteState::Inactive]);
        assert_eq!(bomb.planter(), Some(1));
    }

    #[test]
    fn only_defenders_defuse_the_armed_terminal() {
        let now = Instant::now();
        let mut bomb = planted(now);
        let (armed, other) = (bomb.terminal(1), bomb.terminal(0));
        assert_eq!(bomb.begin(now, (1, Team::Alpha, armed)), None);
        assert_eq!(bomb.begin(now, (7, Team::Bravo, other)), None);
        let soldier = (7, Team::Bravo, armed);
        assert!(bomb.begin(now, soldier).is_some());
        assert!(bomb.tick(now + Duration::from_millis(6900), &[soldier], |_| true).is_empty());
        assert_eq!(bomb.tick(now + Duration::from_secs(7), &[soldier], |_| true), [Change::Defused { conn: 7, site: 1 }]);
        assert_eq!(bomb.state(1), SiteState::Disarmed);
        assert_eq!(bomb.finish(None), RoundEnd::Defused);
    }

    #[test]
    fn a_dead_or_moved_soldier_loses_the_hold() {
        let now = Instant::now();
        let mut bomb = planted(now);
        let armed = bomb.terminal(1);
        assert!(bomb.begin(now, (7, Team::Bravo, armed)).is_some());
        assert_eq!(bomb.tick(now, &[], |_| true), [Change::HoldAbandoned { conn: 7, site: 1 }]);
        assert!(bomb.begin(now, (7, Team::Bravo, armed)).is_some());
        assert_eq!(bomb.tick(now, &[(7, Team::Bravo, [armed[0] + 9., armed[1], armed[2]])], |_| true),
            [Change::HoldAbandoned { conn: 7, site: 1 }]);
    }

    #[test]
    fn a_lost_detonator_lies_on_reachable_ground() {
        let now = Instant::now();
        let mut bomb = collected(now);
        let ground = [1., 2., 3.];
        bomb.tick(now, &[(1, Team::Alpha, ground)], |_| true);
        assert_eq!(bomb.lose(2, [9.; 3], |_| true), []);
        // It fell off the map with its carrier.
        assert_eq!(bomb.lose(1, [1., -80., 3.], |feet| feet[1] > -10.), [Change::Dropped { conn: 1, at: ground }]);
        assert_eq!(bomb.lying(), Some(ground));
        assert_eq!(bomb.tick(now, &[(3, Team::Alpha, ground)], |_| true), [Change::Collected { conn: 3 }]);
    }

    #[test]
    fn rounds_end_as_the_script_decides() {
        let now = Instant::now();
        let mut live = bomb();
        assert_eq!(live.expiry_winner(), Team::Bravo);
        assert_eq!(live.knockout([3, 2]), None);
        assert_eq!(live.knockout([0, 2]), Some((Team::Bravo, RoundEnd::AttackersDown)));
        assert_eq!(live.knockout([1, 0]), Some((Team::Alpha, RoundEnd::DefendersDown)));
        assert_eq!(live.knockout([0, 0]), Some((Team::Bravo, RoundEnd::AttackersDown)));
        assert_eq!(live.finish(None), RoundEnd::TimeExpired);
        let mut armed = planted(now);
        assert_eq!(armed.expiry_winner(), Team::Alpha);
        assert_eq!(armed.knockout([0, 4]), None, "the fuse burns on");
        assert_eq!(armed.knockout([0, 0]), Some((Team::Alpha, RoundEnd::DefendersDownAfterPlant)));
        assert_eq!((armed.finish(None), armed.exploded()), (RoundEnd::Exploded, Some(1)));
        armed.start_round(Team::Bravo);
        assert_eq!((armed.expiry_winner(), armed.state(1), armed.exploded()), (Team::Alpha, SiteState::Inactive, None));
    }

    #[test]
    fn a_client_reports_the_start_and_the_end_of_a_hold() {
        // Recorded from the client at terminal A: pressed, then released.
        let start = crate::wire::hex::decode("808080801001808080801080808080c1010000000000803f01030000010100").unwrap();
        let end = crate::wire::hex::decode("808080801001808080801080808080c1010004000000000001030000010100").unwrap();
        assert_eq!(Bomb::read_interaction(&start).unwrap(), (Bomb::terminal_prop(0), true));
        assert_eq!(Bomb::read_interaction(&end).unwrap(), (Bomb::terminal_prop(0), false));
        assert_eq!(bomb().site_of(Bomb::terminal_prop(1)), Some(1));
        assert_eq!(bomb().site_of(LOCAL_PLAYER), None);
    }

    #[test]
    fn a_shown_hold_has_the_form_of_a_players_own() {
        let build = season3();
        let agent = Id { low: 0x77, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[agent, Bomb::terminal_prop(0)]);
        let body = |defusing, working| {
            let frames = Bomb::interaction(build, agent, 0, defusing, working, &ids);
            crate::wire::hex::encode(&frames)
        };
        // Agent and terminal as table indices, then what a player's client sends at terminal A: plant, then defusal.
        assert!(body(false, true).ends_with("0000000000803f01030000010100"), "{}", body(false, true));
        assert!(body(false, false).ends_with("0004000000000001030000010100"), "{}", body(false, false));
        assert!(body(true, true).ends_with("0000010000803f01030000010100"), "{}", body(true, true));
        assert!(body(true, false).ends_with("0004010000000001030000010100"), "{}", body(true, false));
    }

    #[test]
    fn prompts_follow_the_detonator() {
        let now = Instant::now();
        let open = |bomb: &Bomb| bomb.prompts().iter().map(|&(_, _, enabled)| enabled).collect::<Vec<_>>();
        assert_eq!(open(&bomb()), [false; 4]);
        assert_eq!(open(&collected(now)), [true, false, true, false]);
        assert_eq!(open(&planted(now)), [false, false, false, true]);
    }

    #[test]
    fn site_records_have_the_native_layout() {
        let bomb = bomb();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Bomb::site_element(0), Bomb::terminal_prop(0), Bomb::site_element(1), Bomb::terminal_prop(1)]);
        let mut w = Writer::with_ids(&ids);
        bomb.write_sites(&mut w);
        let bytes = w.into_bytes();
        let mut r = crate::wire::Reader::new(&bytes);
        assert_eq!((r.varint().unwrap(), r.varint().unwrap(), r.varint().unwrap()), (0, 1 << 29, 2));
    }
}
