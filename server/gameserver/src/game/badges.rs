//! Season 3's badges beyond the plain counters of `progression`. The client only shows a badge's name, number and
//! thresholds: Ubisoft kept what they count secret and left it out of the game files. The rules here are ours, made from
//! the names, artwork, thresholds and order (docs/badges.md).

use std::collections::{HashMap, HashSet};
use crate::{content::{TargetPart, WeaponGroup}, wire::Id};
use super::{progression::{DamageSource, damage_source, is_skill, skill_item}, score_feedback::{Kind, ObjectiveBonus}};

/// The badges' `GameplayStatisticInstance`s (`bc_badge_statistics.juice`).
pub mod stat {
    pub const MATCH_BURN: &str = "61060A69671815940002B20D78E579EA";
    pub const FINAL_DESTINATION: &str = "61060A6966FF28100002C4D1D1EC39EF";
    pub const THIS_IS_FINE: [&str; 3] = ["61060A6966FF296E0002C4D9F4F1D47B", "61060A69671C01D00002C538AC404830", "61060A69671C01E90002C53B4D7F9F85"];
    pub const CLEANING_HOUSE: &str = "61060A6966FF2AF50002C4DE6490E2EC";
    pub const HEALTHY_SNACK: &str = "61060A6966FF2D1F0002C4E778268FB2";
    pub const VITAL_SIGNS: &str = "61060A6966FF35010002C4F7AAD8C7C4";
    pub const HOUSECALL: &str = "61060A6966FF37F00002C501E28D14FD";
    pub const ALL_SEEING_EYE: &str = "61060A6967046FC20002C4D05D5ACCA4";
    pub const FINE_ATTIRE: &str = "61060A69670472540002C4D551E5D9ED";
    pub const SURPRISE: &str = "61060A69670474110002C4DC2F75AFD1";
    pub const SILENT_AND_DEADLY: &str = "61060A696704759A0002C4E5CB447133";
    pub const BRICK_WALL: &str = "61060A69670477A00002C4EC4D91724C";
    pub const NO_SHADE: &str = "61060A69670479670002C4F51AE8BE43";
    pub const NOT_TODAY: &str = "61060A6967047B1C0002C4FCA8569604";
    pub const HOME_DEFENDER: &str = "61060A6967047BE40002C5045B08A8D3";
    pub const BLACKOUT: &str = "61060A6967047EF70002C50BD85763EB";
    pub const BACK_AT_YA: &str = "61060A6967047FD40002C5101349A76D";
    pub const EMP_PHONE_HOME: &str = "61060A6967057F6F0002C4D8059E7923";
    pub const SHINY: &str = "61060A69670581F40002C4E09AE5C595";
    pub const ACE_IN_THE_HOLE: &str = "61060A69671816EF0002C5317086C7F5";
    pub const OVERLOADED: [&str; 3] = ["61060A69672E5A480002C564B4CA811D", "61060A69672E5B1F0002C5683C58EC16", "61060A69672E5B1F0002C569C3C6BEA0"];
    pub const WILD_CARD: &str = "61060A696705832B0002C4E9A866A189";
    pub const DEADLY_TOY: &str = "61060A6967096C4A0002C5148A89F856";
    pub const BIG_BUDDY: &str = "61060A696705880F0002C4D3757B5F32";
    pub const PARTY_POPPER: &str = "61060A6967058FEB0002C4DB98D2EE3E";
    pub const ROAD_WORK: &str = "61060A69670591BF0002C4E4913037A3";
    pub const MURDER_BIRD: &str = "61060A69670594980002C4F31E6329D8";
    pub const DEEP_CUT: &str = "61060A69670595520002C4F95A449FA1";
    pub const NO_MERCY: &str = "61060A69670596420002C502796A0DEB";
    pub const BLOW_OUT: &str = "61060A696705983A0002C508CAC97603";
    pub const HIGH_BEAM: &str = "61060A69672E5B1F0002C56ADBE97DCE";
    pub const AMMO_SAVER: &str = "61060A69671819B00002C536A2A63A35";
    pub const LEAP_FROG: &str = "61060A6967059A960002C50FCDF7CD35";
    pub const ERROR_404: &str = "61060A696712DFE70002C524EF5FE182";
    pub const SMOKE_ALARMIST: &str = "61060A6967059FD60002C4D5BCED2EEA";
    pub const VIBING: &str = "61060A696705A0A90002C4DB1F7FE9C7";
    pub const NO_TRAFFIC: &str = "61060A69673BF1110002C560EC4B2D4D";
    pub const LANDLORD: &str = "61060A6967096D7B0002C51A2995A119";
    pub const SPACE_COMMANDER: &str = "61060A696705A1E00002C4E16B781248";
    pub const CAMPING_SPOT: &str = "61060A69671ADD020002C529A4D12B04";
    pub const INFESTATION: &str = "61060A69673D15C70002C55DA5E6A693";
    pub const GRAVEYARD: &str = "61060A696705A2D50002C4E79D079A5E";
    pub const INSTRUMENTAL: &str = "61060A696705A3970002C4ED61F60929";
    pub const SHOWBOATER: &str = "61060A6967096EA20002C520A407F0CE";
    pub const STEEP_CHALLENGE: &str = "61060A696705A4200002C4F35ECCBE65";
    pub const HIGH_ROLLER: &str = "61060A696705A4C90002C4F993B9BE54";
    pub const DIRTY_JOB: &str = "61060A696705A5AF0002C5004A787CBF";
    pub const ON_THE_BALL: &str = "61060A69673D15E40002C55ED5308C1D";
    pub const BONE_COLLECTOR: [&str; 3] = ["61060A696705A7AA0002C50CF6A8EE32", "61060A6967182D230002C580D9EB516B", "61060A6967182D350002C5830B54F6E7"];
    pub const LEG_UP: &str = "7CDDB1A867000FD40002C4ECC2C64B8C";
    pub const SALTY: &str = "7CDDB1A86700306E0002C4E930A90108";
    pub const OWIE: &str = "7CDDB1A867003BF40002C521E3165519";
    pub const QUICK_FLIP: &str = "7CDDB1A867003E6F0002C53D8E111225";
    pub const ON_THE_ROCKS: &str = "61060A696705A7AA0002C50F7BC011B5";
    pub const HIGH_GROUND: &str = "61060A696705A7FE0002C514092F507D";
    pub const MONKEY_SEE: &str = "61060A69670EA49F0002C51924902815";
    pub const LOADED_OUT: &str = "61060A696705A8930002C5198A184900";
    pub const THIN_SKIN: &str = "61060A696705A8DC0002C51E0EC125EF";
    pub const SIXTH_SENSE: &str = "61060A696705A9900002C5260CDA4E26";
    pub const WHAT_YOU_CRAVE: &str = "61060A696705AD8E0002C530E2768E50";
    pub const JUST_PASSING_THROUGH: &str = "61060A696705AE690002C53A5E8A6859";
    pub const ALL_NATURAL: &str = "61060A696705AF1A0002C544085D749C";
    pub const CONCENTRATOR: &str = "61060A696712E0880002C52A02DB197C";
    pub const DEAD_SET: &str = "61060A69672C05450002C55ECCC241B0";
}

/// Factions by `PlayerFactions` value.
const CLEANERS: i32 = 0;
const HIGHWAYMEN: i32 = 5;
const LIBERTAD: i32 = 7;
const ECHELON: i32 = 4;
const PHANTOMS: i32 = 8;
const ASSASSINS: i32 = 9;
const GSK: i32 = 11;
fn dedsec(faction: i32) -> bool { matches!(faction, 1 | 12) }

/// Enemies one throw or sweep reaches, and what one use of an ability kills, within this time belong together.
const SWEEP_MS: u64 = 3_000;
const USE_MS: u64 = 10_000;
const MULTIKILL_MS: u64 = 4_000;
/// An enemy who hit the killer this recently started the fight.
const STARTED_FIGHT_MS: u64 = 5_000;
const LOW_HEALTH: f32 = 25.;
const HIGH_GROUND_M: f32 = 3.;
/// Crouches over a fallen enemy: how many, how near and how soon.
const TEABAG: (u32, f32, u64) = (3, 2.5, 8_000);

/// A kill as the badges judge it.
#[derive(Debug, Clone, Default)]
pub struct Kill {
    pub now: u64,
    pub weapon: Id,
    pub victim: usize,
    pub victim_feet: [f32; 3],
    pub feet: [f32; 3],
    pub faction: Option<i32>,
    /// The killer's faction ultimate is running.
    pub ultimate_active: bool,
    pub melee: bool,
    pub burn: bool,
    /// The killer lives; kills after their own death belong to no life.
    pub alive: bool,
    pub health: f32,
    pub part: Option<TargetPart>,
    /// Shooter-to-impact distance of a firearm's round.
    pub range: Option<f32>,
    pub streak: u32,
    pub camo: bool,
    pub eagle_vision: bool,
    pub blinded: bool,
    pub airborne: bool,
    pub sliding: bool,
    pub through_cover: bool,
    pub smoke: bool,
    pub victim_blinded: bool,
    pub shocked_by_own_wire: bool,
    /// When the victim last hit the killer.
    pub hit_by_victim_at: Option<u64>,
    /// The attachments on the weapon beyond its own parts; None for what is no loadout weapon.
    pub attachments: Option<usize>,
    pub objective: Option<ObjectiveBonus>,
}

/// The parts of a match's end the badges need.
#[derive(Debug, Clone, Copy, Default)]
pub struct Finish {
    pub kills: i32,
    /// Seconds spent taking, holding or escorting an objective, and contesting one.
    pub objective_seconds: i32,
    pub contesting_seconds: i32,
    /// The player has the match's highest objective score.
    pub top_objective_score: bool,
    pub won: bool,
    pub scores: [i32; 2],
    pub score_limit: i32,
}

/// What a player did in this match, this life and this moment.
#[derive(Debug, Default)]
pub struct Badges {
    /// Lifetime statistics to add to.
    counts: HashMap<&'static str, u32>,
    /// Statistics that keep the best match: the value reached in this one.
    bests: HashMap<&'static str, u32>,
    matched: HashMap<&'static str, u32>,
    lived: HashMap<&'static str, u32>,
    /// Running combinations by name: when each began and whom it reached.
    combos: HashMap<&'static str, (u64, Vec<usize>)>,
    life: u64,
    sources: HashSet<&'static str>,
    killed: HashSet<usize>,
    multikill: (u64, u32),
    /// Teammates healed, by when last.
    patients: HashMap<usize, u64>,
    /// Who last killed the player, and with what.
    killer: Option<(usize, Id)>,
    /// The held weapon's rounds, and the kills since it was last loaded.
    clip: Option<(Id, i32)>,
    clip_kills: u32,
    fallen: Option<([f32; 3], u64)>,
    crouched: bool,
    crouches: u32,
}

impl Badges {
    pub fn counts(&self) -> &HashMap<&'static str, u32> { &self.counts }
    pub fn bests(&self) -> &HashMap<&'static str, u32> { &self.bests }

    pub fn count(&mut self, stat: &'static str, amount: u32) {
        if amount > 0 {
            let total = self.counts.entry(stat).or_default();
            *total = total.saturating_add(amount);
        }
    }

    fn best(&mut self, stat: &'static str, value: u32) {
        if value > 0 {
            let best = self.bests.entry(stat).or_default();
            *best = value.max(*best);
        }
    }

    fn once(&mut self, stat: &'static str, done: bool) { self.best(stat, u32::from(done)); }

    /// Badges whose tiers are statistics of their own: one per amount reached.
    fn tiers(&mut self, stats: [&'static str; 3], from: u32, value: u32) {
        for (tier, stat) in stats.into_iter().enumerate() { self.once(stat, value >= from + tier as u32); }
    }

    /// Adds to what the player did in this match and keeps it if it is the best.
    fn in_match(&mut self, stat: &'static str, amount: u32) -> u32 {
        let total = self.matched.entry(stat).or_default();
        *total = total.saturating_add(amount);
        let total = *total;
        self.best(stat, total);
        total
    }

    fn in_life(&mut self, stat: &'static str) -> u32 {
        let total = self.lived.entry(stat).or_default();
        *total += 1;
        *total
    }

    /// How many different `who` the combination `name` reached within `window` of its start.
    fn combo(&mut self, name: &'static str, now: u64, window: u64, who: usize) -> u32 {
        let (since, reached) = self.combos.entry(name).or_default();
        if reached.is_empty() || now.saturating_sub(*since) > window { *since = now; reached.clear(); }
        if !reached.contains(&who) { reached.push(who); }
        reached.len() as u32
    }

    /// Follows the living player's rounds and crouching; `life` tells their lives apart.
    pub fn observe(&mut self, now: u64, life: u64, held: Option<(Id, i32)>, feet: [f32; 3], crouched: bool) {
        if self.life != life { self.new_life(life); }
        if let (Some((item, rounds)), Some((before, left))) = (held, self.clip) && (item != before || rounds > left) { self.clip_kills = 0; }
        if held.is_some() { self.clip = held; }
        let pressed = !std::mem::replace(&mut self.crouched, crouched) && crouched;
        let Some((body, at)) = self.fallen else { return };
        if now.saturating_sub(at) > TEABAG.2 { self.fallen = None; return; }
        if pressed && super::instance::distance(feet, body) <= TEABAG.1 {
            self.crouches += 1;
            self.once(stat::STEEP_CHALLENGE, self.crouches >= TEABAG.0);
        }
    }

    fn new_life(&mut self, life: u64) {
        self.life = life;
        self.lived.clear();
        self.sources.clear();
        self.clip_kills = 0;
        self.clip = None;
    }

    pub fn died(&mut self, killer: Option<(usize, Id)>) {
        self.killer = killer;
        self.fallen = None;
    }

    pub fn kill(&mut self, kill: &Kill, enemies: &[usize]) {
        let source = damage_source(kill.weapon);
        let ability = source == DamageSource::Ability;
        let firearm = kill.range.is_some();
        let faction = kill.faction.unwrap_or(-1);
        let ultimate = kill.ultimate_active || is_ultimate(faction, kill.weapon);

        if faction == CLEANERS {
            self.once(stat::MATCH_BURN, kill.burn);
            self.once(stat::FINAL_DESTINATION, !kill.alive && (kill.burn || ability));
            for (name, skill) in [("drone", skill_item::DRONE_STRIKE), ("firebomb", skill_item::SKILL015)] {
                if is_skill(kill.weapon, skill) {
                    let kills = self.combo(name, kill.now, USE_MS, kill.victim);
                    self.tiers(stat::THIS_IS_FINE, 1, kills);
                }
            }
        }
        if faction == ECHELON {
            if kill.camo && kill.alive {
                let kills = self.in_life(stat::FINE_ATTIRE);
                self.best(stat::FINE_ATTIRE, kills);
                self.once(stat::SURPRISE, kill.melee);
            }
            self.count(stat::SILENT_AND_DEADLY, u32::from(ultimate));
        }
        if faction == PHANTOMS && is_skill(kill.weapon, skill_item::BLITZ_SHIELD) { self.in_match(stat::NO_SHADE, 1); }
        if dedsec(faction) { self.once(stat::BACK_AT_YA, ability && !own_ability(faction, kill.weapon)); }
        if faction == GSK {
            self.once(stat::ACE_IN_THE_HOLE, kill.shocked_by_own_wire && !is_skill(kill.weapon, skill_item::SHOCK_WIRE));
            self.count(stat::WILD_CARD, u32::from(ultimate));
        }
        if faction == HIGHWAYMEN {
            if is_skill(kill.weapon, skill_item::TURRET) { self.in_match(stat::BIG_BUDDY, 1); }
            if is_skill(kill.weapon, skill_item::M79) {
                let kills = self.combo("m79", kill.now, USE_MS, kill.victim);
                self.best(stat::PARTY_POPPER, kills);
            }
        }
        if faction == ASSASSINS {
            if kill.eagle_vision && kill.alive {
                let kills = self.in_life(stat::MURDER_BIRD);
                self.best(stat::MURDER_BIRD, kills);
            }
            self.count(stat::DEEP_CUT, u32::from(kill.melee));
            self.count(stat::NO_MERCY, u32::from(ultimate));
        }

        self.count(stat::GRAVEYARD, u32::from(kill.objective.is_some()));
        if kill.objective == Some(ObjectiveBonus::Defensive) && self.tally("defended") >= 5 { self.once(stat::CAMPING_SPOT, true); }
        self.killed.insert(kill.victim);
        self.once(stat::INFESTATION, enemies.len() >= 3 && enemies.iter().all(|enemy| self.killed.contains(enemy)));

        self.once(stat::HIGH_BEAM, kill.victim_blinded);
        self.count(stat::SMOKE_ALARMIST, u32::from(kill.smoke));
        self.count(stat::SIXTH_SENSE, u32::from(kill.blinded && kill.alive));
        self.count(stat::HIGH_GROUND, u32::from(kill.alive && kill.feet[1] - kill.victim_feet[1] >= HIGH_GROUND_M));
        self.count(stat::QUICK_FLIP, u32::from(kill.alive
            && kill.hit_by_victim_at.is_some_and(|at| kill.now.saturating_sub(at) <= STARTED_FIGHT_MS)));
        if let Some((_, weapon)) = self.killer.filter(|&(conn, _)| conn == kill.victim) {
            self.count(stat::SALTY, 1);
            self.once(stat::MONKEY_SEE, weapon == kill.weapon && weapon != Id::NULL);
            self.killer = None;
        }
        if firearm {
            self.count(stat::LEG_UP, u32::from(kill.part.is_some_and(leg)));
            self.count(stat::OWIE, u32::from(kill.range.is_some_and(|range| range <= 5.)));
            self.once(stat::JUST_PASSING_THROUGH, kill.through_cover);
            if let (Some(attachments), DamageSource::Firearm(group)) = (kill.attachments, source) {
                // The client's gunsmith fits five attachments, on a pistol four.
                let full = if group == WeaponGroup::Pistol { 4 } else { 5 };
                self.count(stat::LOADED_OUT, u32::from(attachments >= full));
                self.count(stat::ALL_NATURAL, u32::from(attachments == 0));
            }
        }
        if !kill.alive { return; }

        self.fallen = Some((kill.victim_feet, kill.now));
        self.crouches = 0;
        self.once(stat::LEAP_FROG, kill.airborne);
        self.count(stat::ON_THE_ROCKS, u32::from(kill.sliding));
        self.count(stat::THIN_SKIN, u32::from(kill.health <= LOW_HEALTH));
        self.once(stat::ON_THE_BALL, kill.streak >= 8);
        self.once(stat::DEAD_SET, kill.streak >= 15);
        if firearm {
            self.clip_kills += 1;
            self.once(stat::AMMO_SAVER, self.clip_kills >= 3);
            if kill.part == Some(TargetPart::Head) {
                let headshots = self.in_life(stat::CONCENTRATOR);
                self.once(stat::CONCENTRATOR, headshots >= 5);
            }
        }
        self.sources.insert(match source {
            _ if kill.melee => "melee",
            DamageSource::Firearm(WeaponGroup::Pistol) => "sidearm",
            DamageSource::Firearm(_) => "primary",
            DamageSource::Gadget => "gadget",
            DamageSource::Ability | DamageSource::Other => "ability",
        });
        self.once(stat::WHAT_YOU_CRAVE, self.sources.len() >= 3);
        let (last, row) = self.multikill;
        self.multikill = (kill.now, if row > 0 && kill.now.saturating_sub(last) <= MULTIKILL_MS { row + 1 } else { 1 });
        self.tiers(stat::BONE_COLLECTOR, 2, self.multikill.1);
    }

    fn tally(&mut self, name: &'static str) -> u32 {
        let total = self.matched.entry(name).or_default();
        *total += 1;
        *total
    }

    /// Damage to an enemy player.
    pub fn damaged(&mut self, faction: Option<i32>, weapon: Id, ultimate_active: bool, amount: u32) {
        let Some(faction) = faction else { return };
        if !(ultimate_active || is_ultimate(faction, weapon)) { return; }
        match faction {
            CLEANERS => self.count(stat::CLEANING_HOUSE, amount),
            HIGHWAYMEN => self.count(stat::ROAD_WORK, amount),
            _ => {}
        }
    }

    /// Healing a teammate; `ability` is the healing ability's statistic, None for Médico Supremo.
    pub fn healed(&mut self, now: u64, faction: Option<i32>, patient: usize, ability: Option<&'static str>, amount: u32) {
        if faction != Some(LIBERTAD) || amount == 0 { return; }
        let Some(ability) = ability else { return self.count(stat::HOUSECALL, amount) };
        let reached = self.combo(ability, now, USE_MS, patient);
        self.best(stat::HEALTHY_SNACK, reached);
        // Someone healed again after a while counts again.
        if self.patients.insert(patient, now).is_none_or(|last| now.saturating_sub(last) > USE_MS) { self.in_match(stat::VITAL_SIGNS, 1); }
    }

    /// Damage a shield or barrier of the player took.
    pub fn blocked(&mut self, stat: &'static str, amount: f32) {
        let amount = amount.max(0.).round() as u32;
        if stat == stat::HOME_DEFENDER { self.count(stat, amount); } else { self.in_match(stat, amount); }
    }

    /// Enemies the player keeps revealed at once.
    pub fn revealed(&mut self, enemies: usize) { self.once(stat::ALL_SEEING_EYE, enemies >= 3); }

    /// An EMP or Lockout reached an enemy.
    pub fn swept(&mut self, now: u64, victim: usize, weapon: Id) {
        if damage_source(weapon) == DamageSource::Gadget {
            let reached = self.combo("emp", now, SWEEP_MS, victim);
            self.best(stat::ERROR_404, reached);
        } else if is_ultimate(1, weapon) {
            self.count(stat::EMP_PHONE_HOME, 1);
            let reached = self.combo("lockout", now, SWEEP_MS, victim);
            self.once(stat::BLACKOUT, reached >= 3);
        }
    }

    pub fn cherry_bombed(&mut self, now: u64, victim: usize) {
        let reached = self.combo("cherry-bomb", now, USE_MS, victim);
        self.best(stat::BLOW_OUT, reached);
    }

    pub fn hijacked(&mut self, devices: u32) { self.count(stat::SHINY, devices); }

    /// An enemy died by, or in, this player's Shock Wire.
    pub fn shock_wire_kill(&mut self) {
        let kills = self.tally("shock-wire");
        self.tiers(stat::OVERLOADED, 1, kills);
    }

    pub fn intercepted(&mut self) { self.in_match(stat::DEADLY_TOY, 1); }

    pub fn objective(&mut self, kind: Kind) {
        if matches!(kind, Kind::Captured | Kind::PayloadReachedCheckpoint | Kind::BombPlanted | Kind::BombDefused) {
            self.in_match(stat::INSTRUMENTAL, 1);
        }
        self.once(stat::NO_TRAFFIC, matches!(kind, Kind::PayloadRetreatInitiated | Kind::BombPlanted | Kind::BombDefused));
    }

    /// The player's team holds every point of the map.
    pub fn holds_every_point(&mut self) { self.once(stat::LANDLORD, self.matched.contains_key(stat::INSTRUMENTAL)); }

    pub fn finish(&mut self, finish: Finish) {
        self.once(stat::VIBING, finish.objective_seconds >= 60);
        self.once(stat::DIRTY_JOB, finish.contesting_seconds >= 30);
        self.once(stat::SPACE_COMMANDER, finish.top_objective_score);
        self.once(stat::SHOWBOATER, finish.kills >= 20);
        let margin = (finish.scores[0] - finish.scores[1]).abs();
        self.once(stat::HIGH_ROLLER, finish.won && margin <= (finish.score_limit / 20).max(1));
    }
}

fn is_ultimate(faction: i32, weapon: Id) -> bool {
    crate::content::get().faction(faction).is_some_and(|faction| faction.ultimate == weapon)
}

fn own_ability(faction: i32, weapon: Id) -> bool {
    crate::content::get().faction(faction).is_some_and(|faction| faction.ultimate == weapon || faction.abilities.contains(&weapon))
}

fn leg(part: TargetPart) -> bool {
    use TargetPart::*;
    matches!(part, Legs | UpperLegs | LowerLegs | LeftFoot | RightFoot | RightLeg)
}

/// Every statistic a badge counts, for the check that none is left out.
#[cfg(test)]
fn tracked() -> HashSet<&'static str> {
    use stat::*;
    let single = [MATCH_BURN, FINAL_DESTINATION, CLEANING_HOUSE, HEALTHY_SNACK, VITAL_SIGNS, HOUSECALL, ALL_SEEING_EYE, FINE_ATTIRE, SURPRISE,
        SILENT_AND_DEADLY, BRICK_WALL, NO_SHADE, NOT_TODAY, HOME_DEFENDER, BLACKOUT, BACK_AT_YA, EMP_PHONE_HOME, SHINY, ACE_IN_THE_HOLE, WILD_CARD,
        DEADLY_TOY, BIG_BUDDY, PARTY_POPPER, ROAD_WORK, MURDER_BIRD, DEEP_CUT, NO_MERCY, BLOW_OUT, HIGH_BEAM, AMMO_SAVER, LEAP_FROG, ERROR_404,
        SMOKE_ALARMIST, VIBING, NO_TRAFFIC, LANDLORD, SPACE_COMMANDER, CAMPING_SPOT, INFESTATION, GRAVEYARD, INSTRUMENTAL, SHOWBOATER,
        STEEP_CHALLENGE, HIGH_ROLLER, DIRTY_JOB, ON_THE_BALL, LEG_UP, SALTY, OWIE, QUICK_FLIP, ON_THE_ROCKS, HIGH_GROUND, MONKEY_SEE, LOADED_OUT,
        THIN_SKIN, SIXTH_SENSE, WHAT_YOU_CRAVE, JUST_PASSING_THROUGH, ALL_NATURAL, CONCENTRATOR, DEAD_SET];
    single.into_iter().chain(THIS_IS_FINE).chain(OVERLOADED).chain(BONE_COLLECTOR).chain(super::progression::COUNTED_BADGE_STATS).collect()
}

#[cfg(test)]
mod tests {
    use super::{*, super::progression};

    const M4A1: &str = "6ACD23B05EDFC6A500033109DC46488C";

    fn id(guid: &str) -> Id { Id::from_guid(guid).unwrap() }
    fn load() { crate::content::get(); }
    fn shot(victim: usize, now: u64) -> Kill {
        Kill { now, weapon: id(M4A1), victim, alive: true, health: 100., part: Some(TargetPart::Body), range: Some(12.), streak: 1,
            attachments: Some(2), ..Kill::default() }
    }
    fn value(badges: &Badges, stat: &str) -> u32 { badges.bests.get(stat).or_else(|| badges.counts.get(stat)).copied().unwrap_or(0) }

    #[test]
    fn every_badge_has_a_counter() {
        let tracked: HashSet<Id> = tracked().into_iter().map(id).collect();
        let missing: Vec<_> = progression::badge_stats().filter(|stat| !tracked.contains(stat)).map(Id::to_guid).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn a_plain_kill_earns_none_of_the_special_ones() {
        load();
        let mut badges = Badges::default();
        badges.kill(&shot(2, 1_000), &[2, 3, 4]);
        assert!(badges.counts.is_empty() && badges.bests.is_empty(), "{badges:?}");
    }

    #[test]
    fn weapon_and_position_decide_a_kills_badges() {
        load();
        let mut badges = Badges::default();
        badges.kill(&Kill { part: Some(TargetPart::LowerLegs), range: Some(4.), attachments: Some(5), airborne: true, sliding: true, health: 20.,
            feet: [0., 4., 0.], hit_by_victim_at: Some(500), blinded: true, victim_blinded: true, smoke: true, through_cover: true, ..shot(2, 1_000) }, &[]);
        badges.kill(&Kill { attachments: Some(0), ..shot(2, 20_000) }, &[]);
        for stat in [stat::LEG_UP, stat::OWIE, stat::LOADED_OUT, stat::ALL_NATURAL, stat::LEAP_FROG, stat::ON_THE_ROCKS, stat::THIN_SKIN,
            stat::HIGH_GROUND, stat::QUICK_FLIP, stat::SIXTH_SENSE, stat::HIGH_BEAM, stat::SMOKE_ALARMIST, stat::JUST_PASSING_THROUGH] {
            assert_eq!(value(&badges, stat), 1, "{stat}");
        }
    }

    #[test]
    fn revenge_counts_once_and_the_same_weapon_mirrors() {
        load();
        let mut badges = Badges::default();
        badges.died(Some((2, id(M4A1))));
        badges.kill(&shot(3, 1_000), &[]);
        assert_eq!(value(&badges, stat::SALTY), 0);
        badges.kill(&shot(2, 20_000), &[]);
        badges.kill(&shot(2, 40_000), &[]);
        assert_eq!((value(&badges, stat::SALTY), value(&badges, stat::MONKEY_SEE)), (1, 1));
    }

    #[test]
    fn lives_clips_and_quick_kills_build_up_and_reset() {
        load();
        let mut badges = Badges::default();
        let headshot = |victim, now| Kill { part: Some(TargetPart::Head), ..shot(victim, now) };
        badges.observe(0, 1, Some((id(M4A1), 30)), [0.; 3], false);
        badges.kill(&headshot(2, 1_000), &[2, 3, 4]);
        badges.kill(&headshot(3, 3_000), &[2, 3, 4]);
        assert_eq!(stat::BONE_COLLECTOR.map(|stat| value(&badges, stat)), [1, 0, 0]);
        badges.observe(3_500, 1, Some((id(M4A1), 30)), [0.; 3], false);
        assert_eq!(badges.clip_kills, 2, "holding the same rounds is no reload");
        badges.observe(3_600, 1, Some((id(M4A1), 12)), [0.; 3], false);
        badges.observe(5_000, 1, Some((id(M4A1), 30)), [0.; 3], false);
        badges.kill(&headshot(4, 9_000), &[2, 3, 4]);
        assert_eq!((value(&badges, stat::AMMO_SAVER), value(&badges, stat::INFESTATION)), (0, 1));
        badges.kill(&headshot(4, 19_000), &[]);
        badges.observe(20_000, 2, None, [0.; 3], false);
        badges.kill(&headshot(4, 30_000), &[]);
        assert_eq!(value(&badges, stat::CONCENTRATOR), 0, "the fifth headshot was in another life");
        for now in [40_000, 50_000, 60_000, 70_000] { badges.kill(&headshot(4, now), &[]); }
        assert_eq!((value(&badges, stat::CONCENTRATOR), value(&badges, stat::AMMO_SAVER)), (1, 1));
    }

    #[test]
    fn crouching_over_a_fallen_enemy_counts_presses_nearby() {
        load();
        let mut badges = Badges::default();
        badges.kill(&shot(2, 1_000), &[]);
        let mut press = |now, feet| { badges.observe(now, 0, None, feet, true); badges.observe(now + 50, 0, None, feet, false); value(&badges, stat::STEEP_CHALLENGE) };
        assert_eq!(press(1_500, [9., 0., 0.]), 0);
        assert_eq!([press(2_000, [1., 0., 0.]), press(2_200, [1., 0., 0.]), press(2_400, [1., 0., 0.])], [0, 0, 1]);
    }

    #[test]
    fn faction_badges_need_the_faction_and_its_ability() {
        load();
        let kill = |badges: &mut Badges, faction, weapon: &str, victim, now, melee| badges.kill(&Kill { faction: Some(faction), weapon: id(weapon),
            melee, range: None, attachments: None, ..shot(victim, now) }, &[]);
        let mut badges = Badges::default();
        kill(&mut badges, 0, skill_item::DRONE_STRIKE, 2, 1_000, false);
        kill(&mut badges, 0, skill_item::DRONE_STRIKE, 3, 2_000, false);
        assert_eq!(stat::THIS_IS_FINE.map(|stat| value(&badges, stat)), [1, 1, 0]);
        kill(&mut badges, 8, skill_item::BLITZ_SHIELD, 2, 3_000, true);
        kill(&mut badges, 8, skill_item::BLITZ_SHIELD, 2, 90_000, true);
        assert_eq!(value(&badges, stat::NO_SHADE), 2);
        kill(&mut badges, 12, skill_item::SPIDERBOT, 2, 91_000, false);
        assert_eq!(value(&badges, stat::BACK_AT_YA), 0, "their own device");
        kill(&mut badges, 12, skill_item::TURRET, 2, 92_000, false);
        assert_eq!((value(&badges, stat::BACK_AT_YA), value(&badges, stat::BIG_BUDDY)), (1, 0));
        let lockout = crate::content::get().faction(12).unwrap().ultimate;
        for victim in [2, 3, 4] { badges.swept(100_000, victim, lockout); }
        assert_eq!((value(&badges, stat::EMP_PHONE_HOME), value(&badges, stat::BLACKOUT)), (3, 1));
        let (flamethrower, amount) = (crate::content::get().faction(0).unwrap().ultimate, 40);
        badges.damaged(Some(0), flamethrower, false, amount);
        badges.damaged(Some(0), id(M4A1), false, amount);
        assert_eq!(value(&badges, stat::CLEANING_HOUSE), amount);
    }

    #[test]
    fn healing_counts_teammates_per_use_and_per_match() {
        let mut badges = Badges::default();
        let ability = Some(progression::challenge_stat::BIOVIDA_HEALING);
        for (now, patient) in [(0, 2), (100, 2), (200, 3), (5_000, 4), (30_000, 2)] { badges.healed(now, Some(7), patient, ability, 5); }
        badges.healed(31_000, Some(7), 2, None, 25);
        assert_eq!([stat::HEALTHY_SNACK, stat::VITAL_SIGNS, stat::HOUSECALL].map(|stat| value(&badges, stat)), [3, 4, 25]);
    }

    #[test]
    fn the_end_of_a_match_judges_the_whole_of_it() {
        let mut badges = Badges::default();
        badges.finish(Finish { kills: 19, objective_seconds: 59, contesting_seconds: 29, won: true, scores: [250, 200], score_limit: 250, ..Finish::default() });
        assert!(badges.bests.is_empty());
        badges.finish(Finish { kills: 20, objective_seconds: 60, contesting_seconds: 30, top_objective_score: true, won: true, scores: [250, 240], score_limit: 250 });
        for stat in [stat::SHOWBOATER, stat::VIBING, stat::DIRTY_JOB, stat::SPACE_COMMANDER, stat::HIGH_ROLLER] { assert_eq!(value(&badges, stat), 1); }
    }
}
