use super::*;
use super::super::{practice_courses::TARGET_RADIUS, skills::ballistic::{distance, soldier}};

/// A hostile defensive barrier (Mag Barrier) or Aegis dome intercepted along a segment.
#[derive(Debug, Clone, Copy)]
pub(super) enum DefenseHit {
    Barrier { owner: usize, fraction: f32, distance: f32, point: [f32; 3] },
    Aegis { owner: usize, fraction: f32, distance: f32, point: [f32; 3] },
}

impl DefenseHit {
    pub(super) fn fraction(&self) -> f32 {
        match *self {
            Self::Barrier { fraction, .. } | Self::Aegis { fraction, .. } => fraction,
        }
    }

    pub(super) fn distance(&self) -> f32 {
        match *self {
            Self::Barrier { distance, .. } | Self::Aegis { distance, .. } => distance,
        }
    }

    pub(super) fn point(&self) -> [f32; 3] {
        match *self {
            Self::Barrier { point, .. } | Self::Aegis { point, .. } => point,
        }
    }
}

/// Ray-sphere entry intersection for a segment `from -> to` starting strictly outside the sphere.
/// Returns `(fraction, distance, point)` when the segment enters the sphere.
fn segment_enters_sphere(from: [f32; 3], to: [f32; 3], center: [f32; 3], radius: f32) -> Option<(f32, f32, [f32; 3])> {
    let oc = [from[0] - center[0], from[1] - center[1], from[2] - center[2]];
    let c = oc[0] * oc[0] + oc[1] * oc[1] + oc[2] * oc[2] - radius * radius;
    if c <= 0. { return None; } // Shots originating inside the dome pass out freely.
    let seg = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let len = (seg[0] * seg[0] + seg[1] * seg[1] + seg[2] * seg[2]).sqrt();
    if len <= 1e-6 { return None; }
    let dir = [seg[0] / len, seg[1] / len, seg[2] / len];
    let b = oc[0] * dir[0] + oc[1] * dir[1] + oc[2] * dir[2];
    let disc = b * b - c;
    if disc < 0. { return None; }
    let t = -b - disc.sqrt();
    if t <= 0. || t > len { return None; }
    let fraction = t / len;
    let point = [from[0] + seg[0] * fraction, from[1] + seg[1] * fraction, from[2] + seg[2] * fraction];
    Some((fraction, t, point))
}

impl Instance {
    /// Whether `player`'s raised handheld shield (Blitz Shield / GSK Flash Shield) faces `origin`.
    pub(super) fn shield_blocks_origin(player: &super::super::player::Player, origin: [f32; 3]) -> bool {
        if player.abilities.shield_part().is_none() { return false; }
        let feet = player.position.position;
        let to_source = [origin[0] - feet[0], origin[2] - feet[2]];
        let len = to_source[0].hypot(to_source[1]).max(1e-4);
        let hdg = player.position.angle;
        (hdg.sin() * to_source[0] + hdg.cos() * to_source[1]) / len > 0.15
    }

    /// The Flash Shield of GSK is a shield too, but no badge counts what it stops.
    pub(super) fn blitz_shield_blocked(&mut self, victim: usize, amount: f32) {
        let member = &mut self.members[victim].member;
        let held = member.gameplay.as_ref().and_then(|gameplay| gameplay.player.inventory.ability());
        if held.is_some_and(|(_, ability)| super::super::progression::is_skill(ability, super::super::progression::skill_item::BLITZ_SHIELD)) {
            member.badges.blocked(super::super::badges::stat::NOT_TODAY, amount);
        }
    }

    /// Credits Blocking support score when a raised handheld shield absorbs a hit.
    pub(super) fn credit_shield_block(&mut self, source: usize, victim: usize, amount: f32) {
        if amount <= 0. { return; }
        self.blitz_shield_blocked(victim, amount);
        let source_conn = self.members[source].member.conn();
        let savior = self.saved_teammate(victim, source_conn);
        self.credit_support(self.members[victim].member.conn(), score_feedback::Kind::Blocking, source_conn, amount, savior);
    }

    /// Finds the earliest hostile Mag Barrier or Aegis dome crossed by `from -> to`.
    pub(super) fn segment_defense_hit(&self, team: Option<team::Team>, ignore_owner: Option<usize>, from: [f32; 3], to: [f32; 3]) -> Option<DefenseHit> {
        let team = team?;
        let mut best: Option<DefenseHit> = None;
        let mut consider = |hit: DefenseHit| {
            if best.is_none_or(|prev| hit.fraction() < prev.fraction()) {
                best = Some(hit);
            }
        };
        for (index, seat) in self.members.iter().enumerate() {
            if ignore_owner == Some(index) { continue; }
            let Some(gameplay) = &seat.member.gameplay else { continue; };
            let player = &gameplay.player;
            if let Some(device) = player.abilities.deployment
                && device.blocking()
                && device.team(seat.member.team).is_some_and(|device_team| device_team != team)
                && let Some((fraction, dist)) = device.hit_segment(from, to)
            {
                let point = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * fraction);
                consider(DefenseHit::Barrier { owner: index, fraction, distance: dist, point });
            }
            if player.alive()
                && seat.member.team.is_some_and(|dome_team| dome_team != team)
                && player.abilities.equipped.and_then(|e| e.object()).is_some()
            {
                let center = above(player.position.position, 1.0);
                if let Some((fraction, dist, point)) = segment_enters_sphere(from, to, center, AEGIS_DOME_RADIUS) {
                    consider(DefenseHit::Aegis { owner: index, fraction, distance: dist, point });
                }
            }
        }
        best
    }

    pub(super) fn damage_defense_hit(&mut self, source: usize, hit: DefenseHit, amount: f32, weapon: Id) {
        if amount <= 0. { return; }
        match hit {
            DefenseHit::Barrier { owner, point, .. } => self.damage_deployment(source, owner, amount, weapon, Some(point)),
            DefenseHit::Aegis { owner, point, .. } => self.damage_skill_object(source, owner, amount, weapon, Some(point)),
        }
    }

    pub(super) fn turrets(&mut self) {
        // Practice has no baked collision; its turrets see everyone in range.
        let (opened, practice) = (self.opened_checkpoints(), self.is_practice());
        let smoke_clouds: Vec<_> = self.members.iter_mut().flat_map(|seat| {
            let (build, now) = (seat.member.build, seat.member.server_clock());
            let clouds = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.smoke_clouds(now));
            clouds.into_iter().map(move |(at, item, _)| (at, build.smoke_clouds[&item]))
        }).collect();
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let owner_side = (member.conn(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(deployment) = gameplay.player.abilities.deployment.as_mut() else { continue; };
            let Some(turret) = deployment.standing_turret(now) else { continue; };
            let (conn, team) = deployment.taken_by().unwrap_or(owner_side);
            let origin = deployment.muzzle();
            let weapon = deployment.weapon();
            let Some(source) = self.members.iter().position(|seat| seat.member.conn() == conn) else { continue; };
            let member = &self.members[owner].member;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let target = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if team.is_none() || seat.member.team.is_none() || team == seat.member.team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                if !player.alive() || !player.can_be_tech_targeted(member.build) { return None; }
                // Match player-name visibility (`sees`: `SIGHT_POINTS` + `blocked_beyond_panes` + smoke)
                // with crouched height scaling and a `Query::Shot` check so turrets don't shoot through solid glass/cover.
                if collision.is_none() && !practice { return None; }
                let scale = if player.crouched { super::super::bots::CROUCHED_SCALE } else { 1. };
                let impact = super::SIGHT_POINTS.into_iter().map(|height| above(player.position.position, height * scale))
                    .find(|&point| collision.is_none_or(|map| !map.blocked_beyond_panes(origin, point, Query::Sight)
                            && !map.blocked_beyond_panes(origin, point, Query::Shot))
                        && !smoke_clouds.iter().any(|&(at, cloud)| cloud.hides(at, origin, point)))?;
                let range = distance(origin, impact);
                (range <= turret.range).then_some((index, impact, range))
            }).min_by(|a, b| a.2.total_cmp(&b.2));
            let tracked = target.map(|(index, point, _)| (self.members[index].member.conn(), point));
            let target_entity = target.and_then(|(index, _, _)| {
                let target = &self.members[index].member;
                let entity = self.members[owner].member.remotes.get(&target.conn())?.as_ref()?.entity;
                Some((entity, target.gameplay.as_ref()?.player.position.position))
            });
            let member = &mut self.members[owner].member;
            let abilities = &mut member.gameplay.as_mut().expect("turret owner").player.abilities;
            let deployment_copy = abilities.deployment.expect("standing turret");
            let entity = deployment_copy.entity;
            let (aim, ray) = abilities.track_turret(turret, tracked, target_entity, now);
            let mut frames = super::super::npc::turret_aim(member.build, &member.ids, entity, LOCAL_PLAYER, aim);
            if turret.weapon_item.is_some() {
                let firing = ray.is_some();
                let deployment = abilities.deployment.as_mut().expect("standing turret");
                if deployment.set_turret_firing(firing) {
                    let snapshot = *deployment;
                    frames.extend(super::super::npc::turret_firing(member.build, &member.ids, entity, firing));
                    abilities.show_status(super::super::remote_player::Shown::DeploymentFiring(snapshot, firing));
                }
            }
            self.members[owner].send(("turret-aim", frames), &self.log);
            let Some(deployment) = self.members[owner].member.gameplay.as_mut().and_then(|g| g.player.abilities.deployment.as_mut()) else { continue; };
            let Some(end) = ray.filter(|_| deployment.take_turret_shot(now)) else { continue; };
            if collision.is_some_and(|map| map.blocked(origin, end, Query::Shot)) { continue; }
            // A hostile Mag Barrier or Aegis dome stops the round before the soldier behind it.
            let defense = self.segment_defense_hit(team, Some(owner), origin, end);
            let soldier_hit = target.and_then(|(victim, impact, range)| {
                soldier(origin, end, self.members[victim].member.gameplay.as_ref().expect("target").player.position.position, super::super::skills::turret::BODY_MARGIN)
                    .map(|fraction| (victim, impact, range, fraction))
            });
            match (defense, soldier_hit) {
                (Some(hit), soldier) if soldier.is_none_or(|(.., soldier_fraction)| hit.fraction() < soldier_fraction) =>
                    self.damage_defense_hit(source, hit, turret.damage_at(hit.distance()), weapon),
                (_, Some((victim, impact, range, _))) => {
                    let amount = turret.damage_at(range);
                    let blocked = self.members[victim].member.gameplay.as_ref()
                        .is_some_and(|g| Self::shield_blocks_origin(&g.player, origin));
                    if blocked {
                        self.credit_shield_block(source, victim, amount);
                    } else {
                        self.damage_player(source, victim, weapon, PlayerHit {
                            origin, impact, part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn ballistic_weapons(&mut self) {
        let (opened, practice) = (self.opened_checkpoints(), self.is_practice());
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let (now, team) = (member.server_clock(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let flights = std::mem::take(&mut gameplay.player.abilities.projectiles);
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let build = member.build;
            // Practice has no baked collision, but the navigation knows its floors.
            let floor = if practice { super::super::navigation::for_practice(build) } else { None };
            let mut active = Vec::new();
            for mut flight in flights {
                let blast = build.blasts.contains_key(&flight.weapon);
                let mut finished = false;
                while flight.stepped < now && !flight.expired(flight.stepped) && !finished {
                    let from = flight.position;
                    let to = flight.advance(now);
                    let wall = collision.and_then(|map| map.contact(from, to, Query::Shot)).or_else(|| floor_contact(from, to, floor?.floor_below(from)?[1]));
                    let mut end = wall.map_or(to, |(point, _)| point);
                    let defense = self.segment_defense_hit(team, None, from, end);
                    if let Some(hit) = defense {
                        end = hit.point();
                    }
                    if blast && self.ads_catch_segment(source, from, end, collision) {
                        finished = true;
                        break;
                    }
                    let length = distance(from, end);
                    let mut contacts: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                        if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                        let player = &seat.member.gameplay.as_ref()?.player;
                        if !player.alive() || flight.hit.contains(&(seat.member.conn(), player.incarnation)) { return None; }
                        soldier(from, end, player.position.position, flight.config.radius)
                            .map(|fraction| (index, seat.member.conn(), player.incarnation, fraction))
                    }).collect();
                    contacts.sort_by(|a, b| a.3.total_cmp(&b.3));
                    for (victim, conn, life, fraction) in contacts {
                        let impact = std::array::from_fn(|i| from[i] + (end[i] - from[i]) * fraction);
                        flight.position = impact;
                        flight.hit.push((conn, life));
                        let amount = flight.damage();
                        let blocked = self.members[victim].member.gameplay.as_ref()
                            .is_some_and(|g| Self::shield_blocks_origin(&g.player, from));
                        if blocked {
                            self.credit_shield_block(source, victim, amount);
                            if blast {
                                if flight.armed() { self.projectile_blast(source, &flight, Some(victim), collision); }
                            }
                            finished = true;
                            break;
                        }
                        self.damage_player(source, victim, flight.weapon, PlayerHit { origin: flight.origin, impact,
                            part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
                        if blast {
                            if flight.armed() { self.projectile_blast(source, &flight, Some(victim), collision); }
                            finished = true;
                            break;
                        }
                    }
                    if finished { break; }
                    let radius = flight.config.radius + TARGET_RADIUS;
                    self.strike_course(source, |centre| segment_distance(centre, from, end) <= radius);
                    flight.position = end;
                    if let Some(hit) = defense {
                        self.damage_defense_hit(source, hit, flight.damage(), flight.weapon);
                        if blast && flight.armed() { self.projectile_blast(source, &flight, None, collision); }
                        finished = true;
                    } else if let Some((point, normal)) = wall {
                        if blast && flight.armed() { self.projectile_blast(source, &flight, None, collision); }
                        finished = !flight.bounce(point, normal);
                    } else if length == 0. { finished = true; }
                }
                if !finished && !flight.expired(now) { active.push(flight); }
            }
            self.members[source].member.gameplay.as_mut().expect("flight owner").player.abilities.projectiles = active;
        }
    }

    fn projectile_blast(&mut self, source: usize, flight: &super::super::skills::ballistic::Flight,
        direct: Option<usize>, collision: Option<&Collision>) {
        let blast = self.members[source].member.build.blasts[&flight.weapon];
        let source_conn = self.members[source].member.conn();
        if flight.config.round_scripts[1] != Id::NULL {
            let member = &mut self.members[source].member;
            let player = &mut member.gameplay.as_mut().expect("flight owner").player;
            let instance = player.inventory.instance();
            let frames = flight.impact_start(member.build, &mut member.ids, LOCAL_PLAYER, instance);
            self.members[source].send(("projectile-impact", frames), &self.log);
            // Observers need the impact graph too so they see and hear M79 explosions fired by bots or other players.
            for index in 0..self.members.len() {
                if index == source { continue; }
                let observer = &mut self.members[index].member;
                if !observer.ready { continue; }
                let Some(entity) = observer.remotes.get(&source_conn).and_then(Option::as_ref).map(|remote| remote.entity) else { continue; };
                let Some(gameplay) = observer.gameplay.as_mut() else { continue; };
                let instance = gameplay.player.inventory.instance();
                let frames = flight.impact_start(observer.build, &mut observer.ids, entity, instance);
                self.members[index].send(("projectile-impact", frames), &self.log);
            }
        }
        self.explode(source, flight.weapon, flight.position, blast, direct, None, collision);
    }

    /// Ground grenades whose fuse ended explode at their landing point.
    /// Accepts a sticky grenade's reported hit when it names a living soldier, as the thrower sees them, within
    /// `STICK_DISTANCE` of the hit; otherwise the grenade lands where its client predicted.
    pub(super) fn stuck_grenades(&mut self) {
        let opened = self.opened_checkpoints();
        const STICK_DISTANCE: f32 = 2.;
        for thrower in 0..self.members.len() {
            let Some(hits) = self.members[thrower].member.gameplay.as_ref().map(|gameplay| gameplay.player.abilities.pending_hits()) else { continue };
            for (index, grenade) in hits {
                let stuck = grenade.stuck.expect("pending hit");
                let member = &self.members[thrower].member;
                let direct = grenade.direct_damage();
                let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
                if let Some(direct) = direct {
                    let range = distance(grenade.origin, stuck.position);
                    let position_at = |time| super::super::skills::ballistic::throw_position(grenade.origin, grenade.direction, direct.speed, direct.mass, time);
                    let steps = stuck.flight_ms.div_ceil(25).max(1);
                    let now = member.server_clock();
                    if range > direct.range || stuck.flight_ms > now.saturating_sub(grenade.launch_at()) + REWIND_LIMIT_MS
                        || distance(position_at(stuck.flight_ms), stuck.position) > 1.
                        || collision.is_some_and(|map| (0..steps).any(|step| {
                        let from = position_at(stuck.flight_ms * step / steps);
                        let to = if step + 1 == steps { stuck.position } else { position_at(stuck.flight_ms * (step + 1) / steps) };
                        map.blocked(from, to, Query::Shot)
                    })) {
                        self.members[thrower].member.gameplay.as_mut().unwrap().player.abilities.resolve_hit(index, None, now);
                        continue;
                    }
                }
                if let Some(direct) = direct {
                    let device = self.members.iter().enumerate().find_map(|(owner, seat)| {
                        let deployment = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
                        let team = member.team?;
                        if deployment.team(seat.member.team).is_none_or(|side| side == team) { return None; }
                        let entity = member.remotes.get(&seat.member.conn())?.as_ref()?.deployment_entity(deployment.instance)?;
                        if entity != stuck.entity { return None; }
                        // Match the final arc segment to the device's authored panels, allowing the
                        // same impact-position tolerance as the soldier check.
                        let from = super::super::skills::ballistic::throw_position(grenade.origin, grenade.direction,
                            direct.speed, direct.mass, stuck.flight_ms.saturating_sub(25));
                        let length = distance(from, stuck.position);
                        if length == 0. { return None; }
                        let end = std::array::from_fn(|axis| stuck.position[axis] + (stuck.position[axis] - from[axis]) * (0.85 / length));
                        let (_, travel) = deployment.hit_segment(from, end)?;
                        ((travel - length).abs() <= 0.85).then_some(owner)
                    });
                    if let Some(owner) = device {
                        let now = self.members[thrower].member.server_clock();
                        self.members[thrower].member.gameplay.as_mut().unwrap().player.abilities.resolve_hit(index, None, now);
                        self.damage_deployment(thrower, owner, direct.damage, grenade.weapon(), None);
                        continue;
                    }
                }
                let victim = member.remotes.iter().find(|(_, remote)| remote.as_ref().is_some_and(|remote| remote.entity == stuck.entity)).map(|(&conn, _)| conn)
                    .and_then(|conn| self.members.iter().position(|seat| seat.member.conn() == conn))
                    .and_then(|victim| {
                        let player = &self.members[victim].member.gameplay.as_ref()?.player;
                        let feet = player.position.position;
                        let nearest = [feet[0], stuck.position[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
                        let matches = if direct.is_some() {
                            player.positions(self.members[victim].member.server_clock()).any(|(age, feet)| {
                                let nearest = [feet[0], stuck.position[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
                                age <= REWIND_LIMIT_MS && distance(stuck.position, nearest) <= 0.85
                            })
                        } else { distance(stuck.position, nearest) <= STICK_DISTANCE };
                        (player.alive() && (direct.is_none() || member.team.is_some() && self.members[victim].member.team.is_some_and(|team| Some(team) != member.team))
                            && matches)
                            .then_some((self.members[victim].member.conn(), feet))
                    });
                let now = self.members[thrower].member.server_clock();
                let gameplay = self.members[thrower].member.gameplay.as_mut().expect("checked above");
                gameplay.player.abilities.resolve_hit(index, victim, now);
                if direct.is_some() && victim.is_none() { self.strike_course(thrower, |centre| distance(centre, stuck.position) <= THROWN_REACH); }
                self.log.event("sticky-hit", json!({"instance": self.id, "thrower": thrower, "victim": victim.map(|(victim, _)| victim)}));
            }
        }
    }

    pub(super) fn grenade_blasts(&mut self) {
        let opened = self.opened_checkpoints();
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let build = member.build;
            let collision = member.match_plan().and_then(|plan| collision::for_map(build, plan.map, opened));
            let collision = collision.as_ref();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            for grenade in gameplay.player.abilities.take_detonated() {
                let weapon = grenade.weapon();
                if let Some(direct) = grenade.direct_damage() {
                    if let Some((victim, _)) = grenade.stuck.and_then(|hit| hit.victim)
                        && let Some(victim) = self.members.iter().position(|seat| seat.member.conn() == victim)
                        && self.members[victim].member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive()) {
                        let team = self.members[source].member.team;
                        let impact = grenade.position();
                        if let Some(hit) = self.segment_defense_hit(team, None, grenade.origin, impact) {
                            self.damage_defense_hit(source, hit, direct.damage, weapon);
                        } else if self.members[victim].member.gameplay.as_ref()
                            .is_some_and(|g| Self::shield_blocks_origin(&g.player, grenade.origin)) {
                            self.credit_shield_block(source, victim, direct.damage);
                        } else {
                            self.damage_player(source, victim, weapon, PlayerHit { origin: grenade.origin, impact,
                                part: TargetPart::Body, amount: direct.damage, rewind: 0, melee: false, hard_headed: false });
                        }
                    } else {
                        let landed = grenade.position();
                        self.strike_course(source, |centre| distance(centre, landed) <= THROWN_REACH);
                    }
                    continue;
                }
                // A shot mine's blast belongs to its shooter.
                let source = grenade.shot_by.and_then(|by| self.members.iter().position(|seat| seat.member.conn() == by)).unwrap_or(source);
                // A stuck grenade explodes on its victim, wherever they went.
                let origin = grenade.stuck.and_then(|stuck| stuck.victim)
                    .and_then(|(victim, _)| self.members.iter().find(|seat| seat.member.conn() == victim))
                    .and_then(|seat| seat.member.gameplay.as_ref().map(|gameplay| above(gameplay.player.position.position, BODY_HEIGHT)))
                    .unwrap_or(grenade.blast_origin());
                self.explode(source, weapon, origin, build.blasts[&weapon], None, Some(grenade), collision);
            }
        }
    }

    /// An armed mine goes off when a living hostile soldier is within its trigger radius and in its sight.
    pub(super) fn mine_triggers(&mut self) {
        let opened = self.opened_checkpoints();
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            let now = member.server_clock();
            let team = member.team;
            let Some(gameplay) = member.gameplay.as_ref() else { continue; };
            let mines = gameplay.player.abilities.armed_mines(now);
            if mines.is_empty() || team.is_none() { continue; }
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let triggered: Vec<Id> = mines.into_iter().filter(|&(_, position, radius)| {
                let origin = above(position, 0.1);
                self.members.iter().any(|seat| {
                    let Some(player) = seat.member.gameplay.as_ref().map(|gameplay| &gameplay.player) else { return false };
                    let body = above(player.position.position, BODY_HEIGHT);
                    seat.member.team.is_some_and(|other| Some(other) != team) && player.alive()
                        && distance(origin, body) <= radius && collision.is_none_or(|map| !map.blocked(origin, body, Query::Sight))
                })
            }).map(|(instance, _, _)| instance).collect();
            if triggered.is_empty() { continue; }
            let member = &mut self.members[owner].member;
            let build = member.build;
            let gameplay = member.gameplay.as_mut().expect("checked above");
            let mut frames = Vec::new();
            for instance in triggered { frames.extend(gameplay.player.abilities.trigger_mine(build, instance, &member.ids, now)); }
            self.members[owner].send(("mine-triggered", frames), &self.log);
            self.show(owner);
        }
    }

    /// A hostile bullet that passes a placed mine destroys it. Clients neither stop bullets at mines nor report
    /// them as hit entities, so the server tests each bullet's path, from its origin to its first contact,
    /// against the mine.
    pub(super) fn shoot_mines(&mut self, shooter: usize, shot: &super::super::gameplay::AcceptedShot) {
        /// How close a bullet path must pass the mine's centre, a little above where it landed.
        const MINE_HIT_RADIUS: f32 = 0.3;
        const MINE_CENTRE_HEIGHT: f32 = 0.05;
        let (shooter_conn, team) = (self.members[shooter].member.conn(), self.members[shooter].member.team);
        if team.is_none() { return; }
        let paths: Vec<([f32; 3], [f32; 3])> = shot.action.rays.iter().filter(|ray| ray.shot.is_some())
            .filter_map(|ray| Some((ray.origin?, ray.hits.first().map_or(ray.end, |hit| hit.impact)))).collect();
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            if member.team.is_none() || member.team == team { continue; }
            let Some(gameplay) = member.gameplay.as_ref() else { continue };
            let struck = |placed: Vec<(Id, [f32; 3])>| -> Vec<Id> { placed.into_iter()
                .filter(|&(_, at)| paths.iter().any(|&(from, to)| segment_distance(above(at, MINE_CENTRE_HEIGHT), from, to) <= MINE_HIT_RADIUS))
                .map(|(instance, _)| instance).collect() };
            let (mines, charges) = (struck(gameplay.player.abilities.placed_mines()), struck(gameplay.player.abilities.placed_c4()));
            if mines.is_empty() && charges.is_empty() { continue; }
            let member = &mut self.members[owner].member;
            let (build, now) = (member.build, member.server_clock());
            let gameplay = member.gameplay.as_mut().expect("checked above");
            let mut frames = Vec::new();
            for &instance in &mines {
                frames.extend(gameplay.player.abilities.shoot_mine(build, instance, shooter_conn, &member.ids, now));
            }
            for &instance in &charges {
                frames.extend(gameplay.player.abilities.shoot_c4(build, instance, shooter_conn, &member.ids, now));
            }
            self.log.event("mine-shot", json!({"instance": self.id, "owner": member.conn(), "shooter": shooter_conn,
                "mines": mines.len(), "c4": charges.len()}));
            self.members[owner].send(("mine-shot", frames), &self.log);
            self.show(owner);
        }
    }

    /// Starts the flashbang's look-at script on every soldier it may blind: everyone alive in range with a line of
    /// sight, teammates and the thrower included (hearing loss, shake). The victim's client reports its camera, and
    /// the server blinds the thrower and hostile victims from that (`Gameplay::on_flash_camera`): the `Blind` rule
    /// keeps its owner (`myOwner` default TRUE) and filters out friendlies.
    pub(super) fn flash_victims(&mut self) {
        let opened = self.opened_checkpoints();
        use super::super::skills::{Argument, StartRequest};
        let flashes: Vec<(usize, super::super::skills::Grenade, Id)> = self.members.iter_mut().enumerate().flat_map(|(index, seat)| {
            let flashes = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.take_flashes());
            flashes.into_iter().map(move |(grenade, impact)| (index, grenade, impact))
        }).collect();
        let mut hits = Vec::new();
        for (source, grenade, impact) in flashes {
            let crate::content::GrenadeEffect::Flash(flash) = grenade.effect else { continue };
            // Observers need the impact graph before the answer below.
            self.show(source);
            let member = &self.members[source].member;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let position = grenade.position();
            let origin = above(position, 0.5);
            let (thrower, team) = (member.conn(), member.team);
            for (victim, seat) in self.members.iter_mut().enumerate() {
                let member = &mut seat.member;
                let (build, now) = (member.build, member.server_clock());
                let blinds = victim == source || team.is_some() && member.team.is_some() && member.team != team;
                let reaches = |gameplay: &super::super::gameplay::Gameplay| {
                    let eyes = above(gameplay.player.position.position, EYE_HEIGHT);
                    gameplay.player.alive() && distance(origin, eyes) <= flash.radius
                        && !collision.is_some_and(|map| map.blocked(origin, eyes, Query::Sight))
                };
                if let Some(brain) = &member.brain {
                    if blinds && let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| reaches(gameplay)) {
                        let heading = brain.heading();
                        let camera = above(gameplay.player.position.position, EYE_HEIGHT);
                        let applied = gameplay.blind_bot(build, &mut member.ids, flash, position, camera,
                            [heading.sin(), 0., heading.cos()], now);
                        if applied && victim != source {
                            hits.push((thrower, member.conn(), grenade.weapon(), position, camera));
                        }
                    }
                    continue;
                }
                let source_agent = if victim == source { Some(LOCAL_PLAYER) } else {
                    member.remotes.get(&thrower).and_then(|remote| remote.as_ref()).map(|remote| remote.entity)
                };
                let Some(source_agent) = source_agent else { continue };
                let graph = if victim == source { Some(impact) } else {
                    member.remotes.get_mut(&thrower).and_then(|remote| remote.as_mut()?.take_flash(impact))
                };
                let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| reaches(gameplay)) else {
                    // The look-at script plays the blast for the soldiers it reaches; everyone else sees and hears it
                    // from the impact graph, which waits for this answer.
                    if member.brain.is_none() && let (Some(graph), Some(node)) = (graph, flash.explosion_node) {
                        let frames = super::super::events::wait_for_source(build, source_agent, graph, node, &member.ids);
                        seat.send(("flash-blast", frames), &self.log);
                    }
                    continue;
                };
                let instance = gameplay.player.inventory.instance();
                gameplay.flash_looks.push(super::super::talents::FlashLook { instance, flash, position, blinds,
                    grenade: (victim != source).then_some((thrower, grenade.weapon())), until: now + 5000 });
                let mut frames = super::super::events::announce(build, &mut member.ids, &[flash.look_at_script, instance]);
                frames.extend(StartRequest { actor: LOCAL_PLAYER, scripts: [flash.look_at_script, Id::NULL, Id::NULL], instance,
                    arguments: vec![
                        Argument { type_name: "float3".to_owned(), text: format!("{} {} {}", position[0], position[1], position[2]) },
                        Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", source_agent.to_guid()) },
                        Argument { type_name: "SkillScriptDeployInfoIdDataType".to_owned(),
                            text: format!("{{ ThrowId = {}, Type = \"Ballistic\", }}", grenade.throw_id()) },
                    ], flags: 0, reused_instance: false }.message(&member.ids, build));
                seat.send(("flash-look", frames), &self.log);
            }
        }
        let shield_flashes: Vec<(usize, super::super::skills::flash_shield::FlashPulse)> = self.members.iter_mut().enumerate().flat_map(|(index, seat)| {
            let flashes = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.take_flash_shield_flashes());
            flashes.into_iter().map(move |pulse| (index, pulse))
        }).collect();
        for (source, pulse) in shield_flashes {
            let member = &self.members[source].member;
            let Some(gameplay) = member.gameplay.as_ref() else { continue };
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let pos = gameplay.player.position.position;
            let heading = gameplay.player.position.angle;
            let origin = above(pos, BODY_HEIGHT);
            let flash = pulse.as_content_flash();
            let (thrower, team) = (member.conn(), member.team);
            for (victim, seat) in self.members.iter_mut().enumerate() {
                if victim == source { continue; }
                let member = &mut seat.member;
                if team.is_none() || member.team.is_none() || member.team == team { continue; }
                let (build, now) = (member.build, member.server_clock());
                let Some(source_agent) = member.remotes.get(&thrower).and_then(|remote| remote.as_ref()).map(|remote| remote.entity) else { continue };
                let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.player.alive()) else { continue };
                let victim_pos = gameplay.player.position.position;
                let eyes = above(victim_pos, BODY_HEIGHT);
                if !pulse.in_cone(pos, heading, victim_pos) || collision.is_some_and(|map| map.blocked(origin, eyes, Query::Sight)) { continue; }
                if let Some(brain) = &member.brain {
                    let vheading = brain.heading();
                    let camera = above(victim_pos, EYE_HEIGHT);
                    gameplay.blind_bot(build, &mut member.ids, flash, origin, camera, [vheading.sin(), 0., vheading.cos()], now);
                    continue;
                }
                let instance = gameplay.player.inventory.instance();
                gameplay.flash_looks.push(super::super::talents::FlashLook { instance, flash, position: origin, blinds: true, grenade: None, until: now + 5000 });
                let mut frames = super::super::events::announce(build, &mut member.ids, &[flash.look_at_script, instance]);
                frames.extend(StartRequest { actor: LOCAL_PLAYER, scripts: [flash.look_at_script, Id::NULL, Id::NULL], instance,
                    arguments: vec![
                        Argument { type_name: "float3".to_owned(), text: format!("{} {} {}", origin[0], origin[1], origin[2]) },
                        Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", source_agent.to_guid()) },
                        Argument { type_name: "SkillScriptDeployInfoIdDataType".to_owned(),
                            text: "{ ThrowId = 0, Type = \"Quick\", }".to_owned() },
                    ], flags: 0, reused_instance: false }.message(&member.ids, build));
                seat.send(("flash-look", frames), &self.log);
            }
        }
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (build, now) = (member.build, member.server_clock());
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let target = member.conn;
            let position = above(gameplay.player.position.position, BODY_HEIGHT);
            hits.extend(gameplay.flash_hits.drain(..).map(|(thrower, weapon, origin)| (thrower, target, weapon, origin, position)));
            if member.brain.is_some() {
                gameplay.blind = gameplay.blind.filter(|blind| now < blind.until);
                continue;
            }
            let frames = super::super::talents::Blind::tick(&mut gameplay.blind, build, &mut gameplay.player.inventory, &mut member.ids, now);
            if !frames.is_empty() { seat.send(("flash-blind", frames), &self.log); }
        }
        for (thrower, victim, weapon, origin, position) in hits {
            self.log.event("flash-hit", json!({"instance": self.id, "thrower": thrower, "victim": victim}));
            let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == thrower) else { continue };
            let member = &mut seat.member;
            member.count_stat(super::super::progression::challenge_stat::DEVICE_STATUSES, 1);
            if member.brain.is_some() { continue; }
            let Some(target) = member.remotes.get(&victim).and_then(|remote| remote.as_ref()).map(|remote| remote.entity) else { continue };
            let hit = super::super::damage_feedback::Hit { source: LOCAL_PLAYER, target, weapon, origin, position,
                part: crate::content::TargetPart::Body, damage: 0., health_lost: 1, killed: false };
            let frames = hit.message_with_options(member.build, &mut member.ids, super::super::damage_feedback::COMBAT_SOURCE_SKILLSCRIPT,
                super::super::damage_feedback::DAMAGE_TYPE_PHYSICAL, true);
            seat.send(("flash-hit", frames), &self.log);
        }
    }

    /// Renews the smoke status on every living soldier inside a cloud, as its `AreaOfEffect` does each 0.1 s.
    pub(super) fn smoke_clouds(&mut self) {
        let clouds: Vec<([f32; 3], Id, crate::content::Smoke)> = self.members.iter_mut().flat_map(|seat| {
            let now = seat.member.server_clock();
            seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.smoke_clouds(now))
        }).collect();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (build, now) = (member.build, member.server_clock());
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let feet = gameplay.player.position.position;
            let inside = gameplay.player.alive().then(|| clouds.iter().find(|(at, item, _)|
                build.smoke_clouds[item].contains(*at, feet, SOLDIER_HEIGHT)).map(|&(_, _, smoke)| smoke)).flatten();
            let frames = smoke_status(build, &mut member.ids, &mut gameplay.player.inventory, inside, &mut gameplay.smoked, now);
            if !frames.is_empty() { seat.send(("smoke-status", frames), &self.log); }
        }
    }

    /// Damages hostile soldiers and devices around `origin` unless a wall is between; `direct` was already hit.
    /// A grenade's own thrower is hurt too, except by a mine: its graph damages only the soldiers the server lists
    /// and spares crouched ones.
    pub(super) fn explode(&mut self, source: usize, weapon: Id, origin: [f32; 3], blast: crate::content::Blast,
        direct: Option<usize>, grenade: Option<super::super::skills::Grenade>, collision: Option<&Collision>) {
        let mine = grenade.and_then(|grenade| match grenade.effect { crate::content::GrenadeEffect::Mine(mine) => Some(mine), _ => None });
        // A shot mine's graph (`MineDestroyed`) deals its full damage, crouched or not.
        let spares_crouched = mine.filter(|_| grenade.is_some_and(|grenade| grenade.shot_by.is_none()));
        let hurts_source = grenade.is_some() && mine.is_none();
        let stuck_victim = grenade.and_then(|g| g.stuck).and_then(|s| s.victim).map(|(conn, _)| conn);
        let team = self.members[source].member.team;
        let mut shield_blocks = Vec::new();
        let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
            if index == source && !hurts_source || direct == Some(index) || team.is_none() || seat.member.team.is_none()
                || index != source && seat.member.team == team { return None; }
            let player = &seat.member.gameplay.as_ref()?.player;
            let impact = above(player.position.position, BODY_HEIGHT);
            let feet = player.position.position;
            let nearest = [feet[0], origin[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
            let damage = blast.damage((distance(origin, nearest) - SOLDIER_RADIUS).max(0.));
            let damage = match spares_crouched { Some(mine) if player.crouched && damage > 0. => mine.crouched_damage, _ => damage };
            if !player.alive() || damage <= 0.
                || collision.is_some_and(|map| map.blocked(origin, impact, Query::Shot) || map.blocked(origin, impact, Query::Sight))
                || (index != source && self.segment_defense_hit(team, None, origin, impact).is_some()) {
                return None;
            }
            // A raised handheld shield facing a non-stuck frontal blast absorbs it.
            if stuck_victim != Some(seat.member.conn()) && index != source && Self::shield_blocks_origin(player, origin) {
                shield_blocks.push((index, damage));
                return None;
            }
            Some((index, impact, damage))
        }).collect();
        for (victim, impact, amount) in victims {
            self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
        }
        for (victim, amount) in shield_blocks {
            self.credit_shield_block(source, victim, amount);
        }
        self.blast_course(source, origin, blast);
        for owner in 0..self.members.len() {
            let Some(center) = self.members[owner].member.gameplay.as_ref().and_then(|g| {
                (g.player.alive()
                    && self.members[owner].member.team.is_some_and(|t| Some(t) != team)
                    && g.player.abilities.equipped.and_then(|e| e.object()).is_some())
                    .then(|| above(g.player.position.position, 1.0))
            }) else { continue; };
            let surface_dist = (distance(origin, center) - AEGIS_DOME_RADIUS).max(0.);
            let amount = blast.damage(surface_dist);
            if amount <= 0. || collision.is_some_and(|map| map.blocked(origin, center, Query::Shot)) { continue; }
            self.damage_skill_object(source, owner, amount, weapon, None);
        }
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(deployment) = gameplay.player.abilities.deployment.filter(|d| d.linked() && d.alive() && !d.expired(now)
                && d.team(member.team).is_some_and(|t| Some(t) != team)) else { continue; };
            let at = deployment.position();
            let amount = blast.damage(distance(origin, at));
            if amount <= 0. || collision.is_some_and(|map| map.blocked(origin, at, Query::Shot)) { continue; }
            let before = deployment.remaining_health();
            let destroyed = gameplay.player.abilities.damage_deployment(amount, now);
            let frames = gameplay.player.abilities.deployment.expect("damaged device").health(member.build,
                gameplay.player.snapshot_clock(member.build, now), &member.ids);
            let owner_conn = member.conn();
            self.members[owner].send(("projectile-device-damage", frames), &self.log);
            self.confirm_deployment_hit(source, owner_conn, deployment, weapon, at, before.min(amount), destroyed);
            self.count_device_damage(source, weapon, before.min(amount));
            if destroyed { self.credit_destroyed(source, owner, deployment); }
            self.show(owner);
        }
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            if !member.team.is_some_and(|t| Some(t) != team) { continue; }
            let Some(gameplay) = &member.gameplay else { continue; };
            let wires: Vec<_> = gameplay.player.abilities.active_shock_wires().iter()
                .map(|wire| (wire.object, wire.position, wire.hit_distance(origin)))
                .collect();
            for (object, pos, dist) in wires {
                let amount = blast.damage(dist);
                if amount <= 0. || collision.is_some_and(|map| map.blocked(origin, above(pos, 0.25), Query::Shot)) {
                    continue;
                }
                self.damage_shock_wire_by(source, owner, object, amount, weapon);
            }
        }
    }
}

/// Where a segment comes down through a level floor, with the floor's normal.
fn floor_contact(from: [f32; 3], to: [f32; 3], floor: f32) -> Option<([f32; 3], [f32; 3])> {
    if from[1] <= floor || to[1] > floor { return None; }
    let fraction = (from[1] - floor) / (from[1] - to[1]);
    Some((std::array::from_fn(|i| from[i] + fraction * (to[i] - from[i])), [0., 1., 0.]))
}

/// How far from the middle of a course target a thrown blade may end that hit it.
const THROWN_REACH: f32 = TARGET_RADIUS + 0.2;

fn segment_distance(point: [f32; 3], from: [f32; 3], to: [f32; 3]) -> f32 {
    let along = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let length = along.iter().map(|v| v * v).sum::<f32>();
    let t = if length > 0. { ((0..3).map(|i| (point[i] - from[i]) * along[i]).sum::<f32>() / length).clamp(0., 1.) } else { 0. };
    distance(point, std::array::from_fn(|i| from[i] + t * along[i]))
}

/// Starts, renews or ends a soldier's smoke status.
fn smoke_status(build: &crate::build::Build, ids: &mut crate::wire::IdTable, inventory: &mut super::super::inventory::Inventory,
    inside: Option<crate::content::Smoke>, status: &mut Option<(Id, Id, u64)>, now: u64) -> Vec<u8> {
    use super::super::events::{self, TalentRuleState};
    match (inside, *status) {
        // Renew halfway, so the status never lapses between ticks.
        (Some(smoke), Some((instance, _, until))) if until <= now + smoke.status_ms / 2 => {
            *status = Some((instance, smoke.status_action, now + smoke.status_ms));
            events::talent_rule(build, LOCAL_PLAYER, instance, smoke.status_action, TalentRuleState::Refresh { remaining_ms: smoke.status_ms }, ids)
        }
        (Some(smoke), None) => {
            let instance = inventory.instance();
            *status = Some((instance, smoke.status_action, now + smoke.status_ms));
            let mut frames = events::announce(build, ids, &[smoke.status_action, instance]);
            frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, smoke.status_action, TalentRuleState::Activate { remaining_ms: smoke.status_ms }, ids));
            frames
        }
        // End it while it still runs: a lapsed status keeps hiding enemy outlines from its soldier (S2, live).
        (None, Some((instance, action, _))) => {
            *status = None;
            events::talent_rule(build, LOCAL_PLAYER, instance, action, TalentRuleState::End, ids)
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{segment_distance, segment_enters_sphere, Instance};

    #[test]
    fn a_round_stops_where_it_comes_down_on_the_floor() {
        assert_eq!(super::floor_contact([0., 26., 0.], [2., 24., 4.], 25.), Some(([1., 25., 2.], [0., 1., 0.])));
        assert_eq!(super::floor_contact([0., 26., 0.], [2., 25.5, 4.], 25.), None, "still above");
        assert_eq!(super::floor_contact([0., 24.9, 0.], [2., 24., 4.], 25.), None, "already below");
    }

    #[test]
    fn a_bullet_path_passes_a_point_at_its_closest_approach() {
        assert_eq!(segment_distance([5., 0.2, 0.], [0., 0., 0.], [10., 0., 0.]), 0.2);
        // Beyond either end the nearest point is that end.
        assert_eq!(segment_distance([12., 0., 0.], [0., 0., 0.], [10., 0., 0.]), 2.);
        assert_eq!(segment_distance([1., 1., 1.], [1., 1., 1.], [1., 1., 1.]), 0.);
    }

    #[test]
    fn aegis_dome_intercepts_incoming_rays_from_outside_and_lets_outgoing_rays_pass() {
        let center = [10., 1., 0.];
        let hit = segment_enters_sphere([0., 1., 0.], [10., 1., 0.], center, 3.).expect("outside ray enters dome");
        assert!((hit.1 - 7.).abs() < 1e-3);
        assert!((hit.0 - 0.7).abs() < 1e-3);
        assert!(segment_enters_sphere([9., 1., 0.], [20., 1., 0.], center, 3.).is_none(), "origin inside dome passes out");
        assert!(segment_enters_sphere([0., 1., 0.], [6., 1., 0.], center, 3.).is_none(), "short ray stops before dome");
        assert!(segment_enters_sphere([0., 1., 5.], [20., 1., 5.], center, 3.).is_none(), "miss");
    }

    #[test]
    fn blitz_shield_blocks_frontal_turret_origin_only() {
        let mut player = super::super::super::player::Player::new(None, std::collections::HashMap::new());
        player.position.position = [10., 0., 0.];
        player.position.angle = -std::f32::consts::FRAC_PI_2; // facing -X toward [0, 0, 0]
        assert!(!Instance::shield_blocks_origin(&player, [0., 1., 0.]));
        let (blitz, field) = crate::content::get().factions.values().flat_map(|f| f.abilities.iter().copied()).find_map(|id| match crate::content::get().ability(id)?.mechanic {
            Some(crate::content::Mechanic::DeployedField(field))
                if matches!(field.effect, crate::content::FieldEffect::Shield { .. }) => Some((id, field)),
            _ => None,
        }).expect("Blitz Shield");
        player.abilities.ability_field = Some(super::super::super::skills::Field::accepted(
            blitz, field, super::Id { low: 0x555, high: 1 }, [10., 0., 0.], 1000,
        ));
        assert!(Instance::shield_blocks_origin(&player, [0., 1., 0.]), "frontal turret shot is blocked");
        assert!(!Instance::shield_blocks_origin(&player, [20., 1., 0.]), "flanking shot from behind passes");
    }
}
