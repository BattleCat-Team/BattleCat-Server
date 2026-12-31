//! Where a dead match player returns: the game's spawn presets (`pvpspawnsettings.juice`) and sector settings
//! (`mapmodesettings`), chosen as in xd-server by bodnjenie (https://github.com/Xdefiant-Randoms/xd-server).

use super::instance::distance;
use super::team::Team;
use crate::build::{Curve, RespawnPreset, SectorRule};
use crate::content::Spawn;

/// Extra cost of a point near a living enemy when no sector is safe (a server rule, not in the client data):
/// within 20 m it outweighs an enemy's line of sight, which costs the same at any range.
const CLOSE_ENEMY_PENALTY: &[(f32, f32)] = &[(0., -2000.), (10., -1200.), (20., -600.), (30., 0.)];

/// How far from every living enemy a respawn stays where the map allows it, so that a fight is some seconds away
/// (a server rule, not in the client data). The presets alone let a held point and a teammate outweigh an enemy
/// 20 m away. Without a point this far, the next distance counts.
const CLEARANCE: &[f32] = &[40., 30., 20.];

/// What the presets weigh a spawn point by.
pub struct Scene<'a> {
    pub team: Team,
    /// Feet and heading of the living enemies.
    pub enemies: Vec<([f32; 3], f32)>,
    pub allies: Vec<[f32; 3]>,
    /// Where teammates died, and how long ago in milliseconds.
    pub ally_deaths: Vec<([f32; 3], u64)>,
    /// Domination's points and their owners.
    pub points: Vec<([f32; 3], Option<Team>)>,
    /// Occupy's shown hills, and whether each is open.
    pub hills: Vec<([f32; 3], bool)>,
    /// Whether a soldier at the first position sees one at the second.
    pub sees: &'a dyn Fn([f32; 3], [f32; 3]) -> bool,
    /// Seconds since somebody respawned at this position.
    pub since_used: &'a dyn Fn([f32; 3]) -> Option<f32>,
}

pub struct Choice {
    pub spawn: Spawn,
    pub weight: f32,
    /// The point is in a sector that counts as safe.
    pub safe: bool,
    /// The distance every living enemy is kept at; none when the map had no such point.
    pub clearance: Option<f32>,
}

/// Picks one of the safe sectors by their weights and takes its best point; without a safe sector, the best point of all.
/// Points clear of the enemy come first.
pub fn choose(preset: &RespawnPreset, sectors: &[(&[Spawn], SectorRule)], scene: &Scene, random: impl Fn(usize) -> usize) -> Choice {
    let weighed: Vec<(Vec<(Spawn, f32)>, SectorRule)> = sectors.iter().map(|&(points, rule)|
        (points.iter().map(|&spawn| (spawn, weigh(preset, spawn.position, scene))).collect(), rule)).collect();
    let keeps = |spawn: Spawn, range: f32| nearest(spawn.position, scene.enemies.iter().map(|enemy| enemy.0)).is_none_or(|d| d >= range);
    let clearance = CLEARANCE.iter().copied().find(|&range| weighed.iter().any(|(points, _)| points.iter().any(|&(spawn, _)| keeps(spawn, range))));
    let clear = |point: &(Spawn, f32)| clearance.is_none_or(|range| keeps(point.0, range));
    let safe: Vec<_> = weighed.iter().filter(|(points, rule)| {
        let hazards = points.iter().filter(|(_, weight)| *weight < preset.safe_weight).count();
        // A few sectors have no more points than their limit, so they would stay safe with an enemy in sight of each point.
        rule.weight > 0 && hazards <= rule.unsafe_points && (hazards < points.len() || preset.enemy.is_empty()) && points.iter().any(clear)
    }).collect();
    let mut draw = random(safe.iter().map(|(_, rule)| rule.weight).sum::<usize>().max(1));
    for (points, rule) in safe {
        if draw < rule.weight {
            let (spawn, weight) = best(points.iter().copied().filter(clear), &random);
            return Choice { spawn, weight, safe: true, clearance };
        }
        draw -= rule.weight;
    }
    let (spawn, weight) = best(weighed.iter().flat_map(|(points, _)| points).filter(|&point| clear(point)).map(|&(spawn, weight)|
        (spawn, weight + nearest(spawn.position, scene.enemies.iter().map(|enemy| enemy.0)).map_or(0., |d| eval_curve(d, CLOSE_ENEMY_PENALTY)))), &random);
    Choice { spawn, weight, safe: false, clearance }
}

/// The point with the highest weight, or one of them.
fn best(points: impl Iterator<Item = (Spawn, f32)>, random: impl Fn(usize) -> usize) -> (Spawn, f32) {
    let mut top: Vec<(Spawn, f32)> = Vec::new();
    for point in points {
        if top.first().is_some_and(|best| point.1 > best.1) { top.clear(); }
        if top.first().is_none_or(|best| point.1 == best.1) { top.push(point); }
    }
    top[random(top.len())]
}

fn weigh(preset: &RespawnPreset, at: [f32; 3], scene: &Scene) -> f32 {
    let by_nearest = |curve: &Curve, others: &mut dyn Iterator<Item = [f32; 3]>|
        if curve.is_empty() { 0. } else { nearest(at, others).map_or(0., |d| eval_curve(d, curve)) };
    let enemies = || scene.enemies.iter().map(|enemy| enemy.0);
    let points = |held: fn(Option<Team>, Team) -> bool| scene.points.iter().filter(move |point| held(point.1, scene.team)).map(|point| point.0);
    let hills = |open: bool| scene.hills.iter().filter(move |hill| hill.1 == open).map(|hill| hill.0);
    let mut weight = by_nearest(&preset.enemy, &mut enemies())
        + by_nearest(&preset.ally, &mut scene.allies.iter().copied())
        + by_nearest(&preset.agent, &mut enemies().chain(scene.allies.iter().copied()))
        + by_nearest(&preset.enemy_point, &mut points(|owner, team| owner.is_some_and(|owner| owner != team)))
        + by_nearest(&preset.ally_point, &mut points(|owner, team| owner == Some(team)))
        + by_nearest(&preset.neutral_point, &mut points(|owner, _| owner.is_none()))
        + by_nearest(&preset.active_hill, &mut hills(true))
        + by_nearest(&preset.locked_hill, &mut hills(false))
        + (scene.since_used)(at).map_or(0., |seconds| eval_curve(seconds, &preset.since_used));
    if let Some(sight) = &preset.sight {
        if scene.enemies.iter().any(|&(enemy, _)| distance(enemy, at) <= sight.range && (scene.sees)(enemy, at)) { weight += sight.weight; }
        weight += scene.enemies.iter().filter(|&&(enemy, heading)| faces(enemy, heading, at, sight.cone_angle))
            .map(|&(enemy, _)| distance(enemy, at)).filter(|&d| d <= sight.cone_range)
            .map(|d| eval_curve(d, &sight.cone)).fold(0., f32::min);
    }
    if let Some(death) = &preset.ally_death
        && scene.ally_deaths.iter().any(|&(place, age)| age <= death.age_ms && distance(place, at) <= death.distance) {
        weight += death.weight;
    }
    weight
}

fn nearest(at: [f32; 3], others: impl Iterator<Item = [f32; 3]>) -> Option<f32> {
    others.map(|other| distance(at, other)).min_by(f32::total_cmp)
}

/// Whether `target` is within a cone of `angle` degrees around the heading.
fn faces(from: [f32; 3], heading: f32, target: [f32; 3], angle: f32) -> bool {
    let towards = (target[0] - from[0]).atan2(target[2] - from[2]);
    let turn = (towards - heading + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    turn.abs() <= angle.to_radians() / 2.
}

/// Linear interpolation on sorted `(x, y)` knots, flat outside them; two knots at one x are a step. 0 without knots.
fn eval_curve(x: f32, knots: &[(f32, f32)]) -> f32 {
    let after = knots.partition_point(|knot| knot.0 < x);
    match (after.checked_sub(1).map(|before| knots[before]), knots.get(after)) {
        (Some((x0, y0)), Some(&(x1, y1))) => y0 + (y1 - y0) * (x - x0) / (x1 - x0),
        (Some((_, y)), None) | (None, Some(&(_, y))) => y,
        (None, None) => 0.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::team::Team::{Alpha, Bravo};

    fn preset(name: &str) -> &'static RespawnPreset { &crate::build::season3().matchmaking.respawn_presets[name] }

    fn scene<'a>(enemies: &[[f32; 3]]) -> Scene<'a> {
        Scene { team: Alpha, enemies: enemies.iter().map(|&at| (at, std::f32::consts::PI)).collect(), allies: Vec::new(), ally_deaths: Vec::new(),
            points: Vec::new(), hills: Vec::new(), sees: &|_, _| false, since_used: &|_| None }
    }

    fn row(xs: &[f32]) -> Vec<Spawn> { xs.iter().map(|&x| Spawn { position: [x, 0., 0.], angle: 0. }).collect() }

    const RULE: SectorRule = SectorRule { weight: 10, unsafe_points: 1 };

    #[test]
    fn curves_step_and_stay_flat_outside_their_knots() {
        let curve = [(0., -25.), (3.5, -25.), (3.5, 20.), (30., 20.), (70., 0.)];
        assert_eq!([-1., 3.5, 3.6, 50., 99.].map(|x| eval_curve(x, &curve)), [-25., -25., 20., 10., 0.]);
        assert_eq!(eval_curve(5., &[]), 0.);
    }

    #[test]
    fn only_the_nearest_enemy_ally_and_point_count() {
        // Small_DEF: 20 m from an enemy costs 70, and an ally up to 20 m away gives 50.
        let mut scene = scene(&[[20., 0., 0.], [0., 0., 21.], [0., 0., 22.]]);
        assert_eq!(weigh(preset("Small_DEF"), [0.; 3], &scene), -70.);
        scene.allies = vec![[0., 0., 10.], [0., 0., 12.]];
        assert_eq!(weigh(preset("Small_DEF"), [0.; 3], &scene), -20.);
        // Small_DOM: 80 near an own point, -80 near an enemy one, however many there are.
        let mut held = self::scene(&[]);
        held.points = vec![([10., 0., 0.], Some(Alpha)), ([20., 0., 0.], Some(Alpha))];
        assert_eq!(weigh(preset("Small_DOM"), [0.; 3], &held), 80.);
        held.points.push(([5., 0., 0.], Some(Bravo)));
        assert_eq!(weigh(preset("Small_DOM"), [0.; 3], &held), 0.);
    }

    #[test]
    fn occupy_draws_respawns_to_the_open_hill_and_away_from_the_next() {
        let mut scene = scene(&[]);
        scene.hills = vec![([10., 0., 0.], true), ([-5., 0., 0.], false)];
        assert_eq!(weigh(preset("Small_HDP"), [0.; 3], &scene), 60.);
    }

    #[test]
    fn sectors_with_too_many_unsafe_points_are_left_out() {
        // Every point within 50 m of the enemy is unsafe, so the left sector is above its limit.
        let (left, right) = (row(&[0., 10., 20.]), row(&[30., 80., 100.]));
        let scene = scene(&[[0., 0., 0.]]);
        for draw in 0..10 {
            let choice = choose(preset("Small_DEF"), &[(&left, RULE), (&right, RULE)], &scene, |n| draw % n);
            assert!(choice.safe && choice.spawn.position[0] >= 80., "{:?}", choice.spawn);
        }
    }

    #[test]
    fn safe_sectors_are_drawn_by_weight() {
        let (left, right) = (row(&[0.]), row(&[100.]));
        let rules = [(&left[..], SectorRule { weight: 20, unsafe_points: 1 }), (&right[..], RULE)];
        let lefts = (0..30).filter(|&draw| choose(preset("Small_DEF"), &rules, &scene(&[]), |n| draw % n).spawn.position[0] == 0.).count();
        assert_eq!(lefts, 20);
    }

    #[test]
    fn without_a_safe_sector_a_point_beside_a_hidden_enemy_is_the_last_resort() {
        let near = row(&[2., 28.]);
        let mut scene = scene(&[[0., 0., 0.]]);
        scene.sees = &|_, at| at[0] > 20.;
        let choice = choose(preset("Small_DEF"), &[(&near, RULE)], &scene, |_| 0);
        assert_eq!((choice.spawn.position[0], choice.safe), (28., false));
    }

    #[test]
    fn a_held_point_and_a_teammate_do_not_draw_a_respawn_beside_an_enemy() {
        // By the preset alone 25 m from the enemy (+45) beats the far point (-20).
        let points = row(&[25., 100.]);
        let mut scene = scene(&[[0., 0., 0.]]);
        scene.allies = vec![[25., 0., 5.]];
        scene.points = vec![([25., 0., 0.], Some(Alpha)), ([200., 0., 0.], Some(Bravo))];
        let choice = choose(preset("Small_DOM"), &[(&points, RULE)], &scene, |_| 0);
        assert_eq!((choice.spawn.position[0], choice.clearance), (100., Some(40.)));
    }

    #[test]
    fn escort_only_alternates_its_points() {
        let points = row(&[0., 10., 20.]);
        let mut scene = scene(&[[1., 0., 0.]]);
        scene.sees = &|_, _| true;
        scene.since_used = &|at| (at[0] != 10.).then_some(5.);
        let choice = choose(preset("Linear_ESC"), &[(&points, SectorRule { weight: 1000, unsafe_points: 1000 })], &scene, |_| 0);
        assert_eq!((choice.spawn.position[0], choice.safe), (10., true));
    }
}
