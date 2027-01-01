//! Which soldiers a player's shot damages: the checks of the hits its client reported, and the rays that friendly
//! soldiers or barriers stopped in that client.
use std::collections::hash_map::Entry;

use super::*;
use super::super::actions::{ProjectileHit, ProjectileRay};
use super::super::gameplay::AcceptedShot;
use super::super::plausibility::PoseSample;
use super::super::{player::Player, practice_targets, skills::Deployment};

/// How far a ray flies on past a friendly contact.
const PASSTHROUGH_RANGE: f32 = 150.;
/// A standing soldier, for the rays the server casts itself.
const SOLDIER_BODY: f32 = 1.8;
const SOLDIER_RADIUS: f32 = 0.38;

struct ShotCheck<'a> {
    instance: &'a Instance,
    sender: &'a Member,
    shot: &'a AcceptedShot,
    weapon: &'a crate::build::WeaponCombat,
    collision: Option<Collision>,
    /// Where the shooter was while the shot can have been fired.
    trail: Vec<[f32; 3]>,
    /// Living enemies: the shooter's ID for them, their seat and whether they ignore the headshot multiplier.
    victims: Vec<(Id, usize, bool)>,
    teammates: Vec<Id>,
    hostile_barriers: Vec<Deployment>,
    friendly_barriers: Vec<(Id, Deployment)>,
    rtt: u64,
    jitter: u64,
    target_rewind: u64,
    max_rewind: u64,
    debug: bool,
}

/// A hit on the soldier in seat `victim`; its shield absorbs a `shielded` one.
struct Landing {
    victim: usize,
    hit: PlayerHit,
    shielded: bool,
}

#[derive(Default)]
struct Landed {
    hits: HashMap<usize, PlayerHit>,
    shield_hits: Vec<(usize, PlayerHit)>,
    refused: Vec<Refused>,
}

/// A reported hit on the soldier in seat `victim` that the checks doubt.
pub(super) struct Refused {
    pub reason: &'static str,
    pub victim: usize,
    pub origin: [f32; 3],
    pub impact: [f32; 3],
}

impl Landed {
    fn add(&mut self, Landing { victim, hit, shielded }: Landing) {
        if shielded {
            self.shield_hits.push((victim, hit));
            return;
        }
        match self.hits.entry(victim) {
            Entry::Vacant(entry) => { entry.insert(hit); }
            Entry::Occupied(mut entry) => {
                let known = entry.get_mut();
                known.amount += hit.amount;
                if hit.part == TargetPart::Head { (known.part, known.hard_headed) = (hit.part, hit.hard_headed); }
            }
        }
    }
}

fn direction(from: [f32; 3], to: [f32; 3]) -> Option<[f32; 3]> {
    let line: [f32; 3] = std::array::from_fn(|axis| to[axis] - from[axis]);
    let length = line.iter().map(|v| v * v).sum::<f32>().sqrt();
    (length > 1e-3).then(|| line.map(|v| v / length))
}

fn along(origin: [f32; 3], dir: [f32; 3], range: f32) -> [f32; 3] {
    std::array::from_fn(|axis| origin[axis] + dir[axis] * range)
}

/// Where a ray from outside enters the Aegis dome around `center`.
fn enters_dome(origin: [f32; 3], dir: [f32; 3], center: [f32; 3]) -> Option<f32> {
    let from: [f32; 3] = std::array::from_fn(|axis| origin[axis] - center[axis]);
    let c = from[0] * from[0] + from[1] * from[1] + from[2] * from[2] - AEGIS_DOME_RADIUS * AEGIS_DOME_RADIUS;
    let b = from[0] * dir[0] + from[1] * dir[1] + from[2] * dir[2];
    let root = b * b - c;
    if c <= 0. || root < 0. { return None; }
    Some(-b - root.sqrt()).filter(|&range| range > 0.)
}

/// Where a ray enters a soldier in `pose`: its range, and the height above the feet scaled to a standing soldier.
fn enters_soldier(origin: [f32; 3], dir: [f32; 3], pose: &PoseSample) -> Option<(f32, f32)> {
    let feet = pose.position;
    let scale = if pose.crouched { super::super::bots::CROUCHED_SCALE } else { 1. };
    let (dx, dz) = (origin[0] - feet[0], origin[2] - feet[2]);
    let a = dir[0] * dir[0] + dir[2] * dir[2];
    if a < 1e-6 { return None; }
    let b = 2. * (dx * dir[0] + dz * dir[2]);
    let c = dx * dx + dz * dz - SOLDIER_RADIUS * SOLDIER_RADIUS;
    let root = b * b - 4. * a * c;
    if root < 0. { return None; }
    let range = (-b - root.sqrt()) / (2. * a);
    let height = origin[1] + dir[1] * range - feet[1];
    (0. ..=SOLDIER_BODY * scale).contains(&height).then_some((range, height / scale))
}

fn part_at(height: f32) -> TargetPart {
    match height {
        y if y >= 1.5 => TargetPart::Head,
        y if y >= 1.15 => TargetPart::UpperBody,
        y if y >= 0.9 => TargetPart::MiddleBody,
        y if y >= 0.7 => TargetPart::LowerBody,
        y if y >= 0.4 => TargetPart::UpperLegs,
        _ => TargetPart::LowerLegs,
    }
}

/// Whether the shield of a soldier in `pose` faces `origin`.
fn shield_faces(pose: &PoseSample, origin: [f32; 3]) -> bool {
    let (x, z) = (origin[0] - pose.position[0], origin[2] - pose.position[2]);
    pose.shield.is_some() && (pose.heading.sin() * x + pose.heading.cos() * z) / x.hypot(z).max(1e-4) > 0.15
}

impl<'a> ShotCheck<'a> {
    fn new(instance: &'a Instance, shooter: usize, shot: &'a AcceptedShot) -> Option<Self> {
        let sender = &instance.members[shooter].member;
        let team = sender.team?;
        let weapon = sender.build.combat.weapons.get(&shot.action.item_type)?;
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { return None; }
        let player = &sender.gameplay.as_ref().expect("a shooter plays").player;
        let (rtt, jitter) = (sender.latency.rtt(), player.arrivals.jitter());
        let (target_rewind, max_rewind) = if instance.instances.lag_compensation {
            plausibility::lag_comp_window(rtt, jitter)
        } else {
            (0, plausibility::rewind(rtt, jitter))
        };
        let mut check = Self { instance, sender, shot, weapon, rtt, jitter, target_rewind, max_rewind,
            collision: sender.match_plan().and_then(|plan| collision::for_map(sender.build, plan.map, instance.opened_checkpoints())),
            trail: player.positions(sender.server_clock()).filter(|&(age, _)| age <= SHOOTER_WINDOW_MS + shot.held).map(|(_, at)| at).collect(),
            victims: Vec::new(), teammates: Vec::new(), hostile_barriers: Vec::new(), friendly_barriers: Vec::new(),
            debug: instance.instances.netcode_debug && sender.brain.is_none() };
        // A dead shooter's round: how long after the death it was fired, half a round trip before it arrived.
        let late = shot.late.map(|arrived| arrived - (rtt / 2) as i64);
        let reached = |victim: &Member| late.is_none_or(|fired| plausibility::late_round_hits(fired, victim.brain.is_some()));
        if let Some(fired) = late {
            for hit in shot.action.rays.iter().flat_map(|ray| &ray.hits) {
                let Some(victim) = instance.members.iter().map(|seat| &seat.member)
                    .find(|member| check.remote(member).is_some_and(|remote| remote.entity == hit.entity)) else { continue; };
                instance.log.event("late-round", json!({"instance": instance.id, "shooter": sender.conn(), "victim": victim.conn(),
                    "bot": victim.brain.is_some(), "firedAfterDeathMs": fired, "counts": reached(victim)}));
            }
        }
        for (index, Seat { member, .. }) in instance.members.iter().enumerate() {
            let Some(player) = member.gameplay.as_ref().map(|gameplay| &gameplay.player) else { continue; };
            if let Some(remote) = check.remote(member) && player.alive() {
                if member.team == Some(team) {
                    check.teammates.push(remote.entity);
                } else if member.team.is_some() && reached(member) {
                    check.victims.push((remote.entity, index, player.ignores_headshot_multiplier()));
                }
            }
            let Some(device) = player.abilities.deployment.filter(|device| device.blocking()) else { continue; };
            let Some(device_team) = device.team(member.team) else { continue; };
            if device_team != team {
                check.hostile_barriers.push(device);
            } else if instance.instances.collision_improvements {
                let entity = if index == shooter { Some(device.entity) } else {
                    check.remote(member).and_then(|remote| remote.deployment_entity(device.instance))
                };
                if let Some(entity) = entity { check.friendly_barriers.push((entity, device)); }
            }
        }
        Some(check)
    }

    /// The shooter's view of another member.
    fn remote(&self, member: &Member) -> Option<&'a Remote> { self.sender.remotes.get(&member.conn())?.as_ref() }

    fn player(&self, victim: usize) -> &'a Player {
        &self.instance.members[victim].member.gameplay.as_ref().expect("a victim plays").player
    }

    fn run(&self) -> Landed {
        let mut landed = Landed::default();
        for ray in &self.shot.action.rays {
            let (Some(_), Some(origin)) = (ray.shot, ray.origin) else { continue; };
            let struck = struck_soldiers(&ray.hits, &self.victims, self.weapon.penetrates_soldiers);
            if struck.is_empty() {
                if let Some(landing) = self.passthrough(ray, origin) { landed.add(landing); }
                continue;
            }
            for (hit, victim, hard_headed) in struck {
                let Some(landing) = self.reported(ray, origin, hit, victim, hard_headed, &mut landed.refused) else { continue; };
                let shielded = landing.shielded;
                landed.add(landing);
                if shielded { break; }
            }
        }
        landed
    }

    fn damage(&self, range: f32, part: TargetPart, hard_headed: bool) -> f32 {
        if part == TargetPart::Head && hard_headed {
            practice_targets::base_damage(self.weapon, self.shot.bonus, range)
        } else {
            practice_targets::damage(self.weapon, self.shot.bonus, range, part)
        }
    }

    fn muzzle_offset(&self, origin: [f32; 3]) -> f32 {
        self.trail.iter().map(|&at| distance(origin, at)).fold(f32::INFINITY, f32::min)
    }

    /// Continues a ray stopped by a friendly contact, subject to the same world and shield checks.
    fn passthrough(&self, ray: &ProjectileRay, origin: [f32; 3]) -> Option<Landing> {
        let max_range = self.weapon.ranges[2] * (1. + self.shot.bonus.ranges[2]);
        let at_barrier = self.friendly_barriers.iter().any(|(entity, barrier)| stopped_at_barrier(ray, *entity, barrier, max_range));
        let contact = if at_barrier { Some(ray.end) } else {
            ray.hits.iter().find(|hit| self.teammates.contains(&hit.entity)).map(|hit| hit.impact)
        };
        let Some(contact) = contact.filter(|_| self.instance.instances.collision_improvements) else {
            if self.debug { self.log_near_miss(origin, ray.end); }
            return None;
        };
        if self.muzzle_offset(origin) > MUZZLE_TOLERANCE { return None; }
        if at_barrier && shot_violation(self.collision.as_ref(), &self.trail, origin, ray.end, contact).is_some() { return None; }
        let dir = direction(origin, ray.end).or_else(|| direction(origin, contact))?;
        let (range, victim, hard_headed, height, age, pose) =
            self.first_soldier(origin, dir, distance(origin, contact), self.free_range(origin, dir))?;
        let shielded = shield_faces(&pose, origin);
        let part = if shielded { TargetPart::Body } else { part_at(height) };
        let amount = self.damage(range, part, hard_headed);
        if amount <= 0. { return None; }
        let impact = along(origin, dir, range);
        if self.debug {
            let (current, rewound) = self.poses(victim);
            self.log("passthrough", victim, json!({
                "surface": if at_barrier { "friendly-mag-barrier" } else { "teammate" },
                "victimJitterMs": self.player(victim).arrivals.jitter(),
                "matchedRewindMs": age, "maxRewindMs": self.max_rewind,
                "origin": origin, "impact": impact, "victimCurrentFeet": current.position, "victimRewoundFeet": rewound.position,
                "rewindShiftMeters": distance(current.position, rewound.position),
                "part": format!("{part:?}"), "damage": amount, "hitShield": shielded,
            }));
        }
        Some(Landing { victim, shielded, hit: PlayerHit { origin, impact, part, amount, rewind: age, melee: false,
            hard_headed: part == TargetPart::Head && hard_headed } })
    }

    /// How far a ray flies before the map, a hostile barrier or an Aegis dome stops it.
    fn free_range(&self, origin: [f32; 3], dir: [f32; 3]) -> f32 {
        let far = along(origin, dir, PASSTHROUGH_RANGE);
        let wall = self.collision.as_ref().and_then(|collision| collision.impact(origin, far, Query::Round)).map_or(PASSTHROUGH_RANGE, |at| distance(origin, at));
        let barriers = self.hostile_barriers.iter().filter_map(|barrier| Some(barrier.hit_segment(origin, far)?.1));
        let domes = self.victims.iter().map(|&(_, victim, _)| self.player(victim))
            .filter(|player| player.abilities.equipped.and_then(|equipped| equipped.object()).is_some())
            .filter_map(|player| enters_dome(origin, dir, above(player.position.position, BODY_HEIGHT)));
        barriers.chain(domes).fold(wall, f32::min)
    }

    /// The nearest enemy a ray enters between `after` and `stop`: range, seat, whether hard headed, the height it
    /// enters at, and the age and pose it matched.
    fn first_soldier(&self, origin: [f32; 3], dir: [f32; 3], after: f32, stop: f32) -> Option<(f32, usize, bool, f32, u64, PoseSample)> {
        let mut best: Option<(f32, usize, bool, f32, u64, PoseSample)> = None;
        for &(_, victim, hard_headed) in &self.victims {
            for (age, pose) in self.candidate_poses(victim) {
                let Some((range, height)) = enters_soldier(origin, dir, &pose) else { continue; };
                if range <= after || range >= stop || best.is_some_and(|(nearest, ..)| range >= nearest) { continue; }
                best = Some((range, victim, hard_headed, height, age, pose));
            }
        }
        best
    }

    fn candidate_poses(&self, victim: usize) -> Vec<(u64, PoseSample)> {
        let clock = self.instance.members[victim].member.server_clock();
        let player = self.player(victim);
        if self.instance.instances.lag_compensation {
            let rewound = player.trail.sample_at(clock, self.target_rewind, player.current_pose(clock));
            return vec![(clock.saturating_sub(rewound.at), rewound)];
        }
        player.positions(clock).filter(|&(age, _)| age <= self.max_rewind).map(|(age, position)| (age, PoseSample {
            at: clock.saturating_sub(age), position, heading: player.position.angle, crouched: player.crouched,
            shield: player.abilities.shield_part(),
        })).collect()
    }

    /// The victim's pose now and at the target rewind.
    fn poses(&self, victim: usize) -> (PoseSample, PoseSample) {
        let clock = self.instance.members[victim].member.server_clock();
        let player = self.player(victim);
        let current = player.current_pose(clock);
        (current, player.trail.sample_at(clock, self.target_rewind, current))
    }

    /// The age of the victim's pose that a reported impact fits, or why none does; the pose and the impact's distance from it.
    fn match_pose(&self, victim: usize, current: PoseSample, impact: [f32; 3]) -> (Result<u64, &'static str>, PoseSample, f32) {
        let clock = self.instance.members[victim].member.server_clock();
        let player = self.player(victim);
        if !self.instance.instances.lag_compensation {
            let positions = player.positions(clock).collect::<Vec<_>>();
            let matched = rewound_impact(&positions, impact, self.max_rewind);
            let pose = matched.ok().map_or(current, |age| player.trail.sample_at(clock, age, current));
            return (matched, pose, distance(impact, pose.position));
        }
        let (age, pose, offset) = player.trail.closest_interpolated(clock, current, impact, self.max_rewind);
        if offset <= IMPACT_TOLERANCE { return (Ok(age), pose, offset); }
        let (_, older, older_offset) = player.trail.closest_interpolated(clock, current, impact, 1000);
        if older_offset <= IMPACT_TOLERANCE { (Err("rewind-limit"), older, older_offset) } else { (Err("impact-offset"), pose, offset) }
    }

    /// Checks a hit the client reported.
    fn reported(&self, ray: &ProjectileRay, origin: [f32; 3], hit: &ProjectileHit, victim: usize, hard_headed: bool,
        refused: &mut Vec<Refused>) -> Option<Landing> {
        let lag_comp = self.instance.instances.lag_compensation;
        let (current, rewound) = self.poses(victim);
        let (matched, matched_pose, matched_offset) = self.match_pose(victim, current, hit.impact);
        let shield = matched_pose.shield.filter(|_| lag_comp).or_else(|| self.player(victim).abilities.shield_part());
        let shielded = shield.is_some() && shield == hit.part;
        let part = if shielded { Some(TargetPart::Body) } else { hit.part.and_then(super::super::damage_feedback::part_of) };
        let range = distance(origin, hit.impact);
        let amount = part.map_or(0., |part| self.damage(range, part, hard_headed));
        let muzzle_offset = self.muzzle_offset(origin);
        let rejected = if part.is_none() || amount <= 0. {
            Some("part")
        } else if muzzle_offset > MUZZLE_TOLERANCE {
            Some("muzzle-offset")
        } else {
            matched.err().or_else(|| shot_violation(self.collision.as_ref(), &self.trail, origin, ray.end, hit.impact))
        };
        // Log mode lets refused hits count, to tune the checks against real matches.
        let blocked = rejected.is_some_and(|reason| reason == "part" || self.instance.instances.hit_checks == HitChecks::Block);
        if self.debug {
            self.log(if rejected.is_some() { "rejected" } else { "direct" }, victim, json!({
                "blocked": blocked, "rejectReason": rejected, "victimJitterMs": self.player(victim).arrivals.jitter(),
                "matchedRewindMs": matched.ok(), "maxRewindMs": self.max_rewind,
                "origin": origin, "impact": hit.impact, "range": range, "muzzleOffset": muzzle_offset,
                "victimCurrentFeet": current.position, "victimRewoundFeet": rewound.position, "victimMatchedFeet": matched_pose.position,
                "rewindShiftMeters": distance(current.position, rewound.position),
                "impactOffsetCurrent": distance(hit.impact, current.position), "impactOffsetRewound": matched_offset,
                "crouchedCurrent": current.crouched, "crouchedRewound": matched_pose.crouched,
                "part": part.map(|part| format!("{part:?}")), "damage": amount, "hitShield": shielded,
            }));
        }
        if let Some(reason) = rejected {
            self.instance.log.event("player-hit-rejected", json!({"conn": self.sender.conn(), "reason": reason, "blocked": blocked,
                "part": hit.part.map(Id::to_guid), "muzzle": muzzle_offset, "rewind": self.max_rewind, "range": range}));
            if reason != "part" { refused.push(Refused { reason, victim, origin, impact: hit.impact }); }
        }
        let part = part.filter(|_| !blocked)?;
        let rewind = matched.unwrap_or(if lag_comp { plausibility::LAG_COMP_LIMIT_MS } else { REWIND_LIMIT_MS });
        Some(Landing { victim, shielded, hit: PlayerHit { origin, impact: hit.impact, part, amount, rewind, melee: false,
            hard_headed: part == TargetPart::Head && hard_headed } })
    }

    /// Logs a ray for `NetcodeDebug`: the two players, and what is special to its kind.
    fn log(&self, kind: &str, victim: usize, details: Value) {
        let (sender, target) = (self.sender, &self.instance.members[victim].member);
        let mut entry = json!({
            "instance": self.instance.id, "kind": kind, "lagComp": self.instance.instances.lag_compensation,
            "shooter": sender.conn(), "shooterName": sender.admission.player.name,
            "victim": target.conn(), "victimName": target.admission.player.name,
            "weapon": self.shot.action.item_type.to_guid(),
            "shooterRttMs": self.rtt, "shooterJitterMs": self.jitter, "victimRttMs": target.latency.rtt(),
            "targetRewindMs": self.target_rewind,
        });
        if let (Value::Object(entry), Value::Object(details)) = (&mut entry, details) { entry.extend(details); }
        self.instance.log.event("netcode-shot", entry);
    }

    /// Logs a ray that passed an enemy closely, to help diagnose hit registration.
    fn log_near_miss(&self, origin: [f32; 3], end: [f32; 3]) {
        let line: [f32; 3] = std::array::from_fn(|axis| end[axis] - origin[axis]);
        let length_squared = line.iter().map(|v| v * v).sum::<f32>();
        if length_squared < 1e-4 { return; }
        let offset = |feet: [f32; 3]| {
            let torso = above(feet, BODY_HEIGHT);
            let t = (0..3).map(|axis| (torso[axis] - origin[axis]) * line[axis]).sum::<f32>() / length_squared;
            distance(torso, along(origin, line, t.clamp(0., 1.)))
        };
        let nearest = self.victims.iter().map(|&(_, victim, _)| {
            let (current, rewound) = self.poses(victim);
            (victim, current.position, rewound.position, offset(current.position), offset(rewound.position))
        }).filter(|&(.., current, rewound)| current.min(rewound) <= 1.5).min_by(|a, b| a.3.min(a.4).total_cmp(&b.3.min(b.4)));
        let Some((victim, current, rewound, current_offset, rewound_offset)) = nearest else { return; };
        self.log("near-miss", victim, json!({
            "origin": origin, "rayEnd": end, "victimCurrentFeet": current, "victimRewoundFeet": rewound,
            "rewindShiftMeters": distance(current, rewound), "rayDistCurrent": current_offset, "rayDistRewound": rewound_offset,
        }));
    }
}

impl Instance {
    /// Each pellet damages the first hostile soldier it reports hitting, or each of them for a weapon that penetrates soldiers. Its reported body part
    /// selects the weapon's multiplier; the muzzle and impact must fit the server's positions. Escort's payload is no part
    /// of that: the client's payload stops no rounds, so refusing hits across it makes soldiers near it invulnerable.
    pub(super) fn damage_players(&mut self, shooter: usize, shot: &AcceptedShot) {
        self.record_shot(shooter, shot);
        let Some(landed) = ShotCheck::new(self, shooter, shot).map(|check| check.run()) else { return; };
        for refused in &landed.refused { self.record_refused(shooter, shot.action.item_type, refused); }
        let member = &mut self.members[shooter].member;
        let (conn, weapon) = (member.conn(), shot.action.item_type);
        let gameplay = member.gameplay.as_mut().expect("a shooter plays");
        for refused in landed.refused { *gameplay.rejected_hits.entry(refused.reason).or_default() += 1; }
        let incendiary = gameplay.player.applied.and_then(|applied| member.build.incendiary_rounds.get(&applied.faction)).copied();
        for (victim, hit) in landed.hits {
            let origin = hit.origin;
            self.damage_player(shooter, victim, weapon, hit);
            if let Some(burn) = incendiary { self.ignite(shooter, victim, burn.talent, weapon, origin, burn.damage, burn.tick_ms, burn.burn_ms); }
        }
        for (victim, hit) in landed.shield_hits {
            let (amount, savior) = (hit.amount, self.saved_teammate(victim, conn));
            self.confirm_shield_hit(shooter, victim, &shot.action, hit);
            self.blitz_shield_blocked(victim, amount);
            self.credit_support(self.members[victim].member.conn(), score_feedback::Kind::Blocking, conn, amount, savior);
        }
    }
}
