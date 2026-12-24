//! Hot Shot (`scr_pvp_gm_012`, `GameMode_012`): a killed soldier drops bounties (`GM_012_Token`) where they fell.
//!
//! An enemy bounty scores `bounty_value` for the collector's team; a teammate's bounty can be picked up to deny it,
//! which scores nothing. The points a soldier collects in one life count toward the Hot Shot
//! (`GameMode_100_TotalTagPickedup`): while nobody is the Hot Shot, the soldier holding the most, at least
//! `hot_shot_streak`, becomes it (`SetHighValueTarget`). The Hot Shot's pickups score `hot_shot_multiplier` times as
//! much, the Hot Shot drops `hot_shot_bounties` instead of `player_bounties`, and keeps the role until death or leaving.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::build::{Build, HotShotRules, PowerUpPlace};
use crate::wire::{Id, IdTable, Writer};
use super::power_ups::PowerUps;
use super::team::Team;
use super::world::LOCAL_PLAYER;

/// A living soldier whose feet come this close to a bounty collects it (server policy; the native collection volume
/// is server-side).
const PICKUP_RADIUS: f32 = 1.5;
const PICKUP_HEIGHT: f32 = 2.;
/// Spacing of the bounties one soldier drops (server policy).
const SPREAD: f32 = 1.;
/// `ScoreData HighValueTarget.myInterval`: the Hot Shot scores once per interval.
const CROWN_INTERVAL: Duration = Duration::from_secs(5);
/// `scr_pvp_gm_012_inworldspawning` collects a lum within this distance.
const LUM_RADIUS: f32 = 1.;
/// `PvPGameModeTeams` of a lum's source.
const NO_TEAM: i32 = 12;
/// Session-scoped bounty props.
const FIRST_BOUNTY: u64 = 0xB_0000_0000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounty {
    pub prop: Id,
    pub position: [f32; 3],
    /// The team of the soldier who dropped it; none for a lum, which scores for both teams.
    pub team: Option<Team>,
    /// The soldier's killer, who earns a pickup assist when a teammate of theirs collects it.
    killer: Option<usize>,
}

impl Bounty {
    /// How near a soldier must come to collect it.
    fn radius(&self) -> f32 { if self.team.is_some() { PICKUP_RADIUS } else { LUM_RADIUS } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pickup {
    /// An enemy bounty: the collector's team scores `points`.
    Secured { collector: usize, points: i32, assist: Option<usize> },
    /// An allied bounty, denied to the other team.
    Denied { collector: usize },
}

/// What one tick or event changed.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Lums that appeared.
    pub lums: Vec<Bounty>,
    pub collected: Vec<(Bounty, Pickup)>,
    pub score: [i32; 2],
    /// Soldiers whose collected points this life changed.
    pub held: Vec<(usize, i32)>,
    /// The soldier who became the Hot Shot.
    pub assigned: Option<usize>,
    /// The soldier now next in line, when that changed.
    pub on_deck: Option<usize>,
    /// The Hot Shot completed another `CROWN_INTERVAL`.
    pub crowned: Option<usize>,
    /// Whole seconds the active Hot Shot held the role this tick (`TimeAsHighValueTarget`).
    pub hvt_seconds: Option<(usize, i32)>,
}

/// A soldier's death or departure.
#[derive(Debug, Default, PartialEq)]
pub struct Drop {
    pub bounties: Vec<Bounty>,
    /// The soldier was the Hot Shot.
    pub defeated: bool,
    pub update: Update,
}

pub struct HotShot {
    rules: &'static HotShotRules,
    bounties: Vec<Bounty>,
    next_bounty: u64,
    /// Lum places without a lum, and when each gets one.
    empty_places: Vec<([f32; 3], Option<Instant>)>,
    pub power_ups: Option<PowerUps>,
    /// Points each soldier collected in their current life (`GameMode_100_TotalTagPickedup`).
    held: HashMap<usize, i32>,
    hot_shot: Option<(usize, Team)>,
    on_deck: Option<usize>,
    next_crown: Option<Instant>,
    /// Last tick when the active Hot Shot's HVT time was tallied, plus sub-second remainder.
    hvt_since: Option<Instant>,
    hvt_remainder: Duration,
    /// Streak overtime: nobody new becomes the Hot Shot or goes on deck (`IsInOvertime`).
    overtime: bool,
}

impl HotShot {
    pub fn new(rules: &'static HotShotRules, lums: &[[f32; 3]], power_ups: &'static [PowerUpPlace]) -> Self {
        let empty_places = if rules.lums.is_some() { lums.iter().map(|&place| (place, None)).collect() } else { Vec::new() };
        Self { rules, bounties: Vec::new(), next_bounty: 0, empty_places,
            power_ups: rules.lums.as_ref().and_then(|lums| lums.power_ups.as_ref()).map(|rules| PowerUps::new(rules, power_ups)), held: HashMap::new(), hot_shot: None, on_deck: None, next_crown: None,
            hvt_since: None, hvt_remainder: Duration::ZERO, overtime: false }
    }

    pub fn rules(&self) -> &'static HotShotRules { self.rules }

    pub fn bounties(&self) -> &[Bounty] { &self.bounties }

    /// Where bots go: every bounty, to collect or deny it.
    pub fn pickups(&self) -> Vec<super::bots::Pickup> {
        self.bounties.iter().map(|bounty| super::bots::Pickup { spot: bounty.position, radius: bounty.radius(), dropped: bounty.team.is_some() })
            .collect()
    }

    /// Lets the bounties a soldier just dropped fall to the ground: one who died in a jump leaves them out of reach.
    pub fn settle(&mut self, dropped: &mut [Bounty], floor: impl Fn([f32; 3]) -> Option<[f32; 3]>) {
        for bounty in dropped {
            let Some(ground) = floor(bounty.position) else { continue };
            bounty.position = ground;
            if let Some(kept) = self.bounties.iter_mut().find(|kept| kept.prop == bounty.prop) { kept.position = ground; }
        }
    }

    pub fn hot_shot(&self) -> Option<(usize, Team)> { self.hot_shot }

    /// An expired match goes on while the Hot Shot's team does not lead (`scr_pvp_gm_012` "Stop Overtime Streak");
    /// the Hot Shot's death or their team taking the lead ends it.
    pub fn holds_overtime(&self, scores: [i32; 2]) -> bool {
        self.hot_shot.is_some_and(|(_, team)| scores[team as usize] <= scores[team.opponent() as usize])
    }

    pub fn in_overtime(&self) -> bool { self.overtime }

    pub fn start_overtime(&mut self) {
        self.overtime = true;
    }

    /// Every soldier's collected points this life.
    pub fn held_counts(&self) -> Vec<(usize, i32)> {
        self.held.iter().map(|(&conn, &held)| (conn, held)).collect()
    }

    pub fn held(&self, conn: usize) -> i32 {
        self.held.get(&conn).copied().unwrap_or(0)
    }

    /// Collects the bounties that living soldiers (connection, team, feet) reach, in drop order; the nearest soldier
    /// takes each. `scores` decides a tie for the Hot Shot.
    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])], scores: [i32; 2]) -> Update {
        let mut update = Update { lums: self.grow_lums(now), ..Update::default() };
        let mut index = 0;
        while index < self.bounties.len() {
            let bounty = self.bounties[index];
            let collector = soldiers.iter().filter(|&&(_, _, feet)| reaches(feet, bounty.position, bounty.radius()))
                .min_by(|a, b| horizontal(a.2, bounty.position).total_cmp(&horizontal(b.2, bounty.position)));
            let Some(&(conn, team, _)) = collector else { index += 1; continue };
            self.bounties.remove(index);
            let lums = self.rules.lums.as_ref();
            if let Some(lums) = lums.filter(|_| bounty.team.is_none()) {
                self.empty_places.push((bounty.position, Some(now + Duration::from_millis(lums.respawn_ms))));
            }
            // Without denials, a bounty scores for whoever collects it, the dropping team included.
            let pickup = if bounty.team == Some(team) && self.rules.denials {
                Pickup::Denied { collector: conn }
            } else {
                // With lums, only they count more for the Hot Shot (`HotShot_OnlyApplyMultiplierOnSpecificTokenType`).
                let multiplied = lums.is_none() || bounty.team.is_none();
                let multiplier = if multiplied && self.hot_shot.is_some_and(|(hot_shot, _)| hot_shot == conn) { self.rules.hot_shot_multiplier } else { 1 };
                let points = self.value(&bounty) * multiplier;
                update.score[team as usize] += points;
                // `scr_pvp_gm_012` adds the bounty's value times the multiplier; the HUD shows the change.
                let held = self.held.entry(conn).or_default();
                *held += points;
                update.held.retain(|&(known, _)| known != conn);
                update.held.push((conn, *held));
                // The killer of an enemy is on the collector's team; nobody assists a team with its own lum.
                Pickup::Secured { collector: conn, points, assist: bounty.killer.filter(|&killer| killer != conn && bounty.team != Some(team)) }
            };
            update.collected.push((bounty, pickup));
            if matches!(pickup, Pickup::Secured { .. }) { self.reassess(now, soldiers, scores, &mut update); }
        }
        if let Some((hot_shot, _)) = self.hot_shot {
            let elapsed = self.hvt_since.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
            self.hvt_remainder += elapsed;
            let whole = self.hvt_remainder.as_secs() as i32;
            if whole > 0 {
                self.hvt_remainder -= Duration::from_secs(whole as u64);
                update.hvt_seconds = Some((hot_shot, whole));
            }
        }
        if let (Some((hot_shot, _)), Some(next)) = (self.hot_shot, self.next_crown) && now >= next {
            self.next_crown = Some(next + CROWN_INTERVAL);
            update.crowned = Some(hot_shot);
        }
        update
    }

    /// Puts a lum on every place whose time has come.
    fn grow_lums(&mut self, now: Instant) -> Vec<Bounty> {
        let mut lums = Vec::new();
        self.empty_places.retain(|&(position, due)| {
            if due.is_some_and(|due| now < due) { return true; }
            lums.push(Bounty { prop: bounty_prop(&mut self.next_bounty), position, team: None, killer: None });
            false
        });
        self.bounties.extend_from_slice(&lums);
        lums
    }

    fn value(&self, bounty: &Bounty) -> i32 {
        self.rules.lums.as_ref().filter(|_| bounty.team.is_none()).map_or(self.rules.bounty_value, |lums| lums.value)
    }

    /// `victim` of `team` died at `feet`, killed by `killer`: they drop their bounties and their held count resets.
    /// `soldiers` are those still alive, for the next Hot Shot.
    pub fn died(&mut self, now: Instant, victim: usize, team: Team, feet: [f32; 3], killer: Option<usize>,
        soldiers: &[(usize, Team, [f32; 3])], scores: [i32; 2]) -> Drop {
        let defeated = self.hot_shot.is_some_and(|(hot_shot, _)| hot_shot == victim);
        let count = if defeated { self.rules.hot_shot_bounties } else { self.rules.player_bounties };
        let bounties: Vec<Bounty> = (0..count).map(|index| {
            let position = spread(feet, index, count);
            Bounty { prop: bounty_prop(&mut self.next_bounty), position, team: Some(team), killer }
        }).collect();
        self.bounties.extend_from_slice(&bounties);
        let held = self.held.remove(&victim).is_some_and(|held| held != 0);
        let mut drop = self.left(now, victim, soldiers, scores);
        if held { drop.update.held.push((victim, 0)); }
        Drop { bounties, ..drop }
    }

    /// A soldier who leaves stops counting; a Hot Shot who leaves loses the role.
    pub fn left(&mut self, now: Instant, conn: usize, soldiers: &[(usize, Team, [f32; 3])], scores: [i32; 2]) -> Drop {
        let defeated = self.hot_shot.is_some_and(|(hot_shot, _)| hot_shot == conn);
        self.held.remove(&conn);
        if self.on_deck == Some(conn) { self.on_deck = None; }
        if defeated {
            self.hot_shot = None;
            self.next_crown = None;
            self.hvt_since = None;
            self.hvt_remainder = Duration::ZERO;
        }
        let mut update = Update::default();
        self.reassess(now, soldiers, scores, &mut update);
        Drop { bounties: Vec::new(), defeated, update }
    }

    /// Without a Hot Shot, the soldier holding the most bounties, at least the streak, becomes it; a tie goes to the
    /// trailing team. With one, the soldier next in line is on deck.
    fn reassess(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])], scores: [i32; 2], update: &mut Update) {
        if self.overtime { return; }
        let candidates = |exclude: Option<usize>| {
            let eligible: Vec<(usize, Team, i32)> = soldiers.iter().filter(|&&(conn, _, _)| Some(conn) != exclude)
                .map(|&(conn, team, _)| (conn, team, self.held(conn))).filter(|&(_, _, held)| held >= self.rules.hot_shot_streak).collect();
            let most = eligible.iter().map(|&(_, _, held)| held).max()?;
            let leaders: Vec<_> = eligible.into_iter().filter(|&(_, _, held)| held == most).collect();
            let trailing = (scores[0] != scores[1]).then(|| if scores[0] < scores[1] { Team::Alpha } else { Team::Bravo });
            leaders.iter().find(|&&(_, team, _)| Some(team) == trailing).or(leaders.first()).map(|&(conn, team, _)| (conn, team))
        };
        match self.hot_shot {
            None => if let Some(chosen) = candidates(None) {
                self.hot_shot = Some(chosen);
                self.next_crown = Some(now + CROWN_INTERVAL);
                self.hvt_since = Some(now);
                self.hvt_remainder = Duration::ZERO;
                if self.on_deck == Some(chosen.0) { self.on_deck = None; }
                update.assigned = Some(chosen.0);
            },
            Some((hot_shot, _)) => {
                let next = candidates(Some(hot_shot)).map(|(conn, _)| conn);
                if next != self.on_deck {
                    self.on_deck = next;
                    update.on_deck = next;
                }
            }
        }
    }

    /// The bounties as script props, as collectable game-mode props that last `seconds_left`, the match's time left,
    /// and with the value and source team their prop graph reads.
    pub fn show(&self, build: &Build, bounties: &[Bounty], seconds_left: u32, ids: &mut IdTable) -> Vec<u8> {
        use super::events::{metadata_sync, MetaValue};
        if bounties.is_empty() { return Vec::new(); }
        let props: Vec<Id> = bounties.iter().map(|bounty| bounty.prop).collect();
        let mut frames = super::events::announce(build, ids, &props);
        let (lums, dropped): (Vec<&Bounty>, Vec<&Bounty>) = bounties.iter().partition(|bounty| bounty.team.is_none());
        for (bounties, prop) in [(dropped, Some(&self.rules.bounty_prop)), (lums, self.rules.lums.as_ref().map(|lums| &lums.prop))] {
            let Some(prop) = prop.filter(|_| !bounties.is_empty()) else { continue };
            let spawns: Vec<(Id, [f32; 3])> = bounties.iter().map(|bounty| (bounty.prop, bounty.position)).collect();
            frames.extend(super::trophy::spawn_props(build, prop, &spawns, ids));
        }
        frames.extend(super::trophy::dynamic_props(build, &props, true, seconds_left, ids));
        let metadata = self.rules.metadata;
        for bounty in bounties {
            frames.extend(metadata_sync(build, bounty.prop, &[(metadata.value, MetaValue::Int(self.value(bounty))),
                (metadata.source_team, MetaValue::Int(bounty.team.map_or(NO_TEAM, |team| team as i32)))], ids));
        }
        frames
    }

    pub fn hide(build: &Build, bounties: &[Bounty], ids: &IdTable) -> Vec<u8> {
        if bounties.is_empty() { return Vec::new(); }
        let props: Vec<Id> = bounties.iter().map(|bounty| bounty.prop).filter(|&prop| ids.index(prop).is_some()).collect();
        if props.is_empty() { return Vec::new(); }
        let mut frames = super::trophy::remove_props(build, &props, ids);
        frames.extend(super::trophy::dynamic_props(build, &props, false, 0, ids));
        frames
    }

    /// The Hot Shot as the mode's tracked entity (S3 489), which the minimap marks; none clears it. `agent` names the
    /// Hot Shot in the recipient's world.
    pub fn tracked(&self, build: &Build, ids: &IdTable, agent: impl Fn(usize) -> Option<Id>) -> Vec<u8> {
        tracked_soldier(build, ids, self.hot_shot.and_then(|(conn, team)| Some((agent(conn)?, team))))
    }
}

/// The mode's tracked entities (S3 489) with one soldier, or none.
pub(super) fn tracked_soldier(build: &Build, ids: &IdTable, soldier: Option<(Id, Team)>) -> Vec<u8> {
    let Some(opcode) = build.events.tracked_entities else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    match soldier {
        Some((entity, team)) => {
            w.uint(1);
            w.id(entity);
            w.int(team as i32);
            // `AddPvPTrackedEntityNode` with no radius or height, and no agents at it.
            w.float(0.);
            w.float(0.);
            w.uint(0);
            w.uint(0);
            w.uint(0);
        }
        None => w.uint(0),
    }
    w.into_message(opcode)
}

fn bounty_prop(next: &mut u64) -> Id {
    let prop = Id { low: FIRST_BOUNTY | (*next & 0xFFFF_FFFF), ..LOCAL_PLAYER };
    *next += 1;
    prop
}

fn reaches(feet: [f32; 3], bounty: [f32; 3], radius: f32) -> bool {
    horizontal(feet, bounty) <= radius && (feet[1] - bounty[1]).abs() <= PICKUP_HEIGHT
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// The first bounty lies at the feet, the others on a circle around them.
fn spread(feet: [f32; 3], index: usize, count: usize) -> [f32; 3] {
    if index == 0 { return feet; }
    let angle = std::f32::consts::TAU * (index - 1) as f32 / (count - 1) as f32;
    [feet[0] + SPREAD * angle.cos(), feet[1], feet[2] + SPREAD * angle.sin()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> &'static HotShotRules {
        crate::build::season3().matchmaking.modes.iter().find(|mode| mode.key == "hot-shot")
            .and_then(|mode| mode.rules.as_ref()?.hot_shot.as_ref()).expect("Hot Shot rules")
    }

    #[test]
    fn the_rules_follow_the_client_data() {
        let rules = rules();
        assert_eq!((rules.bounty_value, rules.hot_shot_multiplier, rules.player_bounties, rules.hot_shot_bounties,
            rules.hot_shot_streak, rules.denials), (1, 3, 1, 3, 3, true));
        assert_eq!(super::super::trophy::prop_spawn_type(&rules.bounty_prop) as i32, -1_857_983_798, "scr_pvp_gm_012's PropSpawnTypeId");
    }

    #[test]
    fn bounties_score_for_enemies_and_deny_for_allies() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        let alive = [(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [10., 0., 0.])];
        let drop = mode.died(now, 3, Team::Bravo, [0.5, 0., 0.], Some(1), &alive, [0, 0]);
        assert_eq!(drop.bounties.len(), 1);
        let update = mode.tick(now, &alive, [0, 0]);
        assert_eq!(update.collected[0].1, Pickup::Secured { collector: 1, points: 1, assist: None }, "the killer collects it");
        assert_eq!((update.score, update.held), ([1, 0], vec![(1, 1)]));

        mode.died(now, 4, Team::Bravo, [10., 0., 0.5], Some(1), &alive, [1, 0]);
        let update = mode.tick(now, &alive, [1, 0]);
        assert_eq!(update.collected[0].1, Pickup::Denied { collector: 2 }, "a teammate denies it");
        assert_eq!(update.score, [0, 0]);
        assert!(mode.bounties().is_empty());
    }

    #[test]
    fn lums_score_for_both_teams_and_grow_back() {
        let now = crate::game::time::now();
        let rules = crate::build::season3().matchmaking.modes.iter().find(|mode| mode.key == "lum-hunt")
            .and_then(|mode| mode.rules.as_ref()?.hot_shot.as_ref()).expect("Lum Hunt rules");
        let mut mode = HotShot::new(rules, &[[0.; 3], [30., 0., 0.], [60., 0., 0.]], &[]);
        let alive = [(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [30.5, 0., 0.])];
        let update = mode.tick(now, &alive, [0, 0]);
        assert_eq!((update.lums.len(), update.score, mode.bounties().len()), (3, [1, 1], 1));
        mode.died(now, 3, Team::Bravo, [0.; 3], Some(1), &alive, [1, 1]);
        assert_eq!(mode.tick(now, &alive, [1, 1]).score, [3, 0], "a soldier's lum");
        mode.held.insert(1, 5);
        mode.reassess(now, &alive, [4, 1], &mut Update::default());
        assert_eq!(mode.hot_shot(), Some((1, Team::Alpha)));
        mode.died(now, 3, Team::Bravo, [0.; 3], Some(1), &alive, [4, 1]);
        assert_eq!(mode.tick(now, &alive, [4, 1]).score, [3, 0], "the Hot Shot's multiplier leaves it alone");
        let later = now + Duration::from_secs(30);
        assert!(mode.tick(later - Duration::from_millis(1), &alive, [7, 1]).lums.is_empty());
        let update = mode.tick(later, &alive, [7, 1]);
        assert_eq!((update.lums.len(), update.score), (2, [3, 1]), "but triples the world's lums");
        mode.died(now, 3, Team::Bravo, [30.5, 0., 0.], Some(1), &alive, [10, 2]);
        let update = mode.tick(later, &alive, [10, 2]);
        assert_eq!(update.collected[0].1, Pickup::Secured { collector: 2, points: 3, assist: None }, "a team also collects its own lums");
        assert_eq!((update.score, mode.bounties().len()), ([0, 3], 1), "only the lum nobody stands at is left");
    }

    #[test]
    fn a_bounty_dropped_in_a_jump_falls_to_the_ground() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        let mut drop = mode.died(now, 3, Team::Bravo, [0., 5., 0.], Some(1), &[], [0, 0]);
        mode.settle(&mut drop.bounties, |at| Some([at[0], 2., at[2]]));
        assert_eq!((drop.bounties[0].position, mode.bounties()), ([0., 2., 0.], &drop.bounties[..]));
        assert_eq!(mode.tick(now, &[(1, Team::Alpha, [0., 2., 0.])], [0, 0]).score, [1, 0]);
        let mut drop = mode.died(now, 3, Team::Bravo, [0., 5., 0.], Some(1), &[], [0, 0]);
        mode.settle(&mut drop.bounties, |_| None);
        assert_eq!(mode.bounties()[0].position, [0., 5., 0.], "nothing below it");
    }

    #[test]
    fn a_teammate_collecting_a_kill_gives_the_killer_an_assist() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        let alive = [(1, Team::Alpha, [20., 0., 0.]), (5, Team::Alpha, [0.; 3])];
        mode.died(now, 3, Team::Bravo, [0.; 3], Some(1), &alive, [0, 0]);
        let update = mode.tick(now, &alive, [0, 0]);
        assert_eq!(update.collected[0].1, Pickup::Secured { collector: 5, points: 1, assist: Some(1) });
    }

    #[test]
    fn the_third_bounty_makes_the_hot_shot_who_scores_triple_and_drops_three() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        let alive = [(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [50., 0., 0.])];
        for round in 0..3 {
            mode.died(now, 3, Team::Bravo, [0.; 3], Some(1), &alive, [round, 0]);
            let update = mode.tick(now, &alive, [round, 0]);
            assert_eq!(update.assigned, (round == 2).then_some(1));
        }
        assert_eq!(mode.hot_shot(), Some((1, Team::Alpha)));
        mode.died(now, 3, Team::Bravo, [0.; 3], Some(1), &alive, [3, 0]);
        let update = mode.tick(now, &alive, [3, 0]);
        assert_eq!((update.score, update.held), ([3, 0], vec![(1, 6)]), "the Hot Shot's pickup counts its tripled value");
        assert_eq!(mode.tick(now + CROWN_INTERVAL, &alive, [6, 0]).crowned, Some(1));

        let drop = mode.died(now, 1, Team::Alpha, [0.; 3], Some(2), &alive[1..], [6, 0]);
        assert!(drop.defeated);
        assert_eq!((drop.bounties.len(), drop.update.held.clone()), (3, vec![(1, 0)]));
        assert_eq!(mode.hot_shot(), None);
        let update = mode.tick(now, &[(2, Team::Bravo, [0.; 3])], [6, 0]);
        assert_eq!((update.score, update.collected.len()), ([0, 3], 3), "each bounty is worth its value to a regular soldier");
    }

    #[test]
    fn overtime_holds_for_a_hot_shot_whose_team_does_not_lead_and_assigns_nobody_new() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        assert!(!mode.holds_overtime([0, 0]), "no Hot Shot");
        mode.held.extend([(1, 3), (2, 5)]);
        let alive = [(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [50., 0., 0.])];
        mode.reassess(now, &alive, [0, 0], &mut Update::default());
        assert_eq!(mode.hot_shot(), Some((2, Team::Bravo)));
        assert!(mode.holds_overtime([10, 10]) && mode.holds_overtime([10, 9]));
        assert!(!mode.holds_overtime([9, 10]), "the Hot Shot's team leads");
        mode.start_overtime();
        let drop = mode.died(now, 2, Team::Bravo, [50., 0., 0.], Some(1), &alive[..1], [10, 10]);
        assert!(drop.defeated && drop.update.assigned.is_none(), "no new Hot Shot in overtime");
        assert!(!mode.holds_overtime([10, 10]));
    }

    #[test]
    fn a_tie_for_hot_shot_goes_to_the_trailing_team() {
        let now = crate::game::time::now();
        let mut mode = HotShot::new(rules(), &[], &[]);
        mode.held.extend([(1, 3), (2, 3)]);
        let alive = [(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [50., 0., 0.])];
        let mut update = Update::default();
        mode.reassess(now, &alive, [10, 4], &mut update);
        assert_eq!(update.assigned, Some(2));
        let mut update = Update::default();
        mode.held.insert(1, 4);
        mode.reassess(now, &alive, [10, 4], &mut update);
        assert_eq!((update.assigned, update.on_deck), (None, Some(1)), "the Hot Shot keeps the role; the leader is on deck");
    }
}
