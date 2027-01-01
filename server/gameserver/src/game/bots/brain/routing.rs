//! Where a bot goes next: to its orders, its fight, an objective or another part of the map.

use super::*;
use super::super::Difficulty;

/// By difficulty: how far, how long at least and how much longer at most a bot strafes in a fight.
const STRAFES: [(f32, u64, usize); 3] = [(1.6, 1400, 1000), (2.4, 800, 650), (2.1, 850, 750)];

/// How near its stand a bot collects a pickup, and how high above its feet without a jump.
const FETCH_ARRIVED: f32 = 0.5;
const FETCH_REACH: f32 = 1.8;
/// How long a bot tries at the stand, and how long it then leaves the pickup alone.
const FETCH_WAIT_MS: u64 = 1600;
const FETCH_AGAIN_MS: u64 = 20_000;
/// Metres a dead soldier's pickup counts as nearer than the map's own.
const FETCH_DROPPED_BONUS: f32 = 15.;
/// How many pickups a bot looks for a way to at once.
const FETCH_TRIES: usize = 3;

/// Where on the ground a soldier collects `pickup`, with a jump if `can_jump`; none for one that hangs too high.
fn pickup_stand(navigation: &Navigation, pickup: Pickup, can_jump: bool) -> Option<[f32; 3]> {
    let [x, y, z] = pickup.spot;
    let height = if can_jump { FETCH_REACH + 0.8 * JUMP_HEIGHT } else { FETCH_REACH };
    [0., 1., 2.].into_iter().filter_map(|below| navigation.snap([x, y - below, z]))
        .find(|&at| flat_length(sub(at, pickup.spot)) <= pickup.radius * 0.7 && (-FETCH_REACH..=height).contains(&(y - at[1])))
}

impl Brain {
    pub(super) fn plan_route(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let Some(navigation) = world.navigation else { return };
        // Mid-mantle or mid-drop the soldier is not where the route would start.
        if !self.traverse.is_empty() { return; }
        let floor = [self.position[0], self.position[1] - self.jump_offset, self.position[2]];
        if let Some(goal) = self.move_goal {
            self.follow_move_goal(me.now, roam, navigation, floor, goal);
            return;
        }
        if matches!(self.control_mode, ControlMode::Hold | ControlMode::Passive) {
            self.path.clear();
            self.sprinting = false;
            return;
        }
        if self.leave_stuck_way(me, world, roam, navigation, floor)
            || self.control_mode == ControlMode::Auto && self.follow_orders(me, world, roam, navigation, floor) { return; }
        self.stand = None;
        if self.follow_approach(me, roam, navigation, floor) || self.return_to_angle(me.now, roam, navigation, floor) { return; }
        match self.target {
            Some(target) => self.route_in_fight(me, world, roam, navigation, floor, target),
            None => self.route_without_target(me, world, roam, navigation, floor),
        }
    }

    fn walk_to(&mut self, now: u64, roam: &Roam, navigation: &Navigation, floor: [f32; 3], goal: [f32; 3]) {
        self.path = roam.route(!self.blitz_shield, navigation, floor, goal);
        self.routed_at = now;
    }

    fn head_for(&mut self, me: &Me, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3], (objective, goal): ([f32; 3], [f32; 3])) {
        self.route_to_objective(me, roam, navigation, floor, objective, goal);
        self.sprinting = true;
        self.routed_at = me.now;
    }

    fn path_end(&self) -> Option<[f32; 3]> { self.path.last().map(Leg::end) }

    fn follow_move_goal(&mut self, now: u64, roam: &Roam, navigation: &Navigation, floor: [f32; 3], goal: [f32; 3]) {
        if distance(floor, goal) <= 0.6 {
            self.move_goal = None;
            self.path.clear();
            self.sprinting = false;
        } else if self.path.is_empty() || now >= self.routed_at + ROUTE_REFRESH_MS {
            self.walk_to(now, roam, navigation, floor, navigation.snap(goal).unwrap_or(goal));
            self.sprinting = true;
        }
    }

    /// Sends a bot that is stuck another way; true when it was.
    fn leave_stuck_way(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let now = me.now;
        // A bot that stands because it means to (an angle held, an objective taken, a pause in a fight) is not stuck,
        // and the time it stood must not count against its next way.
        if distance(self.progress.0, floor) > 1. || self.path.is_empty() && self.hindrance.is_none() {
            self.progress = (floor, now);
            self.moved_at = now;
            (self.hindrance, self.stuck_reported) = (None, false);
            return false;
        }
        if now < self.progress.1 + STUCK_MS { return false; }
        // Stuck against something the navigation does not know, or without a way: go elsewhere. A step that failed
        // cleared the path, so an empty one is no sign that the bot means to stand here.
        if let Some(end) = self.path_end() { self.hinder("no-progress", end); }
        self.progress = (floor, now);
        (self.target, self.hold) = (None, None);
        roam.approaches.remove(&me.conn);
        let goal = self.choose_waypoint(me.conn, world, roam, 0.);
        self.walk_to(now, roam, navigation, floor, goal);
        self.sprinting = true;
        true
    }

    /// Does the bot's job, keeps it with its team and at its post; false when none of these decides where it goes.
    fn follow_orders(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let task = roam.tasks.get(&me.conn).copied();
        self.work = task.and_then(|task| task.work);
        if let Some(task) = task && (task.work.is_some() || !self.threatened()) {
            self.do_task(me, roam, navigation, floor, task);
            return true;
        }
        if self.wait_for_company(me, world, roam, floor) || self.fall_back(me, world, roam, navigation, floor) { return true; }
        let Some(objective) = roam.objectives.first().copied().filter(|_| roam.posted.contains_key(&me.conn)) else { return false };
        self.hold_post(me, world, roam, navigation, floor, objective.spot);
        true
    }

    /// Goes on with a flanking approach to an objective, unless a fight or the objective's end breaks it off.
    fn follow_approach(&mut self, me: &Me, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let Some(approach) = roam.approaches.get(&me.conn).copied() else { return false };
        let objective = roam.objectives.iter().find(|objective| distance(objective.spot, approach.objective) < 12.).copied();
        if approach.staging.is_none() {
            if objective.is_none() { roam.approaches.remove(&me.conn); }
            return false;
        }
        let immediate_threat = !me.attackers.is_empty() || self.target.is_some_and(|target|
            target.seen_at == me.now && distance(floor, target.position) < 8.);
        let Some(objective) = objective.filter(|_| !immediate_threat) else {
            roam.approaches.remove(&me.conn);
            self.path.clear();
            return false;
        };
        if self.path.is_empty() && roam.post.is_some() {
            // The flanker has its angle on the post; others hold the post itself.
            roam.approaches.remove(&me.conn);
        } else if self.path.is_empty() {
            let goal = navigation.snap(objective.spot).unwrap_or(objective.spot);
            self.walk_to(me.now, roam, navigation, floor, goal);
            roam.approaches.insert(me.conn, Approach { objective: objective.spot, staging: None, ..approach });
            roam.claims.insert(me.conn, goal);
        }
        true
    }

    /// An anchor gives up an enemy that led it too far from its angle.
    fn return_to_angle(&mut self, now: u64, roam: &Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        let Some(target) = self.target.filter(|target| self.role == Role::Anchor && target.seen_at != now) else { return false };
        let Some((spot, _, _)) = self.hold.filter(|&(spot, _, _)| distance(spot, target.position) > ANCHOR_CHASE) else { return false };
        self.target = None;
        self.walk_to(now, roam, navigation, floor, spot);
        true
    }

    /// The range at which the bot wants to fight with what it holds.
    fn fighting_range(&self, me: &Me) -> f32 {
        let range = if me.kit.held_shield && let Some((melee, _)) = me.kit.melee {
            melee.range.min(MELEE_REACH) * 0.85
        } else if me.kit.area_weapon.is_some() {
            2.5
        } else if me.kit.purifier.is_some() {
            5.5
        } else {
            preferred_range(me.weapon.as_ref().map(|weapon| weapon.combat))
        };
        // Aggressive bots close in tighter; cautious anchors hold slightly farther back.
        range * (1.15 - 0.30 * self.personality.aggression)
    }

    fn route_in_fight(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3], target: Target) {
        let now = me.now;
        if roam.approaches.get(&me.conn).is_some_and(|approach| distance(target.position, approach.objective) > 12.) {
            roam.approaches.remove(&me.conn);
        }
        if now < self.routed_at + ROUTE_REFRESH_MS && !(self.path.is_empty() && now >= self.strafe_until) { return; }
        self.routed_at = now;
        let (preferred, range, visible) = (self.fighting_range(me), distance(floor, target.position), target.seen_at == now);
        self.chasing = !visible || range > preferred;
        // Sprint when closing a lost target, or when closing a far visible target between bursts.
        self.sprinting = !visible || (range > preferred + 6. && now >= self.last_round + 400);
        if self.chasing {
            self.chase(me, world, roam, navigation, floor, target, preferred);
        } else if now >= self.strafe_until {
            self.strafe(me, world, roam, navigation, floor, target);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn chase(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3], target: Target, preferred: f32) {
        let visible = target.seen_at == me.now;
        if !target.device {
            let radius = if visible { (preferred * 0.75).min(distance(floor, target.position)) } else { PUSH_RADIUS };
            let side = self.push_side(me, world, roam, navigation, floor, (target.conn, target.position), radius, visible);
            roam.push_from(me.conn, me.team, target.conn, side.unwrap_or(floor));
            if let Some(side) = side {
                // A teammate is on this enemy already: come at it from another side.
                self.tactics.pushes += 1;
                roam.claims.insert(me.conn, side);
                self.path = roam.spread_route(!self.blitz_shield, navigation, me.conn, floor, side);
                return;
            }
        }
        // Close the distance directly toward a spotted target without ducking behind cover
        // or entering an enemy spawn room.
        let goal = if visible && !in_forbidden(world.forbidden_zones, target.position, 0.8) {
            let back = sub(floor, target.position);
            let keep = (preferred * 0.75).min(flat_length(back));
            let bearing = back[0].atan2(back[2]) + self.flank;
            let flanked = [target.position[0] + bearing.sin() * keep, target.position[1], target.position[2] + bearing.cos() * keep];
            let keeps_sight = world.collision.is_none_or(|c| c.obstacle(above(flanked, EYE_HEIGHT), above(target.position, EYE_HEIGHT)).is_none());
            if keeps_sight && !in_forbidden(world.forbidden_zones, flanked, 0.8) { flanked } else { target.position }
        } else {
            roam.claim_near(me.conn, target.position, world.forbidden_zones)
        };
        self.path = roam.route(!self.blitz_shield, navigation, floor, goal);
    }

    /// Moves sideways within range of a visible target, or pauses.
    fn strafe(&mut self, me: &Me, world: &World, roam: &Roam, navigation: &Navigation, floor: [f32; 3], target: Target) {
        let now = me.now;
        let (reach, min_ms, span_ms) = STRAFES[self.tier as usize];
        let pause_scale = match self.tier {
            Difficulty::Weak => 1.,
            _ if me.health_ratio < 0.45 => 0.,
            Difficulty::Medium => 1.,
            Difficulty::Strong => 0.70,
        };
        if self.random.chance(self.difficulty.combat_pause_likelihood * pause_scale) && now >= self.paused_until + 3000 {
            self.paused_until = now + (self.difficulty.combat_pause * 1000.) as u64;
        }
        let to = sub(target.position, floor);
        let length = flat_length(to).max(1e-3);
        let right = [to[2] / length, 0., -to[0] / length];
        let crowding = world.allies.iter().copied().filter(|&ally| flat_length(sub(ally, floor)) < ELBOW_ROOM)
            .min_by(|&a, &b| distance(a, floor).total_cmp(&distance(b, floor)));
        let go_left = match crowding {
            Some(ally) => dot(sub(ally, floor), right) > 0.,
            None => !self.random.chance(0.5),
        };
        self.strafe = if go_left { -1. } else { 1. };
        self.strafe_until = now + min_ms + self.random.below(span_ms) as u64;
        if now < self.paused_until { self.path.clear(); return; }
        // Avoid strafing behind cover and oscillating in and out of sight.
        let step = |dir: f32, dist: f32| -> [f32; 3] { std::array::from_fn(|axis| floor[axis] + right[axis] * dir * dist) };
        let keeps_sight = |goal: [f32; 3]| {
            !in_forbidden(world.forbidden_zones, goal, 0.8)
                && world.collision.is_none_or(|c| !c.blocked(above(goal, EYE_HEIGHT), above(target.position, EYE_HEIGHT), Query::Sight))
        };
        let mut goal = step(self.strafe, reach);
        if !keeps_sight(goal) {
            if keeps_sight(step(-self.strafe, reach)) {
                self.strafe = -self.strafe;
                goal = step(self.strafe, reach);
            } else {
                goal = step(self.strafe, reach * 0.4);
            }
        }
        // If standing on an unheld objective, keep gunfight strafing inside the capture zone.
        if let Some(spot) = self.active_objective(me, roam, floor) {
            let offset = sub(goal, spot);
            let (dist, limit) = (flat_length(offset), OBJECTIVE_HOLD_RADIUS * 0.8);
            if dist > limit { goal = [spot[0] + offset[0] / dist * limit, spot[1], spot[2] + offset[2] / dist * limit]; }
        }
        self.path = navigation.route(floor, goal).into_iter().map(Leg::Walk).collect();
        let holding_sniper = me.weapon.as_ref().is_some_and(|weapon| is_sniper(weapon.combat));
        if !holding_sniper && self.tier == Difficulty::Strong && !self.path.is_empty() && self.clear_of_ledges(floor, 3.0) {
            if now >= self.next_slide_at && self.path_length(floor) >= 1.8 && self.random.chance(0.22) {
                self.start_slide(now, true);
            } else if now >= self.next_jump_at && self.random.chance(0.22) {
                self.start_jump(now);
            }
        }
    }

    pub(super) fn path_length(&self, from: [f32; 3]) -> f32 {
        self.path.iter().scan(from, |at, leg| {
            let end = leg.end();
            let length = distance(*at, end);
            *at = end;
            Some(length)
        }).sum()
    }

    fn route_without_target(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) {
        let now = me.now;
        if self.fetch_pickup(me, world, roam, navigation, floor) { return; }
        // Help a teammate with the enemy it fights.
        if self.join_push(me, world, roam, navigation, floor) { return; }
        if let Some(spot) = self.active_objective(me, roam, floor) {
            self.patrol(now, world, navigation, floor, spot);
            return;
        }
        // On Domination (3 flags) with fewer than 2 of them held, the flags matter more.
        let flags_needed = roam.objectives.len() == 3
            && roam.objectives.iter().filter(|objective| objective.held_by.is_some() && objective.held_by == me.team).count() < 2;
        if self.answer_threat(me, world, roam, navigation, floor)
            || flags_needed && self.leave_captured_flag(me, world, roam, navigation, floor)
            || self.follow_objective(me, world, roam, navigation, floor) { return; }
        // A goal chosen before the objectives were known, or left behind by the payload, is not worth the walk.
        if now >= self.routed_at + ROUTE_REFRESH_MS && self.path_end().is_some_and(|end| !roam.on_mission(end, LEASH_SLACK)) {
            self.path.clear();
            self.hold = None;
            roam.approaches.remove(&me.conn);
        }
        if let Some((spot, until, _)) = self.hold {
            // Without objectives an anchor's angle is on the enemy, wherever that is.
            let leashed = roam.objectives.is_empty()
                || roam.objectives.iter().any(|objective| distance(objective.spot, spot) <= ANCHOR_LEASH);
            if leashed && (!self.path.is_empty() || now < until) { return; }
            self.hold = None;
            self.path.clear();
        }
        if !self.path.is_empty() || roam.points.is_empty() { return; }
        if !self.role_route(me, world, roam, navigation, floor) {
            let chance = self.objective_chance(roam.objectives.len() <= 2 || flags_needed);
            let goal = if !roam.objectives.is_empty() && self.random.chance(chance) { self.choose_objective(me, world, roam) } else { None };
            if let Some((objective, goal)) = goal {
                self.route_to_objective(me, roam, navigation, floor, objective, goal);
            } else {
                roam.approaches.remove(&me.conn);
                let goal = self.choose_waypoint(me.conn, world, roam, KILL_CHASE_CHANCE);
                self.path = roam.route(!self.blitz_shield, navigation, floor, goal);
            }
            if self.path.is_empty() { self.hinder("no-route", roam.claims.get(&me.conn).copied().unwrap_or(floor)); }
        }
        self.sprinting = true;
        self.routed_at = now;
    }

    /// Walks onto a bounty or lum and collects it, jumping for one that hangs just out of reach; false when the bot
    /// goes for none. Bots on the objective role look for them, the others take those on their way.
    fn fetch_pickup(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        if roam.pickups.is_empty() { self.fetch = None; return false; }
        let now = me.now;
        if let Some(fetch) = &mut self.fetch {
            let lies = roam.pickups.iter().any(|pickup| pickup.spot == fetch.spot);
            if lies && self.path.last().is_some_and(|leg| distance(leg.end(), fetch.stand) <= FETCH_ARRIVED) { return true; }
            if lies && self.path.is_empty() && flat_length(sub(floor, fetch.stand)) <= FETCH_ARRIVED {
                let arrived = *fetch.arrived.get_or_insert(now);
                if now < arrived + FETCH_WAIT_MS {
                    if fetch.spot[1] - floor[1] > FETCH_REACH { self.start_jump(now); }
                    return true;
                }
                self.given_up.push((fetch.spot, now + FETCH_AGAIN_MS));
            }
            // Collected, given up, or a fight led the bot away: look again from here.
            if !lies { self.path.clear(); }
            self.fetch = None;
            self.next_fetch_at = now;
        }
        if now < self.next_fetch_at { return false; }
        self.next_fetch_at = now + 500 + self.random.below(300) as u64;
        self.given_up.retain(|&(_, until)| now < until);
        let chance = self.objective_chance(true);
        if self.role == Role::Objective && !self.random.chance(chance) {
            self.next_fetch_at = now + 4000;
            return false;
        }
        let detour = |dropped: bool| match self.role {
            Role::Objective => f32::INFINITY,
            Role::Flank | Role::Hunt => if dropped { 20. } else { 7. },
            Role::Anchor => if dropped { 12. } else { 5. },
        };
        // Bots of one team go for different ones; those of both teams meet at the same.
        let claimed: Vec<[f32; 3]> = roam.claims.iter().filter(|&(&conn, _)| conn != me.conn
            && roam.roles.get(&conn).is_some_and(|&(team, _)| Some(team) == me.team)).map(|(_, &goal)| goal).collect();
        let mut wanted: Vec<(f32, Pickup)> = roam.pickups.iter()
            .filter(|pickup| !self.given_up.iter().any(|&(spot, _)| spot == pickup.spot)
                && claimed.iter().all(|&goal| flat_length(sub(goal, pickup.spot)) > pickup.radius)
                && !in_forbidden(world.forbidden_zones, pickup.spot, 0.8))
            .map(|&pickup| (distance(floor, pickup.spot), pickup))
            .filter(|&(away, pickup)| away <= detour(pickup.dropped))
            .map(|(away, pickup)| {
                let crowd: f32 = claimed.iter().map(|&goal| CROWD_COST * (1. - distance(pickup.spot, goal) / CROWD_RADIUS).max(0.)).sum();
                (away + crowd - if pickup.dropped { FETCH_DROPPED_BONUS } else { 0. }, pickup)
            }).collect();
        wanted.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, pickup) in wanted.into_iter().take(FETCH_TRIES) {
            let way = pickup_stand(navigation, pickup, !self.blitz_shield).and_then(|stand| {
                let path = roam.route(!self.blitz_shield, navigation, floor, stand);
                let reaches = path.last().map_or(distance(floor, stand) <= FETCH_ARRIVED, |leg| distance(leg.end(), stand) <= FETCH_ARRIVED);
                (reaches && route_length(floor, &path) <= 2.5 * distance(floor, stand) + 15.).then_some((stand, path))
            });
            let Some((stand, path)) = way else {
                self.given_up.push((pickup.spot, now + FETCH_AGAIN_MS));
                continue;
            };
            self.path = path;
            self.fetch = Some(Fetch { spot: pickup.spot, stand, arrived: None });
            self.hold = None;
            self.sprinting = true;
            self.routed_at = now;
            roam.claims.insert(me.conn, stand);
            return true;
        }
        false
    }

    /// How likely the bot goes to an objective rather than elsewhere; `focused`: there are few, or they are needed.
    fn objective_chance(&self, focused: bool) -> f32 {
        let chance = 0.05 + if focused { [0.60, 0.86, 0.96] } else { [0.50, 0.76, 0.90] }[self.tier as usize];
        (chance + (self.personality.objective_drive - 0.5) * 0.24).clamp(0.20, 0.95)
    }

    /// Stays on an unheld objective until it is fully captured, patrolling within the ring instead of standing still.
    fn patrol(&mut self, now: u64, world: &World, navigation: &Navigation, floor: [f32; 3], spot: [f32; 3]) {
        if !self.path.is_empty() { return; }
        self.sprinting = false;
        if now < self.routed_at + 1800 { return; }
        let goal = (0..5).filter_map(|_| {
            let angle = self.random.unit() * TAU;
            let radius = 0.8 + self.random.unit() * (OBJECTIVE_HOLD_RADIUS - 0.9);
            let candidate = [spot[0] + angle.sin() * radius, spot[1], spot[2] + angle.cos() * radius];
            navigation.snap(candidate).filter(|&at| !in_cover(world.cover, at, COVER_MARGIN)
                && !in_forbidden(world.forbidden_zones, at, 0.8))
        }).max_by(|&a, &b| flat_length(sub(a, floor)).total_cmp(&flat_length(sub(b, floor))));
        if let Some(goal) = goal.filter(|&goal| flat_length(sub(goal, floor)) > 0.7) {
            self.path = navigation.route(floor, goal).into_iter().map(Leg::Walk).collect();
            self.routed_at = now;
        }
    }

    /// Higher-tier bots respond when an enemy is actively capturing, clearing or contesting an objective,
    /// unless teammates are already covering that spot (so defenders don't collapse into a single clump).
    fn answer_threat(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        if self.path.is_empty() || me.now < self.routed_at + 1500 { return false; }
        let threatened = roam.objectives_of(me.conn).iter()
            .filter(|obj| (obj.contested || obj.captor.is_some_and(|captor| Some(captor) != me.team))
                && roam.crowd(obj.spot, me.conn) < CROWD_COST * 1.5)
            .min_by(|a, b| distance(floor, a.spot).total_cmp(&distance(floor, b.spot))).map(|obj| obj.spot);
        let chance = [0., 0.50, 0.85][self.tier as usize];
        let Some(spot) = threatened.filter(|&spot| (matches!(self.role, Role::Objective | Role::Anchor) || distance(floor, spot) <= THREAT_RESPONSE)
            && self.path_end().is_none_or(|end| distance(end, spot) > OBJECTIVE_HOLD_RADIUS + 2.) && chance > 0.) else { return false };
        if !self.random.chance(chance) { return false; }
        let goal = self.spread_objective(spot, world);
        self.head_for(me, roam, navigation, floor, (spot, goal));
        true
    }

    /// Pivots to the next unheld flag when the team just captured the one the bot walks to, instead of
    /// finishing the walk to an already-secured flag.
    fn leave_captured_flag(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        if self.role != Role::Objective || me.now < self.routed_at + 1000 { return false; }
        let captured = self.path_end().is_some_and(|end| roam.objectives.iter()
            .any(|o| o.held_by == me.team && !o.contested && distance(end, o.spot) <= OBJECTIVE_HOLD_RADIUS + 3.5));
        let Some(choice) = captured.then(|| self.choose_objective(me, world, roam)).flatten() else { return false };
        self.head_for(me, roam, navigation, floor, choice);
        true
    }

    /// Follows a moving objective (e.g. the payload) instead of walking to where it used to be.
    /// When a team has multiple spread-out defensive hold spots around it, only re-spread once the
    /// destination falls far behind the payload rather than collapsing everyone onto the payload center.
    fn follow_objective(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor: [f32; 3]) -> bool {
        if self.role != Role::Objective || me.now < self.routed_at + 1500 { return false; }
        let mut open = roam.objectives_of(me.conn).iter().filter(|o| o.held_by.is_none() || o.held_by != me.team).map(|o| o.spot);
        let (Some(end), Some(primary)) = (self.path_end(), open.next()) else { return false };
        let choice = if open.count() < 2 {
            (distance(end, primary) > 4.5 && self.random.chance(0.85)).then(|| (primary, self.spread_objective(primary, world)))
        } else if distance(end, primary) > 22. {
            self.choose_objective(me, world, roam)
        } else {
            None
        };
        let Some(choice) = choice else { return false };
        self.head_for(me, roam, navigation, floor, choice);
        true
    }
}
