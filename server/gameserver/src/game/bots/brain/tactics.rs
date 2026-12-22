//! How a team's bots fight together: they remember where teammates just fell, watch the corners an enemy comes
//! around, fall back when a fight goes against them and come at an enemy from several sides. Each difficulty does so
//! in its own measure.

use super::*;

/// How much a difficulty makes of what its team knows.
pub(super) struct Habits {
    /// How much longer ground counts on which a teammate just fell.
    pub caution: f32,
    /// How long the bot waits for a teammate before it goes there.
    regroup_ms: u64,
    /// How long it keeps the last known place of an enemy in mind, seen by itself or a teammate.
    recall_ms: u64,
    /// How near such an enemy must be, in metres to walk, for the bot to advance with its weapon up.
    wary_range: f32,
    /// The share of its health below which it gives up a losing fight, and how likely.
    retreat_health: f32,
    retreat_chance: f32,
    /// How long it recovers in cover at most.
    recover_ms: u64,
    /// How many bots, itself included, it makes out of a push on one enemy.
    pushers: usize,
}

/// By difficulty: weak, medium, strong.
const HABITS: [Habits; 3] = [
    Habits { caution: 1.0, regroup_ms: 1400, recall_ms: 1500, wary_range: 10., retreat_health: 0.28, retreat_chance: 0.35, recover_ms: 4500, pushers: 2 },
    Habits { caution: 1.8, regroup_ms: 2400, recall_ms: 3000, wary_range: 16., retreat_health: 0.38, retreat_chance: 0.60, recover_ms: 5500, pushers: 2 },
    Habits { caution: 2.5, regroup_ms: 3200, recall_ms: 4500, wary_range: 22., retreat_health: 0.45, retreat_chance: 0.85, recover_ms: 6500, pushers: 3 },
];

/// Ground this near a fallen teammate is dangerous, for this long.
const DANGER_RADIUS: f32 = 10.;
const DANGER_MS: u64 = 15_000;
/// A bot stops this far before such ground, and goes on with a teammate this near.
const DANGER_LEAD: f32 = 13.;
const COMPANY: f32 = 11.;
/// A teammate this near may still come along.
const COMPANY_COMING: f32 = 55.;
const REGROUP_GAP_MS: u64 = 8_000;
/// Enemies known of within this range are worth watching for.
const WATCH_RANGE: f32 = 45.;
const WATCH_STEP: f32 = 1.2;
const WATCH_AHEAD: f32 = 18.;
const WATCH_REFRESH_MS: u64 = 200;
/// A bot closer to its enemy than this fights on: turning away costs more than it saves.
const RETREAT_MIN_RANGE: f32 = 5.;
const RETREAT_MAX_WALK: f32 = 15.;
const RETREAT_GAP_MS: u64 = 9000;
const RECOVERED: f32 = 0.9;
/// Teammates this near an enemy's last known place join a push on it.
const PUSH_RANGE: f32 = 32.;
pub(super) const PUSH_RADIUS: f32 = 8.;
const PUSH_MS: u64 = 3000;
/// Pushers come from at least this far apart, seen from the enemy, where the ground allows.
const PUSH_ANGLE: f32 = 55. * PI / 180.;

/// A soldier's death that its team remembers.
#[derive(Clone, Copy)]
struct Fallen {
    team: Team,
    position: [f32; 3],
    at: u64,
}

/// Where a bot comes at an enemy from.
#[derive(Clone, Copy)]
struct Push {
    team: Team,
    enemy: usize,
    from: [f32; 3],
    at: u64,
}

/// Where a team saw an enemy last, and when.
#[derive(Clone, Copy)]
struct Sighting {
    team: Team,
    enemy: usize,
    position: [f32; 3],
    at: u64,
}

/// What a match's teams know, on the clock the whole match shares: each soldier's own clock starts when it joins.
#[derive(Default)]
pub(super) struct Knowledge {
    pub clock: u64,
    living: std::collections::HashMap<usize, bool>,
    fallen: Vec<Fallen>,
    sightings: Vec<Sighting>,
    pushes: std::collections::HashMap<usize, Push>,
    /// The `Habits::caution` of the bot that plans now.
    pub caution: f32,
}

/// A bot on its way to cover, or recovering there.
#[derive(Clone, Copy)]
pub(super) struct Retreat {
    spot: [f32; 3],
    until: u64,
}

/// How often a bot used each tactic.
#[derive(Debug, Clone, Copy, Default)]
pub struct TacticCounts {
    pub regroups: u32,
    pub retreats: u32,
    pub pushes: u32,
}

impl Roam {
    /// Takes the match's time and its soldiers (connection, team, alive, position), and remembers who fell where.
    pub fn observe(&mut self, clock: u64, soldiers: impl Iterator<Item = (usize, Option<Team>, bool, [f32; 3])>) {
        let known = &mut self.known;
        known.clock = clock;
        for (conn, team, alive, position) in soldiers {
            if known.living.insert(conn, alive) == Some(true) && !alive && let Some(team) = team {
                known.fallen.push(Fallen { team, position, at: clock });
            }
        }
        known.fallen.retain(|fallen| clock < fallen.at + DANGER_MS);
        let living = &known.living;
        known.pushes.retain(|conn, push| clock < push.at + PUSH_MS && living.get(conn).copied().unwrap_or(true));
    }

    /// How dangerous the ground at `point` is to the planning bot's team: 1 where a teammate fell just now.
    pub(super) fn danger(&self, point: [f32; 3]) -> f32 {
        self.known.fallen.iter().filter(|fallen| Some(fallen.team) == self.side).map(|fallen| {
            let near = 1. - distance(fallen.position, point) / DANGER_RADIUS;
            let fresh = 1. - self.known.clock.saturating_sub(fallen.at) as f32 / DANGER_MS as f32;
            near.max(0.) * fresh.max(0.)
        }).sum::<f32>().min(2.)
    }

    /// What danger adds to the length of a way through `point` for the planning bot.
    pub(super) fn danger_cost(&self, point: [f32; 3]) -> f32 {
        if self.known.caution > 0. { self.known.caution * self.danger(point) } else { 0. }
    }

    fn sighted(&mut self, team: Team, enemy: usize, position: [f32; 3]) {
        self.known.sightings.retain(|sighting| sighting.team != team || sighting.enemy != enemy);
        let at = self.known.clock;
        self.known.sightings.push(Sighting { team, enemy, position, at });
    }

    /// Where `conn`'s teammates come at `enemy` from.
    fn pushers(&self, conn: usize, team: Team, enemy: usize) -> Vec<[f32; 3]> {
        self.known.pushes.iter().filter(|&(&other, push)| other != conn && push.team == team && push.enemy == enemy
            && self.known.clock < push.at + PUSH_MS).map(|(_, push)| push.from).collect()
    }

    pub(super) fn push_from(&mut self, conn: usize, team: Option<Team>, enemy: usize, from: [f32; 3]) {
        let Some(team) = team else { return };
        self.known.pushes.insert(conn, Push { team, enemy, from, at: self.known.clock });
    }
}

impl Brain {
    pub(super) fn habits(&self) -> &'static Habits { &HABITS[self.tier as usize] }

    pub fn tactics(&self) -> TacticCounts { self.tactics }

    /// Forgets the fights of the last life.
    pub(super) fn reset_tactics(&mut self) {
        (self.regroup, self.retreat, self.watch, self.wary, self.scan_heading, self.scan_until) = (None, None, None, false, None, 0);
    }

    /// Tells the team where the bot sees its target.
    pub(super) fn report_target(&self, me: &Me, world: &World, roam: &mut Roam) {
        let Some(team) = me.team else { return };
        let Some(target) = self.target.filter(|target| target.seen_at == me.now && !target.device) else { return };
        if world.enemies.iter().any(|enemy| enemy.conn == target.conn && !enemy.cloaked) {
            roam.sighted(team, target.conn, target.position);
        }
    }

    /// A dying bot tells its team who shot it.
    pub(super) fn report_killer(&self, me: &Me, world: &World, roam: &mut Roam) {
        let (Some(team), Some(&killer)) = (me.team, me.attackers.first()) else { return };
        if let Some(killer) = world.enemies.iter().find(|enemy| enemy.conn == killer && !enemy.cloaked) {
            roam.sighted(team, killer.conn, killer.position);
        }
    }

    /// The nearest enemy that the team saw lately: its connection and its last known place.
    fn known_enemy(&self, team: Option<Team>, world: &World, roam: &Roam, range: f32, recall_ms: u64) -> Option<(usize, [f32; 3])> {
        let team = team?;
        roam.known.sightings.iter()
            .filter(|sighting| sighting.team == team && roam.known.clock < sighting.at + recall_ms
                && world.enemies.iter().any(|enemy| enemy.conn == sighting.enemy && enemy.alive && !enemy.cloaked))
            .map(|sighting| (distance(sighting.position, self.position), sighting))
            .filter(|&(away, _)| away <= range)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, sighting)| (sighting.enemy, sighting.position))
    }

    /// Looks ahead of the fight: at the corner that a known enemy would come around, weapon up once it is near, and
    /// otherwise along the bot's own way as far as that is in view.
    pub(super) fn look_out(&mut self, me: &Me, world: &World, roam: &Roam) {
        let habits = self.habits();
        if habits.recall_ms == 0 || self.target.is_some_and(|target| target.seen_at == me.now) {
            (self.watch, self.wary) = (None, false);
            return;
        }
        if me.now < self.watched_at + WATCH_REFRESH_MS { return; }
        self.watched_at = me.now;
        (self.watch, self.wary) = (None, false);
        let (Some(navigation), Some(collision)) = (world.navigation, world.collision) else { return };
        let floor = [self.position[0], self.position[1] - self.jump_offset, self.position[2]];
        let eye = above(floor, EYE_HEIGHT);
        let way = self.path.first().map(|leg| sub(leg.end(), floor)).filter(|way| flat_length(*way) > 0.2);
        let turn = |at: [f32; 3]| {
            let to = sub(at, floor);
            way.map_or(0., |way| angle_between(way[0].atan2(way[2]), to[0].atan2(to[2])).abs())
        };
        let own = self.target.filter(|target| !target.device && me.now < target.seen_at + habits.recall_ms).map(|target| target.position);
        if let Some(enemy) = own.or_else(|| self.known_enemy(me.team, world, roam, WATCH_RANGE, habits.recall_ms).map(|(_, at)| at)) {
            let route = navigation.route(floor, enemy);
            let walk = route.iter().fold((floor, 0.), |(at, sum), &next| (next, sum + distance(at, next))).1;
            let open = !collision.blocked(eye, above(enemy, CHEST_HEIGHT), Query::Sight);
            let spot = if open { Some(above(enemy, CHEST_HEIGHT)) } else { last_in_view(collision, eye, floor, route.into_iter(), WATCH_RANGE) };
            // A bot does not walk backwards for an enemy it leaves behind.
            if let Some(spot) = spot.filter(|&spot| walk <= habits.wary_range && turn(spot) < 100_f32.to_radians()) {
                (self.watch, self.wary) = (Some(spot), true);
                return;
            }
        }
        let path = self.regroup.as_ref().map_or(&self.path, |(path, _)| path);
        self.watch = last_in_view(collision, eye, floor, path.iter().map(Leg::end), WATCH_AHEAD)
            .filter(|&spot| flat_length(sub(spot, floor)) > 2. && turn(spot) < SPRINT_TURN * 0.6);
    }

    /// Stops short of ground where a teammate just fell until another one is near. True while the bot waits.
    pub(super) fn wait_for_company(&mut self, me: &Me, world: &World, roam: &mut Roam, floor: [f32; 3]) -> bool {
        let company = |range: f32| world.allies.iter().any(|&ally| distance(ally, floor) <= range);
        let disturbed = self.target.is_some() || !me.attackers.is_empty();
        if let Some((path, until)) = self.regroup.take() {
            if disturbed {
                roam.approaches.remove(&me.conn);
                return false;
            }
            if me.now < until && !company(COMPANY) {
                self.regroup = Some((path, until));
                return true;
            }
            self.path = path;
            self.sprinting = true;
            self.routed_at = me.now;
            return false;
        }
        let habits = self.habits();
        if habits.regroup_ms == 0 || disturbed || self.path.is_empty() || me.now < self.next_regroup_at || me.team.is_none()
            || company(COMPANY) || !company(COMPANY_COMING) || roam.danger(floor) > 0.25 { return false; }
        if roam.danger(point_along(floor, &self.path, DANGER_LEAD)) < 0.35 { return false; }
        self.next_regroup_at = me.now + REGROUP_GAP_MS;
        self.tactics.regroups += 1;
        self.sprinting = false;
        self.regroup = Some((std::mem::take(&mut self.path), me.now + habits.regroup_ms));
        true
    }

    /// Gives up a losing fight for the nearest cover, turning to run there, and recovers with the weapon on the way the
    /// enemy would come. True while the bot is on its way or recovering.
    pub(super) fn fall_back(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let now = me.now;
        let visible = self.target.is_some_and(|target| target.seen_at == now && !target.device);
        if let Some(retreat) = self.retreat {
            let there = distance(floor, retreat.spot) < 1.;
            if self.path.is_empty() && !there {
                self.path = roam.route(!self.blitz_shield, navigation, floor, retreat.spot);
            }
            if now >= retreat.until || there && visible || me.health_ratio >= RECOVERED || self.path.is_empty() && !there {
                self.retreat = None;
                self.next_retreat_at = now + RETREAT_GAP_MS;
                self.path.clear();
                self.routed_at = 0;
                return false;
            }
            if there { self.path.clear(); }
            (self.chasing, self.sprinting) = (!there, !there);
            return true;
        }
        let habits = self.habits();
        if habits.retreat_health == 0. || !visible || now < self.next_retreat_at || self.control_mode != ControlMode::Auto
            || me.kit.held_shield || me.kit.blitz_shield || me.kit.area_weapon.is_some() || me.kit.purifier.is_some() { return false; }
        let enemies: Vec<[f32; 3]> = world.enemies.iter().filter(|enemy| enemy.alive && enemy.in_sight && !enemy.cloaked)
            .map(|enemy| enemy.position).filter(|&at| distance(at, floor) <= SIGHT_RANGE).collect();
        let helpers = world.allies.iter().filter(|&&ally| distance(ally, floor) <= COMPANY).count();
        let limit = habits.retreat_health + if enemies.len() > helpers + 1 { 0.15 } else { 0. };
        if me.health_ratio >= limit || enemies.len() <= helpers
            || enemies.iter().any(|&enemy| distance(enemy, floor) < RETREAT_MIN_RANGE) { return false; }
        // The point a team must hold is not left empty.
        if roam.posted.contains_key(&me.conn) && roam.objectives.first()
            .is_some_and(|post| !world.allies.iter().any(|&ally| flat_length(sub(ally, post.spot)) <= POST_REACH)) { return false; }
        self.next_retreat_at = now + RETREAT_GAP_MS / 2;
        if !self.random.chance(habits.retreat_chance) { return false; }
        let Some((spot, path)) = self.cover_from(&enemies, world, roam, navigation, floor) else { return false };
        let travel = (route_length(floor, &path) / RUN_SPEED * 1000.) as u64;
        self.retreat = Some(Retreat { spot, until: now + travel + habits.recover_ms });
        self.tactics.retreats += 1;
        self.hold = None;
        roam.approaches.remove(&me.conn);
        roam.known.pushes.remove(&me.conn);
        roam.claims.insert(me.conn, spot);
        (self.chasing, self.sprinting) = (true, true);
        self.path = path;
        self.routed_at = now;
        true
    }

    /// The nearest place out of sight of every enemy in `enemies`, with the way there.
    fn cover_from(&mut self, enemies: &[[f32; 3]], world: &World, roam: &Roam, navigation: &Navigation, floor: [f32; 3]) -> Option<([f32; 3], Vec<Leg>)> {
        let collision = world.collision?;
        let nearest = |at: [f32; 3]| enemies.iter().map(|&enemy| distance(enemy, at)).fold(f32::INFINITY, f32::min);
        let now = nearest(floor);
        let turn = self.random.unit() * TAU;
        let mut spots: Vec<(f32, [f32; 3])> = [2.5f32, 4.5, 7., 10.].into_iter().flat_map(|reach| (0..12).map(move |step| (reach, step)))
            .filter_map(|(reach, step)| {
                let bearing = turn + step as f32 * TAU / 12.;
                let at = navigation.snap([floor[0] + bearing.sin() * reach, floor[1], floor[2] + bearing.cos() * reach])?;
                let closer = (now - nearest(at)).max(0.);
                let hidden = |height: f32| enemies.iter()
                    .all(|&enemy| collision.blocked(above(enemy, EYE_HEIGHT), above(at, height), Query::Sight));
                (closer < 2.5 && !in_forbidden(world.forbidden_zones, at, 0.8) && !in_cover(world.cover, at, COVER_MARGIN)
                    && hidden(EYE_HEIGHT) && hidden(0.6))
                    .then(|| (reach + 2. * closer + 4. * roam.danger(at), at))
            }).collect();
        spots.sort_by(|a, b| a.0.total_cmp(&b.0));
        spots.into_iter().take(5).find_map(|(_, spot)| {
            let path = roam.route(false, navigation, floor, spot);
            (path.last().is_some_and(|leg| distance(leg.end(), spot) <= 0.8) && route_length(floor, &path) <= RETREAT_MAX_WALK).then_some((spot, path))
        })
    }

    /// Where to come at `enemy` (its connection and place) from, `radius` metres off it, so that the bot and the
    /// teammates already on it stand around it; None when nobody else pushes it, enough do, or its ground has no such place.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_side(&self, me: &Me, world: &World, roam: &Roam, navigation: &Navigation, floor: [f32; 3], enemy: (usize, [f32; 3]),
        radius: f32, in_view: bool) -> Option<[f32; 3]> {
        let (conn, at) = enemy;
        let others = roam.pushers(me.conn, me.team?, conn);
        if others.is_empty() || others.len() >= self.habits().pushers { return None; }
        let bearing = |from: [f32; 3]| { let away = sub(from, at); away[0].atan2(away[2]) };
        let taken: Vec<f32> = others.into_iter().map(bearing).collect();
        let own = bearing(floor);
        (0..12).filter_map(|step| {
            let side = own + step as f32 * TAU / 12.;
            let apart = taken.iter().map(|&other| angle_between(other, side).abs()).fold(PI, f32::min);
            if apart < PUSH_ANGLE { return None; }
            let spot = navigation.snap([at[0] + side.sin() * radius, at[1], at[2] + side.cos() * radius])?;
            if in_forbidden(world.forbidden_zones, spot, 0.8) || in_cover(world.cover, spot, COVER_MARGIN) { return None; }
            if in_view && world.collision.is_some_and(|c| c.blocked(above(spot, EYE_HEIGHT), above(at, EYE_HEIGHT), Query::Sight)) { return None; }
            Some((distance(spot, floor) + 10. * roam.danger(spot), spot))
        }).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, spot)| spot)
    }

    /// Sends a bot that is free to fight to an enemy that a teammate pushes nearby, from another side.
    pub(super) fn join_push(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let free = match self.role {
            Role::Hunt | Role::Flank => true,
            Role::Objective => roam.objectives.is_empty(),
            Role::Anchor => false,
        };
        if self.habits().pushers < 2 || !free || me.now < self.next_push_at { return false; }
        self.next_push_at = me.now + 700;
        let Some(enemy) = self.known_enemy(me.team, world, roam, PUSH_RANGE, PUSH_MS).filter(|&(_, at)| roam.on_mission(at, LEASH_SLACK)) else { return false };
        let Some(spot) = self.push_side(me, world, roam, navigation, floor, enemy, PUSH_RADIUS, false) else { return false };
        let path = roam.spread_route(!self.blitz_shield, navigation, me.conn, floor, spot);
        if path.last().is_none_or(|leg| distance(leg.end(), spot) > 2.) || route_length(floor, &path) > PUSH_RANGE * 1.6 { return false; }
        roam.push_from(me.conn, me.team, enemy.0, spot);
        roam.approaches.remove(&me.conn);
        roam.claims.insert(me.conn, spot);
        self.tactics.pushes += 1;
        self.next_push_at = me.now + 4000;
        self.hold = None;
        self.path = path;
        self.sprinting = true;
        self.routed_at = me.now;
        true
    }
}

/// The point `ahead` metres along `path`, or its end.
fn point_along(mut at: [f32; 3], path: &[Leg], mut ahead: f32) -> [f32; 3] {
    for leg in path {
        let end = leg.end();
        let length = distance(at, end);
        if length >= ahead { return lerp(at, end, ahead / length.max(1e-3)); }
        ahead -= length;
        at = end;
    }
    at
}

/// The last point of a way, at eye height, before it leaves the view from `eye`: the corner it goes around.
fn last_in_view(collision: &Collision, eye: [f32; 3], mut at: [f32; 3], way: impl Iterator<Item = [f32; 3]>, range: f32) -> Option<[f32; 3]> {
    let (mut seen, mut walked) = (None, 0.);
    for end in way {
        let length = distance(at, end);
        let steps = (length / WATCH_STEP).ceil().max(1.) as usize;
        for step in 1..=steps {
            let point = above(lerp(at, end, step as f32 / steps as f32), EYE_HEIGHT);
            if collision.blocked(eye, point, Query::Sight) { return seen; }
            seen = Some(point);
        }
        walked += length;
        if walked >= range { break; }
        at = end;
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::me;
    use crate::game::bots::Difficulty;
    use crate::game::collision::Blocks;

    fn floor() -> Navigation {
        let vertices = vec![[-50., 0., -50.], [50., 0., -50.], [50., 0., 50.], [-50., 0., 50.]];
        Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3]], Vec::new()).unwrap()
    }

    /// A wall along x from -30 to 1, at z = 2.
    fn wall() -> Collision {
        let solid = Blocks { sight: true, shots: true };
        Collision::new([([[-30., 0., 2.], [1., 0., 2.], [1., 4., 2.]], solid), ([[-30., 0., 2.], [1., 4., 2.], [-30., 4., 2.]], solid)])
    }

    fn enemy(position: [f32; 3]) -> Soldier {
        Soldier { conn: 9, entity: Some(Id { low: 9, high: 1 }), position, heading: PI, alive: true, crouched: false,
            shield_part: None, aegis: false, in_sight: true, cloaked: false }
    }

    fn world<'a>(enemies: &'a [Soldier], allies: &'a [[f32; 3]], collision: Option<&'a Collision>, navigation: &'a Navigation) -> World<'a> {
        World { enemies, allies, barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: None, collision, navigation: Some(navigation) }
    }

    fn aimed_at(brain: &mut Brain, position: [f32; 3], now: u64) {
        brain.target = Some(Target { conn: 9, since: now, seen_at: now, in_view_since: now, position, crouched: false, velocity: [0.; 3],
            error: [0.; 2], error_until: now, aim_height: CHEST_HEIGHT, shooting: false, ready_at: now, device: false });
    }

    /// Teammate 2 of Alpha falls at `at`.
    fn lose_teammate(roam: &mut Roam, at: [f32; 3]) {
        roam.observe(1000, [(2, Some(Team::Alpha), true, at)].into_iter());
        roam.observe(1033, [(2, Some(Team::Alpha), false, at)].into_iter());
    }

    #[test]
    fn a_team_remembers_for_a_while_where_a_teammate_fell() {
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        lose_teammate(&mut roam, [10., 0., 0.]);
        roam.side = Some(Team::Bravo);
        assert_eq!(roam.danger([10., 0., 0.]), 0., "the other team does not mind");
        roam.side = Some(Team::Alpha);
        assert!(roam.danger([10., 0., 0.]) > 0.9 && roam.danger([10., 0., 11.]) == 0.);
        roam.observe(1033 + DANGER_MS, std::iter::empty());
        assert_eq!(roam.danger([10., 0., 0.]), 0.);
    }

    #[test]
    fn a_medium_bot_waits_before_dangerous_ground_until_a_teammate_comes() {
        let navigation = floor();
        let waits = |difficulty| {
            let mut roam = Roam::new(Vec::new(), Ledges::default());
            lose_teammate(&mut roam, [0., 0., 14.]);
            roam.side = Some(Team::Alpha);
            let mut brain = Brain::new(difficulty, 3);
            brain.path = vec![Leg::Walk([0., 0., 30.])];
            let player = |now| Me { team: Some(Team::Alpha), ..me(now) };
            let (far, near) = ([[0., 0., -25.]], [[0., 0., -8.]]);
            if !brain.wait_for_company(&player(20_000), &world(&[], &far, None, &navigation), &mut roam, [0.; 3]) { return false; }
            assert!(brain.path.is_empty() && brain.wait_for_company(&player(20_500), &world(&[], &far, None, &navigation), &mut roam, [0.; 3]));
            assert!(!brain.wait_for_company(&player(20_600), &world(&[], &near, None, &navigation), &mut roam, [0.; 3]));
            assert_eq!(brain.path.len(), 1, "it goes on the way it was on");
            true
        };
        assert!(waits(Difficulty::Medium) && waits(Difficulty::Strong) && waits(Difficulty::Weak));
    }

    #[test]
    fn a_retreating_bot_turns_before_it_runs_at_full_speed() {
        let (navigation, collision) = (floor(), wall());
        let enemies = [enemy([3., 0., 20.])];
        let world = world(&enemies, &[], Some(&collision), &navigation);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(Difficulty::Strong, 3);
        let player = |now| Me { team: Some(Team::Alpha), spawn: super::super::Spawn { position: [3., 0., 0.], angle: 0. }, ..me(now) };
        brain.think(&player(20_000), &world, &mut roam);
        aimed_at(&mut brain, enemies[0].position, 20_000);
        let away = [3., 0., -9.];
        brain.retreat = Some(Retreat { spot: away, until: 40_000 });
        let mut turned = false;
        for tick in 1..60u64 {
            let before = brain.position;
            let hurt = Me { health_ratio: 0.2, ..player(20_000 + tick * 32) };
            let records = brain.think(&hurt, &world, &mut roam).len();
            let speed = flat_length(sub(brain.position, before)) / (records as f32 * 0.016);
            let aside = angle_between(brain.heading, PI).abs();
            assert!(aside < 1. || speed <= STRAFE_SPEED + 0.6, "runs {speed} m/s looking {aside} rad away");
            turned |= aside < 0.3;
            if distance(brain.position, away) < 2. { break; }
        }
        assert!(turned, "it looks where it runs");
    }

    #[test]
    fn a_strong_bot_falls_back_behind_cover_when_hurt_and_returns_recovered() {
        let (navigation, collision) = (floor(), wall());
        let enemies = [enemy([3., 0., 20.])];
        let world = world(&enemies, &[], Some(&collision), &navigation);
        // The bot stands just past the wall's end, so the cover is beside it.
        let stand = [3., 0., 0.];
        let retreats = |difficulty, health_ratio| (0..20u64).filter(|&seed| {
            let mut roam = Roam::new(Vec::new(), Ledges::default());
            let mut brain = Brain::new(difficulty, seed);
            aimed_at(&mut brain, enemies[0].position, 20_000);
            let hurt = Me { team: Some(Team::Alpha), health_ratio, ..me(20_000) };
            if !brain.fall_back(&hurt, &world, &mut roam, &navigation, stand) { return false; }
            let spot = brain.retreat.unwrap().spot;
            assert!(collision.blocked(above(enemies[0].position, EYE_HEIGHT), above(spot, EYE_HEIGHT), Query::Sight), "{spot:?} is in the open");
            brain.target = None;
            assert!(brain.fall_back(&Me { now: 22_000, ..hurt }, &world, &mut roam, &navigation, spot), "it recovers there");
            let healed = Me { team: Some(Team::Alpha), health_ratio: 1., ..me(24_000) };
            assert!(!brain.fall_back(&healed, &world, &mut roam, &navigation, spot) && brain.retreat.is_none());
            true
        }).count();
        assert!(retreats(Difficulty::Strong, 0.3) >= 12);
        assert!(retreats(Difficulty::Medium, 0.3) >= 5);
        assert_eq!(retreats(Difficulty::Strong, 0.8), 0);
        assert!(retreats(Difficulty::Weak, 0.2) >= 2);
        assert_eq!(retreats(Difficulty::Weak, 0.3), 0);
    }

    #[test]
    fn a_bot_watches_the_corner_a_known_enemy_would_come_around() {
        let (navigation, collision) = (floor(), wall());
        let enemies = [Soldier { in_sight: false, ..enemy([-5., 0., 6.]) }];
        let world = world(&enemies, &[], Some(&collision), &navigation);
        let watch = |difficulty| {
            let mut roam = Roam::new(Vec::new(), Ledges::default());
            roam.sighted(Team::Alpha, 9, enemies[0].position);
            let mut brain = Brain::new(difficulty, 3);
            brain.position = [-5., 0., -2.];
            brain.look_out(&Me { team: Some(Team::Alpha), ..me(20_000) }, &world, &roam);
            brain.watch.filter(|_| brain.wary)
        };
        assert!(watch(Difficulty::Weak).is_some(), "even weak bots watch nearby known corners");
        let spot = watch(Difficulty::Strong).expect("a strong bot has its weapon up");
        assert!(!collision.blocked(above([-5., 0., -2.], EYE_HEIGHT), spot, Query::Sight), "{spot:?} is not in view");
    }

    #[test]
    fn a_second_pusher_comes_from_another_side() {
        let navigation = floor();
        let world = world(&[], &[], None, &navigation);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let target = (9, [0., 0., 20.]);
        let player = Me { team: Some(Team::Alpha), ..me(1000) };
        let side = |difficulty, roam: &Roam| Brain::new(difficulty, 3).push_side(&player, &world, roam, &navigation, [1., 0., 0.], target, PUSH_RADIUS, false);
        assert_eq!(side(Difficulty::Strong, &roam), None, "alone it goes straight in");
        roam.push_from(2, Some(Team::Alpha), 9, [0., 0., 12.]);
        let spot = side(Difficulty::Strong, &roam).unwrap();
        let bearing = (spot[0] - target.1[0]).atan2(spot[2] - target.1[2]);
        assert!(angle_between(bearing, PI).abs() >= PUSH_ANGLE - 0.01, "{spot:?}");
        assert!(side(Difficulty::Weak, &roam).is_some(), "weak bots can join a 2-man push");
        roam.push_from(3, Some(Team::Alpha), 9, spot);
        assert_eq!(side(Difficulty::Weak, &roam), None, "two are enough for a weak bot");
        assert_eq!(side(Difficulty::Medium, &roam), None, "two are enough for a medium bot");
        assert!(side(Difficulty::Strong, &roam).is_some());
    }
}
