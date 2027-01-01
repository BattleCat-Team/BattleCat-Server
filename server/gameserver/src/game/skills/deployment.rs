//! Deployable devices: native graph, owned NPC, shield health and timed removal.

use super::{Argument, StartRequest};
use crate::build::Build;
use crate::content::{AreaHeal, DeployedNpc};
use crate::game::actions::{ThrowRequest, TrajectoryEnd};
use crate::game::events;
use crate::wire::{Id, IdTable, Writer};

/// How long after linking the animation commands wait.
const ANIMATION_DELAY_MS: u64 = 1000;
/// Spawn's authored TotalDuration in pr_anb_0217_b.manimsys.
const SPAWN_ANIMATION_MS: u64 = 180;
const SPAWN_ANIMATION: &str = "Spawn";
const MOVE_ANIMATION: &str = "Ready";
/// A hit the owner's client reports must lie this close to the drone and to its flight line (server policy: the
/// client's casts lead the server's steps by a report interval and its latency).
const REPORTED_HIT_REACH: f32 = 5.;
const REPORTED_HIT_OFFSET: f32 = 1.5;

fn above([x, y, z]: [f32; 3], height: f32) -> [f32; 3] { [x, y + height, z] }

/// How close Legion's pop-up must get before it chases (the behavior's move tolerance).
const POP_UP_TOLERANCE: f32 = 0.25;

fn segment_distance(point: [f32; 3], a: [f32; 3], b: [f32; 3]) -> f32 {
    let ab: [f32; 3] = std::array::from_fn(|axis| b[axis] - a[axis]);
    let length = ab.iter().map(|v| v * v).sum::<f32>();
    let t = if length > 0. { ((0..3).map(|axis| (point[axis] - a[axis]) * ab[axis]).sum::<f32>() / length).clamp(0., 1.) } else { 0. };
    (0..3).map(|axis| (point[axis] - a[axis] - ab[axis] * t).powi(2)).sum::<f32>().sqrt()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DroneFlight {
    origin: [f32; 3],
    goal: [f32; 3],
    next_patch: u64,
    plan: u64,
    /// Fire patches started so far: each is the flame graph's next native child.
    patches: u32,
    /// Where the owner's client ray cast hit something the server's map does not know.
    reported_hit: Option<[f32; 3]>,
}

/// The shortest time an Incinerator Drone exists on its owner's client before it detonates.
const MIN_DRONE_MS: u64 = 500;
/// How far short of a surface the drone stops.
const DRONE_STANDOFF: f32 = 0.25;
/// How far below the drone the floor for its fire is looked for.
const FLOOR_PROBE: f32 = 8.;

/// A flying turret at the end of its flight: it moves between the corners of a triangle around `anchor` for the
/// rest of its life.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hover {
    anchor: [f32; 3],
    /// None until it starts to move; a corner too close to a wall is None.
    corners: Option<[Option<[f32; 3]>; 3]>,
    /// The corner it moves to, and the leg there: its start, end and first moment.
    next: usize,
    from: [f32; 3],
    to: [f32; 3],
    leg_at: u64,
    darting: bool,
    darts: usize,
}

impl Hover {
    fn at(anchor: [f32; 3], now: u64) -> Self {
        Self { anchor, corners: None, next: 0, from: anchor, to: anchor, leg_at: now, darting: false, darts: 0 }
    }

    /// Lays out the corners, each pulled in by the walls in its way.
    fn begin(&mut self, yaw: f32, config: crate::content::Evasion, clearance: f32, now: u64,
        collision: Option<&crate::game::collision::Collision>) {
        let anchor = self.anchor;
        self.corners = Some(std::array::from_fn(|corner| {
            let angle = yaw + corner as f32 * std::f32::consts::TAU / 3.;
            let along = |reach: f32| [anchor[0] + angle.sin() * reach, anchor[1], anchor[2] + angle.cos() * reach];
            let reach = collision.map_or(config.reach, |map| {
                let open = map.flight_obstacle(anchor, along(config.reach + config.padding))
                    .map_or(config.reach, |wall| super::ballistic::distance(anchor, wall) - config.padding);
                map.clear_travel(anchor, along(open.max(0.)), clearance)
            });
            (reach >= config.min_reach).then(|| along(reach))
        }));
        self.depart(anchor, now, collision);
    }

    fn corner(&self, index: usize) -> Option<[f32; 3]> { self.corners.and_then(|corners| corners[index]) }

    /// Starts the next leg at `from`; a corner that walls hide from there is reached through the anchor.
    fn depart(&mut self, from: [f32; 3], at: u64, collision: Option<&crate::game::collision::Collision>) {
        let goal = self.corner(self.next).unwrap_or(self.anchor);
        let blocked = from != self.anchor && collision.is_some_and(|map| map.flight_obstacle(from, goal).is_some());
        (self.from, self.to, self.leg_at) = (from, if blocked { self.anchor } else { goal }, at);
    }

    /// Where it is at `now`, and how fast it goes there.
    fn step(&mut self, config: crate::content::Evasion, engaged: bool, at: [f32; 3], now: u64,
        collision: Option<&crate::game::collision::Collision>) -> ([f32; 3], f32) {
        if engaged != self.darting {
            self.darting = engaged;
            self.depart(at, now, collision);
        }
        let length = super::ballistic::distance(self.from, self.to);
        let time = now.saturating_sub(self.leg_at) as f32 / 1000.;
        let (travelled, speed, duration) = if self.darting {
            let (up, down) = (config.dart_acceleration, config.dart_deceleration);
            let top = (2. * length * up * down / (up + down)).sqrt().min(config.dart_speed);
            let (rise, fall) = (top / up, top / down);
            let duration = rise + fall + (length - 0.5 * top * (rise + fall)).max(0.) / top.max(0.1);
            let left = duration - time;
            if time < rise { (0.5 * up * time * time, up * time, duration) }
            else if left > fall { (0.5 * top * rise + top * (time - rise), top, duration) }
            else { (length - 0.5 * down * left.max(0.).powi(2), down * left.max(0.), duration) }
        } else {
            (config.drift_speed * time, config.drift_speed, length / config.drift_speed)
        };
        if time < duration {
            let share = travelled / length;
            return (std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * share), speed);
        }
        let arrived = self.to;
        let pause = if self.darting {
            self.darts += 1;
            config.dart_pauses_ms[(self.darts - 1) % config.dart_pauses_ms.len()]
        } else { 0 };
        if self.corner(self.next).is_none_or(|corner| corner == arrived) {
            let after = (1..=3).map(|step| (self.next + step) % 3).find(|&corner| self.corner(corner).is_some());
            self.next = after.unwrap_or(self.next);
        }
        self.depart(arrived, now + pause, collision);
        (arrived, speed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase { Flying, Spawning, Linked }

/// The face jump graph's instance: a native child of the deployment graph no other graph uses.
const JUMP_CHILD: u32 = 90;
/// The jump graph starts its animation script first and the head-collision graph second.
const HEAD_COLLISION_CHILD: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Deployment {
    pub instance: Id,
    pub entity: Id,
    deploy_at: u64,
    expires_at: u64,
    phase: Phase,
    origin: [f32; 3],
    end: TrajectoryEnd,
    launch_yaw: f32,
    landing_rotation: [f32; 3],
    counter: u8,
    npc: DeployedNpc,
    weapon: Id,
    health: f32,
    /// The player (connection) and team that took the device over with Hijack. It stays in its
    /// original owner's slot, which keeps the lifetime, cooldown and cleanup.
    taken_by: Option<(usize, Option<crate::game::team::Team>)>,
    /// Where a moving device is now, as the server steps it, and when it last did.
    pos: [f32; 3],
    stepped_at: u64,
    /// When the device was linked, and whether its animation commands went out (they wait for the client's animation system).
    linked_at: u64,
    animated: bool,
    /// The way it faces now, which moving devices can change after spawning.
    yaw: f32,
    drone: Option<DroneFlight>,
    next_shot: u64,
    turret_firing: bool,
    tracking: super::turret::Tracking,
    hunter: Option<crate::build::SpiderbotHunter>,
    /// The v1 Spiderbot jumped at this player (connection): its shock starts at this server clock, and
    /// the bot rides them until it ends.
    prey: Option<(usize, u64)>,
    /// Where Legion climbs to when it first locks on, before it chases (the deploy graph's `popUpPosition`).
    pop_up: Option<[f32; 3]>,
    /// A flying turret's movement once its flight has ended.
    hover: Option<Hover>,
    catches: u32,
    disrupted_until: u64,
    paused_at: Option<u64>,
}

impl Deployment {
    /// Syntax alone does not authorize a use: Practice also checks the granted item,
    /// cooldown, sequence and fresh projectile IDs.
    pub fn matches(request: &ThrowRequest, npc: &DeployedNpc) -> bool {
        (request.object_ids[0] != Id::NULL) == npc.trajectory_graph && request.fuse_ms == -1
            && request.variant == 0 && (0..=npc.max_flight_ms).contains(&request.end.elapsed_ms)
    }

    pub fn accepted(request: &ThrowRequest, npc: DeployedNpc, weapon: Id, input_clock: i64, now: u64, instance: Id, entity: Id) -> Self {
        let elapsed = input_clock.saturating_sub(request.input_clock).max(0);
        let flight = request.end.elapsed_ms.saturating_sub(elapsed).max(0) as u64;
        let deploy_at = now + flight + npc.spawn_delay_ms;
        let launch_yaw = request.direction[0].atan2(request.direction[2]);
        let landing_rotation = if npc.blocking || npc.incinerator.is_some() || npc.flying_turret.is_some() {
            [launch_yaw, 0., 0.]
        } else {
            request.landing_rotation
        };
        let yaw = landing_rotation[0];
        let drone = npc.incinerator.map(|drone| {
            let mut origin = request.end.position;
            origin[1] += npc.spawn_height;
            DroneFlight { origin, goal: [origin[0] + launch_yaw.sin() * drone.range, origin[1], origin[2] + launch_yaw.cos() * drone.range],
                next_patch: now + flight, plan: 0, patches: 0, reported_hit: None }
        });
        Self { instance, entity, deploy_at, expires_at: npc.lifetime_ms.map_or(u64::MAX, |lifetime| deploy_at + lifetime),
            phase: Phase::Flying, origin: request.origin, end: request.end,
            launch_yaw, landing_rotation, counter: request.counter, health: f32::from(npc.max_health), npc, weapon, taken_by: None,
            pos: drone.map_or(if npc.flying_turret.is_some() { above(request.end.position, npc.spawn_height) } else { request.end.position },
                |drone| drone.origin), stepped_at: deploy_at, linked_at: 0, animated: false, yaw, drone,
            next_shot: 0, turret_firing: false, tracking: super::turret::Tracking::new(yaw), hunter: None, prey: None, pop_up: None, hover: None, catches: 0, disrupted_until: 0, paused_at: None }
    }

    /// The build's v1 Spiderbot behavior, for a Spiderbot.
    pub fn with_hunter(self, hunter: Option<crate::build::SpiderbotHunter>) -> Self {
        Self { hunter: hunter.filter(|_| self.npc.spiderbot.is_some()), ..self }
    }

    pub fn hunter(&self) -> Option<crate::build::SpiderbotHunter> { self.hunter }

    /// The player the bot jumped at.
    pub fn prey(&self) -> Option<usize> { self.prey.map(|(victim, _)| victim) }

    /// Clears a dead or missing target lock so Legion can acquire another enemy.
    pub fn clear_prey(&mut self) -> bool { self.prey.take().is_some() }

    /// The jumped-at player once the jump has landed.
    pub fn shocking(&self, now: u64) -> Option<usize> {
        self.prey.filter(|&(_, lands_at)| now >= lands_at).map(|(victim, _)| victim)
    }

    /// The face jump ends the hunt; the bot lasts on its target until the shock it applies ends.
    pub fn attack(&mut self, victim: usize, now: u64) {
        let hunter = self.hunter.expect("a hunting Spiderbot");
        self.prey = Some((victim, now + hunter.jump_ms));
        self.expires_at = self.expires_at.min(now + hunter.jump_ms + hunter.shock_ms);
    }

    /// The riding bot's hit box follows its victim's head.
    pub fn ride(&mut self, head: [f32; 3]) { self.pos = head; }

    fn head_collision(&self) -> Id {
        super::nth_child(super::nth_child(self.instance, JUMP_CHILD), HEAD_COLLISION_CHILD)
    }

    /// The leap's hitbox for a client whose head-collision graph runs on another player's soldier: such a
    /// graph does not request the object and waits for the server's, under its own instance.
    pub fn remote_jump_object(&self, build: &Build, object: Id, owner: Id, ids: &mut IdTable) -> Vec<u8> {
        let hunter = self.hunter.expect("a hunting Spiderbot");
        let world = crate::game::object_state::WorldSkillObject { object, owner, source: self.head_collision(),
            kind: crate::content::PredictedObject { type_id: hunter.jump_object_type, spawn_node: hunter.jump_object_node, health: None, emp_damage: None },
            position: self.pos, rotation: [0., 0., 1.] };
        let mut frames = events::announce(build, ids, &[world.object, world.source]);
        frames.extend(world.message(build, ids));
        frames
    }

    /// Confirms the leaping bot a client's head-collision graph predicted for this jump, as `owner` in that client.
    pub fn jump_object(&self, build: &Build, request: &super::ObjectRequest, owner: Id, ids: &mut IdTable) -> Option<Vec<u8>> {
        let hunter = self.hunter.filter(|_| self.prey.is_some())?;
        if request.bound || request.type_id != hunter.jump_object_type || request.node != hunter.jump_object_node
            || request.source != self.head_collision() || ids.index(request.object).is_some() { return None; }
        let object = crate::game::object_state::WorldSkillObject { object: request.object, owner, source: request.source,
            kind: crate::content::PredictedObject { type_id: request.type_id, spawn_node: request.node, health: None, emp_damage: None },
            position: request.position, rotation: request.rotation };
        let mut frames = events::announce(build, ids, &[object.object, object.source]);
        frames.extend(object.message(build, ids));
        Some(frames)
    }

    /// Starts the face jump graph on the bot with `target` as this client names it.
    pub fn face_jump(&self, build: &Build, target: Id, ids: &mut IdTable) -> Vec<u8> {
        let hunter = self.hunter.expect("a hunting Spiderbot");
        // A server-chosen instance of the bot's own; the graph waits for nothing.
        let instance = super::nth_child(self.instance, JUMP_CHILD);
        let mut frames = events::announce(build, ids, &[hunter.jump_script, instance, target]);
        frames.extend(super::StartRequest { actor: self.entity, scripts: [hunter.jump_script, Id::NULL, Id::NULL], instance,
            // Entities are written `#&<id>` in graph values (the client's own reports); `#<id>` names resources.
            arguments: vec![super::Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", target.to_guid()) }],
            flags: 0, reused_instance: false }.message(ids, build));
        frames
    }

    /// Resources the deployment's events reference, in announcement order.
    pub fn resources(npc: &DeployedNpc) -> Vec<Id> {
        let mut resources = vec![npc.deploy_script, npc.equip_script, npc.npc_template, npc.health_attribute];
        if let Some(drone) = npc.incinerator { resources.extend([drone.proxy_template, drone.proxy_script, drone.flame_script]); }
        if let Some(weapon_type) = npc.turret.and_then(|turret| turret.weapon_item) {
            resources.extend([crate::game::npc::PLAYER_FACTION, weapon_type]);
        }
        resources
    }

    /// Scripts and template of this deployment's NPC.
    pub fn npc_resources(&self) -> Vec<Id> {
        Self::resources(&self.npc)
    }

    pub fn expired(&self, now: u64) -> bool { now >= self.expires_at }

    pub fn throw_id(&self) -> u8 { self.counter }

    /// The graph instance whose SpawnNPC node creates the device and receives its UID.
    fn spawn_instance(&self) -> Id {
        if self.npc.spawn_in_child { super::first_child(self.instance) } else { self.instance }
    }

    /// The IDs a client's table needs for this deployment, besides its resources.
    pub fn graph_ids(&self) -> Vec<Id> {
        Self::ids_of(&self.npc, self.instance, self.entity)
    }

    pub fn ids_of(npc: &DeployedNpc, instance: Id, entity: Id) -> Vec<Id> {
        let mut ids = vec![instance, entity];
        if npc.spawn_in_child { ids.push(super::first_child(instance)); }
        if npc.incinerator.is_some() {
            let proxy_graph = super::first_child(instance);
            ids.extend([Id { low: entity.low + 1, ..entity }, proxy_graph, super::first_child(proxy_graph)]);
        }
        if npc.turret.and_then(|turret| turret.weapon_item).is_some() {
            ids.push(crate::game::npc::turret_weapon_id(instance));
        }
        ids
    }

    /// The area the device applies while it stands, how long it still does and where.
    pub fn area_heal(&self, now: u64) -> Option<(AreaHeal, u64, [f32; 3])> {
        if self.phase != Phase::Linked || self.expired(now) { return None; }
        Some((self.npc.area_heal?, self.expires_at - now, self.end.position))
    }

    /// Whether this device's cooldown starts on summon instead of when the device ends.
    pub fn starts_cooldown_on_deploy(&self) -> bool {
        self.npc.spiderbot.is_some() && self.hunter.is_none()
    }

    /// Native cooldown starts when the deployed skill ends, except for v2 Spiderbot which starts on summon.
    pub fn refill_at(&self, delay_ms: u64) -> u64 {
        if self.starts_cooldown_on_deploy() {
            self.deploy_at.saturating_add(delay_ms)
        } else {
            self.expires_at.saturating_add(delay_ms)
        }
    }

    /// The game mode's refill delay, or the native cooldown without one.
    pub fn refill_delay(&self, refill: Option<crate::game::abilities::Refill>) -> u64 {
        refill.map_or(self.npc.cooldown_ms, |refill| refill.ability_ms)
    }

    /// Whether a hijack already started the owner's cooldown.
    pub fn cooldown_started(&self) -> bool { self.taken_by.is_some() && self.cooldown_script().is_some() }

    /// Devices the server removes at once (the v2 Spiderbot's server-only path, the drone, a destroyed turret)
    /// never reach their graph's own cooldown start, so the server starts the owner's HUD cooldown.
    pub fn cooldown_script(&self) -> Option<Id> {
        (self.npc.spiderbot.is_some() || self.npc.incinerator.is_some() || self.npc.turret.is_some() || self.npc.catcher.is_some() || self.npc.legion.is_some() || self.npc.flying_turret.is_some())
            .then_some(self.npc.equip_script)
    }

    /// Advances to the next phase when it is due and returns what the owner's client receives.
    /// Creation is delivered before the spawn result, in separate input replies.
    /// The native result resolves the object once; it must not precede creation.
    pub fn update(&mut self, actor: Id, now: u64, clock: i64, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.resume_movement(now);
        self.phase = match self.phase {
            Phase::Flying if now >= self.deploy_at => Phase::Spawning,
            Phase::Spawning => Phase::Linked,
            _ => return Vec::new(),
        };
        if self.phase == Phase::Linked { self.linked_at = now; }
        self.entered(actor, clock, build, ids)
    }

    /// What brings a client into the current phase: the deploy graph and the NPC, then its
    /// health and spawn result.
    pub fn entered(&self, actor: Id, clock: i64, build: &Build, ids: &IdTable) -> Vec<u8> {
        match self.phase {
            Phase::Flying => Vec::new(),
            Phase::Spawning => {
                let mut frames = self.start(build, actor, ids);
                frames.extend(self.spawn(build, actor, ids));
                frames
            }
            Phase::Linked => {
                let mut frames = events::npc_health_snapshot(build, self.entity, clock, self.health.ceil() as i32, &self.npc, ids);
                frames.extend(self.spawn_result(build, actor, ids));
                if let Some(hunter) = self.hunter {
                    for node in hunter.server_nodes { frames.extend(events::wait_for_source(build, actor, self.instance, node, ids)); }
                } else if let Some(nodes) = self.npc.link_waits {
                    for node in nodes { frames.extend(events::wait_for_source(build, actor, self.spawn_instance(), node, ids)); }
                }
                frames.extend(self.turret_metadata(build, ids));
                if let Some(weapon_type) = self.npc.turret.and_then(|turret| turret.weapon_item) {
                    frames.extend(crate::game::npc::turret_weapon_setup(build, ids, self.entity, self.instance, weapon_type));
                }
                if let Some(drone) = self.npc.incinerator {
                    let proxy = self.proxy().expect("drone proxy");
                    let mut w = Writer::with_ids(ids);
                    w.int(1); w.id(actor); w.id(self.spawn_instance()); w.int(drone.proxy_node); w.boolean(false); w.id(proxy);
                    frames.extend(w.into_message(build.events.spawn_result));
                    let local = actor == crate::game::world::LOCAL_PLAYER;
                    if !local {
                        frames.extend(super::start(build, proxy, drone.proxy_script, super::first_child(self.instance), ids));
                    }
                    frames.extend(events::metadata_sync(build, proxy, &[(drone.bound_metadata, events::MetaValue::Id(self.entity))], ids));
                    if local {
                        // The owner's predicted deploy graph already binds the proxy. Start the flame graph
                        // explicitly so its movement listener is installed before IsMoving arrives.
                        frames.extend(super::StartRequest {
                            actor: proxy, scripts: [drone.flame_script, Id::NULL, Id::NULL], instance: self.flame_graph(),
                            arguments: vec![super::Argument { type_name: "RShared:Agent".to_owned(), text: format!("#{}", self.entity.to_guid()) }],
                            flags: 0, reused_instance: false,
                        }.message(ids, build));
                    }
                    frames.extend(events::metadata_sync(build, self.entity, &[(drone.proxy_metadata, events::MetaValue::Id(proxy)),
                        (drone.moving_metadata, events::MetaValue::Bool(true))], ids));
                }
                frames
            }
        }
    }

    /// What the behavior tree tells the client's animation system when the Spiderbot starts: play the spawn
    /// state, then use `Ready`, whose idle/run variants are selected by the NPC Speed mode.
    pub fn animations(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        use crate::game::npc::MotionPlan;
        let mut frames = MotionPlan::animation(self.entity, 0, self.position(), self.yaw(), SPAWN_ANIMATION, SPAWN_ANIMATION_MS)
            .encode(build, ids, MotionPlan::MIN_ELAPSED_MS);
        frames.extend(crate::game::npc::ai_anim(build, ids, self.entity, MOVE_ANIMATION, 3));
        frames
    }

    /// Whether a Spiderbot's animation commands are due: its client needs a moment after creating the NPC.
    pub fn animations_due(&self, now: u64) -> bool {
        self.npc.spiderbot.is_some() && self.phase == Phase::Linked && !self.animated && now >= self.linked_at + ANIMATION_DELAY_MS
    }

    pub fn mark_animated(&mut self) { self.animated = true; }
    pub fn animated(&self) -> bool { self.animated }

    pub fn ready_to_move(&self, now: u64) -> bool {
        self.animated && now >= self.linked_at + ANIMATION_DELAY_MS + SPAWN_ANIMATION_MS
    }

    /// The animation commands go out again after the device was created again.
    pub fn restart_animation(&mut self, now: u64) { self.animated = false; self.linked_at = now; }

    /// The deployment as it was created, once it left its flight.
    pub fn created(&self) -> Option<Self> {
        (self.phase != Phase::Flying).then_some(Self { phase: Phase::Spawning, ..*self })
    }

    /// The same deployment under another client's graph instance and entity.
    pub fn with_ids(&self, instance: Id, entity: Id) -> Self {
        Self { instance, entity, ..*self }
    }

    pub fn linked(&self) -> bool { self.phase == Phase::Linked }

    /// Whether the device has hit the ground (including while unfolding during `spawn_delay_ms` or `Spawning`).
    pub fn landed(&self, now: u64) -> bool {
        self.phase != Phase::Flying || now >= self.deploy_at.saturating_sub(self.npc.spawn_delay_ms)
    }

    /// Hijack: the device serves `team` and its player from now on.
    pub fn take_over(&mut self, by: usize, team: Option<crate::game::team::Team>) {
        self.taken_by = Some((by, team));
        if let Some(drone) = &mut self.drone {
            std::mem::swap(&mut drone.origin, &mut drone.goal);
            self.yaw = (drone.goal[0] - self.pos[0]).atan2(drone.goal[2] - self.pos[2]);
        }
    }

    /// The player and team that took the device over, if anyone did.
    pub fn taken_by(&self) -> Option<(usize, Option<crate::game::team::Team>)> { self.taken_by }

    /// The device's team: the hijacker's once taken, otherwise its owner's.
    pub fn team(&self, owner_team: Option<crate::game::team::Team>) -> Option<crate::game::team::Team> {
        self.taken_by.map_or(owner_team, |(_, team)| team)
    }

    pub fn alive(&self) -> bool { self.health > 0. }

    pub fn blocking(&self) -> bool { self.npc.blocking }

    pub fn flying(&self) -> bool { self.phase == Phase::Flying }

    /// Segment flown by a thrown deployable between `prev_now` and `now`.
    pub fn flight_segment(&self, prev_now: u64, now: u64) -> ([f32; 3], [f32; 3]) {
        let flight = self.end.elapsed_ms.max(0) as u64;
        let impact_at = self.deploy_at - self.npc.spawn_delay_ms;
        let start = impact_at.saturating_sub(flight);
        super::ads::flight_segment(self.origin, self.end.position, start, impact_at, prev_now, now)
    }

    pub fn catcher(&self, now: u64) -> Option<crate::content::Catcher> {
        self.npc.catcher.filter(|c| self.phase == Phase::Linked && self.alive() && !self.expired(now) && self.catches < c.max_catches)
    }

    #[cfg(test)]
    pub fn catches(&self) -> u32 { self.catches }

    /// Records one ADS interception if the catcher is active and below `max_catches`.
    pub fn record_catch(&mut self, now: u64) -> bool {
        if self.catcher(now).is_none() { return false; }
        self.catches += 1;
        true
    }

    pub fn kill_on_hijack(&self) -> bool {
        self.npc.catcher.is_some_and(|c| c.kill_on_hijack)
    }

    /// Whether the owner's graph reports at `request` that they recalled the device. A hijacked one is not theirs.
    pub fn recalled(&self, request: super::NodeFinished) -> bool {
        self.instance == request.instance && self.taken_by.is_none()
            && self.npc.recall.is_some_and(|recall| recall.node == request.node)
    }

    /// The cooldown after a recall: the normal one, or the shorter one while Legion has not found a target.
    pub fn recall_delay(&self, refill: Option<crate::game::abilities::Refill>) -> u64 {
        // Legion moves only once it has locked on.
        let idle = self.npc.recall.and_then(|recall| recall.idle_cooldown_ms).filter(|_| self.pos == self.end.position);
        idle.filter(|_| refill.is_none()).unwrap_or_else(|| self.refill_delay(refill))
    }

    /// Cancels a flying, hijacked or recalled deployment immediately.
    pub fn cancel(&mut self, now: u64) {
        self.health = 0.;
        self.expires_at = now;
    }

    pub fn position(&self) -> [f32; 3] { self.pos }

    /// Whether rounds can damage the device now: linked, alive and not a blocking barrier.
    pub fn shootable(&self) -> bool { self.phase == Phase::Linked && self.alive() && !self.blocking() }

    /// The world centre of the device's largest hitbox, where `hit` traces rounds: what a bot aims at.
    pub fn aim_point(&self) -> [f32; 3] {
        let volume = |size: [f32; 3]| size[0] * size[1] * size[2];
        let hitbox = self.npc.hitboxes.iter().max_by(|a, b| volume(a.size).total_cmp(&volume(b.size))).expect("three hitboxes");
        // Inverse of `intersect_segment`'s world-to-local rotation by the device's yaw.
        let (sin, cos) = self.yaw.sin_cos();
        let [x, y, z] = hitbox.center;
        [self.pos[0] + cos * x + sin * z, self.pos[1] + y, self.pos[2] - sin * x + cos * z]
    }

    pub fn emp_stun(&self) -> bool { self.npc.emp_stun }
    pub fn disrupted(&self, now: u64) -> bool { now < self.disrupted_until }
    pub fn remaining_health(&self) -> f32 { self.health }

    pub fn disrupt(&mut self, now: u64, duration_ms: u64) {
        self.resume_movement(now);
        self.paused_at.get_or_insert(now);
        self.disrupted_until = self.disrupted_until.max(now + duration_ms);
        // An EMP ends a flying turret's flight where it catches it.
        if self.npc.flying_turret.is_some() { self.hover.get_or_insert(Hover::at(self.pos, now)); }
    }

    fn resume_movement(&mut self, now: u64) {
        if now < self.disrupted_until { return; }
        if let Some(start) = self.paused_at.take() {
            let paused = self.disrupted_until - start;
            self.linked_at += paused;
            self.stepped_at = now;
            if let Some((_, started)) = self.prey.as_mut() { *started += paused; }
            if let Some(hover) = self.hover.as_mut() { hover.leg_at += paused; }
        }
    }

    pub fn legion(&self, now: u64) -> Option<crate::content::Legion> {
        self.npc.legion.filter(|config| !self.disrupted(now) && self.linked() && self.alive() && !self.expired(now) && now >= self.linked_at + config.arm_ms)
    }

    pub fn legion_detonates(&self, now: u64, target: Option<[f32; 3]>) -> bool {
        let Some(config) = self.legion(now) else { return false; };
        self.prey.is_some_and(|(_, started)| now >= started + config.chase_ms)
            || target.is_some_and(|at| super::ballistic::distance(self.pos, at) <= config.trigger_radius)
    }

    pub fn fly_legion(&mut self, target: usize, goal: [f32; 3], now: u64, collision: Option<&crate::game::collision::Collision>)
        -> Option<crate::game::npc::MotionPlan> {
        self.resume_movement(now);
        let config = self.legion(now)?;
        // The body centre: the spawn transform is at ground level, so floor seams must not stop the flight.
        let height = self.npc.hitboxes[0].center[1];
        if self.prey.is_none() {
            // On lock-on the drone first pops straight up; under a low ceiling only to crouch eye level.
            let top = above(self.pos, config.pop_up_height);
            let blocked = collision.is_some_and(|map| map.flight_obstacle(above(self.pos, height), top).is_some());
            self.pop_up = Some(if blocked { above(self.pos, config.pop_up_height - config.ceiling_drop) } else { top });
        }
        let (_, started) = *self.prey.get_or_insert((target, now));
        if self.pop_up.is_some_and(|top| super::ballistic::distance(self.pos, top) <= POP_UP_TOLERANCE) { self.pop_up = None; }
        let goal = self.pop_up.unwrap_or(goal);
        let time = now.saturating_sub(started) as f32 / 1000.;
        let speed = (config.acceleration * time).min(config.speed);
        let budget = speed * now.saturating_sub(self.stepped_at).min(100) as f32 / 1000.;
        self.stepped_at = now;
        let from = self.pos;
        let delta: [f32; 3] = std::array::from_fn(|i| goal[i] - from[i]);
        let distance = super::ballistic::distance(from, goal);
        if distance < 0.001 || budget < 0.001 { return None; }
        let step = (budget / distance).min(1.);
        let direct = std::array::from_fn(|i| from[i] + delta[i] * step);
        let clear = |to: [f32; 3]| collision.is_none_or(|map| map.flight_obstacle(above(from, height), above(to, height)).is_none());
        let to = if clear(direct) {
            direct
        } else {
            // Steer around corners or over low cover instead of stalling in mid-air until chaseMs expires.
            let len = budget.min(distance);
            let yaw = delta[0].atan2(delta[2]);
            let candidates = [
                [from[0] + delta[0] * step, from[1] + len * 0.65, from[2] + delta[2] * step],
                [from[0] + (yaw + 0.65).sin() * len, from[1] + delta[1] * step * 0.5, from[2] + (yaw + 0.65).cos() * len],
                [from[0] + (yaw - 0.65).sin() * len, from[1] + delta[1] * step * 0.5, from[2] + (yaw - 0.65).cos() * len],
                [from[0] + (yaw + 1.25).sin() * len, from[1], from[2] + (yaw + 1.25).cos() * len],
                [from[0] + (yaw - 1.25).sin() * len, from[1], from[2] + (yaw - 1.25).cos() * len],
            ];
            let Some(chosen) = candidates.into_iter().find(|&c| clear(c)) else { return None; };
            chosen
        };
        let moved: [f32; 3] = std::array::from_fn(|i| to[i] - from[i]);
        // A straight climb keeps the heading.
        if moved[0].hypot(moved[2]) > 0.001 { self.yaw = moved[0].atan2(moved[2]); }
        self.pos = to;
        Some(crate::game::npc::MotionPlan::segment(self.entity, now, from, to, speed, self.yaw))
    }

    /// Flies out in a straight line, then hovers there; it never follows its target.
    pub fn fly_turret(&mut self, now: u64, collision: Option<&crate::game::collision::Collision>)
        -> Option<crate::game::npc::MotionPlan> {
        let config = self.npc.flying_turret?;
        // The forward stopping distance is not the drone's body clearance.
        let [width, _, depth] = self.npc.hitboxes[0].size;
        let clearance = width.hypot(depth) * 0.5;
        self.resume_movement(now);
        if self.disrupted(now) || !self.linked() || !self.alive() || self.expired(now) { return None; }
        let from = self.pos;
        let engaged = self.tracking.engaged(now, config.evasion.lose_target_ms);
        let speed = if let Some(hover) = self.hover.as_mut() {
            if hover.corners.is_none() { hover.begin(self.launch_yaw, config.evasion, clearance, now, collision); }
            if let Some(yaw) = engaged { self.yaw = yaw; }
            let (at, speed) = hover.step(config.evasion, engaged.is_some(), from, now, collision);
            self.pos = at;
            speed
        } else {
            let origin = above(self.end.position, self.npc.spawn_height);
            let direction = [self.launch_yaw.sin(), 0., self.launch_yaw.cos()];
            let goal = std::array::from_fn(|i| origin[i] + direction[i] * config.distance);
            let range = collision.and_then(|map| map.flight_obstacle(origin, goal))
                .map_or(config.distance, |at| (super::ballistic::distance(origin, at) - config.wall_padding).max(0.));
            let range = collision.map_or(range, |map| {
                let end = std::array::from_fn(|i| origin[i] + direction[i] * range);
                map.clear_travel(origin, end, clearance)
            });
            let time = now.saturating_sub(self.linked_at) as f32 / 1000.;
            let accelerating = time.min(config.speed / config.acceleration);
            let distance = 0.5 * config.acceleration * accelerating * accelerating + config.speed * (time - accelerating);
            self.pos = std::array::from_fn(|i| origin[i] + direction[i] * distance.min(range));
            if distance >= range { self.hover = Some(Hover::at(self.pos, now)); }
            (config.acceleration * time).min(config.speed)
        };
        if super::ballistic::distance(from, self.pos) < 0.001 { return None; }
        Some(crate::game::npc::MotionPlan::segment(self.entity, now, from, self.pos, speed.max(0.1), self.yaw).facing(self.yaw))
    }

    /// The turret's settings while it stands; it tracks every tick and fires on its own cadence.
    pub fn standing_turret(&self, now: u64) -> Option<crate::content::Turret> {
        self.npc.turret.filter(|_| !self.disrupted(now) && self.linked() && self.alive() && !self.expired(now))
    }

    pub fn take_turret_shot(&mut self, now: u64) -> bool {
        let Some(turret) = self.npc.turret else { return false };
        if now < self.next_shot || self.disrupted(now) { return false; }
        // Keep the remainder of the world tick, so the rate stays the weapon's rather than rounding up to whole ticks.
        // After a pause the cadence restarts from now, so missed rounds never come out as a burst.
        let base = if now < self.next_shot + turret.tick_ms { self.next_shot } else { now };
        self.next_shot = base + turret.tick_ms;
        true
    }

    pub fn set_turret_firing(&mut self, firing: bool) -> bool {
        if self.turret_firing == firing { return false; }
        self.turret_firing = firing;
        true
    }

    /// Where a turret's rounds start: the standing turret's barrel, or under a flying turret's body.
    pub fn muzzle(&self) -> [f32; 3] {
        above(self.pos, if self.npc.flying_turret.is_some() { 0. } else { 0.8 })
    }

    pub fn track_target(&mut self, config: crate::content::Turret, target: Option<(usize, [f32; 3])>, now: u64)
        -> (Option<[f32; 3]>, Option<[f32; 3]>) {
        let origin = self.muzzle();
        self.tracking.step(config, target, origin, now)
    }

    pub fn incinerator(&self) -> Option<crate::content::Incinerator> { self.npc.incinerator }
    pub fn proxy(&self) -> Option<Id> { self.npc.incinerator.map(|_| Id { low: self.entity.low + 1, ..self.entity }) }
    pub fn weapon(&self) -> Id { self.weapon }
    pub fn destroyed_score(&self) -> crate::content::DestroyedScore { self.npc.destroyed_score }

    /// The proxy's flame graph, a child of the proxy graph.
    pub fn flame_graph(&self) -> Id { super::first_child(super::first_child(self.instance)) }

    /// The instances the flame graph's waiting patch nodes may use for the latest patch: its own count
    /// can differ from the node counter by a patch or two.
    pub fn patch_instances(&self) -> Vec<Id> {
        let latest = self.drone.as_ref().expect("an incinerator").patches;
        (latest.saturating_sub(1).max(1)..=latest + 2).map(|n| super::nth_child(self.flame_graph(), n)).collect()
    }

    /// The ground flame the flame graph starts under the drone: land position, drone and surface normal.
    pub fn fire_patch(&self, build: &Build, at: [f32; 3], ids: &IdTable) -> Vec<u8> {
        let drone = self.npc.incinerator.expect("an incinerator");
        let [x, y, z] = at;
        self.patch_instances().into_iter().flat_map(|instance| super::StartRequest { actor: self.proxy().expect("drone proxy"),
            scripts: [drone.patch_script, Id::NULL, Id::NULL], instance,
            arguments: vec![
                super::Argument { type_name: "float3".to_owned(), text: format!("{x} {y} {z}") },
                super::Argument { type_name: "RShared:Agent".to_owned(), text: format!("#{}", self.entity.to_guid()) },
                super::Argument { type_name: "float3".to_owned(), text: "0 1 0".to_owned() }],
            flags: 0, reused_instance: false }.message(ids, build)).collect()
    }

    /// The flight follows the authored bombing-pass acceleration and reverses its destination on Hijack.
    pub fn fly(&mut self, now: u64, collision: Option<&crate::game::collision::Collision>)
        -> Option<(crate::game::npc::MotionPlan, Option<[f32; 3]>, bool)> {
        let config = self.npc.incinerator?;
        if self.phase != Phase::Linked || !self.alive() || self.expired(now) { return None; }
        let flight = self.drone.as_mut().expect("incinerator flight");
        let from = self.pos;
        let t0 = self.stepped_at.saturating_sub(self.linked_at) as f32 / 1000.;
        let t1 = now.saturating_sub(self.linked_at) as f32 / 1000.;
        let travelled = |t: f32| {
            let acceleration_time = t.min(config.speed / config.acceleration);
            0.5 * config.acceleration * acceleration_time * acceleration_time + config.speed * (t - acceleration_time)
        };
        let budget = (travelled(t1) - travelled(t0)).max(0.);
        self.stepped_at = now;
        let delta: [f32; 3] = std::array::from_fn(|axis| flight.goal[axis] - from[axis]);
        let left = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
        let fraction = if left > 0. { (budget / left).min(1.) } else { 1. };
        let mut to = std::array::from_fn(|axis| from[axis] + delta[axis] * fraction);
        // A report ends the flight only near the drone's path, so it cannot move the blast elsewhere.
        let reported = flight.reported_hit.take().filter(|&hit| segment_distance(hit, to, to) <= REPORTED_HIT_REACH
            && segment_distance(hit, from, flight.goal) <= REPORTED_HIT_OFFSET);
        let hit = collision.and_then(|map| map.impact(from, to, crate::game::collision::Query::Shot)).or(reported);
        if let Some(impact) = hit {
            // Stop just short of the surface, so the blast and the floor below it are not inside the wall.
            let back = super::ballistic::distance(from, impact);
            let share = if back > 0. { (back - DRONE_STANDOFF).max(0.) / back } else { 0. };
            to = std::array::from_fn(|axis| from[axis] + (impact[axis] - from[axis]) * share);
            flight.goal = to;
        }
        // A client that has only just created the drone shows neither its blast nor its fire when it is removed
        // at once, as after a throw into a wall: it waits at the end of its flight until then.
        let finished = (fraction >= 1. || hit.is_some()) && now >= self.linked_at + MIN_DRONE_MS;
        self.pos = to;
        let patch = (now >= flight.next_patch).then(|| {
            flight.next_patch = now + config.patch_interval_ms;
            flight.patches += 1;
            // The fire lies on the floor under the drone, which may be stairs, a slope or a drop.
            let below = [to[0], to[1] - FLOOR_PROBE, to[2]];
            collision.and_then(|map| map.impact(to, below, crate::game::collision::Query::Shot))
                .unwrap_or([to[0], to[1] - self.npc.spawn_height, to[2]])
        });
        if finished { self.expires_at = now; }
        flight.plan += 1;
        let plan = crate::game::npc::MotionPlan::segment(self.entity, flight.plan, from, to,
            (config.acceleration * t1).min(config.speed).max(0.1), self.yaw);
        Some((plan, patch, finished))
    }

    /// The owner's client ray cast hit a surface; the next step ends the flight there.
    pub fn report_hit(&mut self, outputs: &crate::game::skills::NodeOutputs) {
        let Some(config) = self.npc.incinerator else { return; };
        let Some(flight) = self.drone.as_mut() else { return; };
        if self.phase != Phase::Linked || outputs.instance != self.instance || outputs.node != config.impact_node { return; }
        flight.reported_hit = outputs.hit();
    }

    /// The EMP drone that follows its controller, while it stands.
    pub fn spiderbot(&self) -> Option<crate::content::Spiderbot> {
        self.npc.spiderbot.filter(|_| self.phase == Phase::Linked && self.alive())
    }

    /// Moves a Spiderbot along `path` for the time since its last step, dropping the waypoints it
    /// reached. Returns whether it arrived at the end of the path.
    pub fn advance(&mut self, path: &mut Vec<[f32; 3]>, speed: f32, now: u64) -> bool {
        if self.spiderbot().is_none() { return false; }
        let mut budget = speed * now.saturating_sub(self.stepped_at) as f32 / 1000.;
        self.stepped_at = now;
        while let Some(&next) = path.first() {
            let d: [f32; 3] = std::array::from_fn(|i| next[i] - self.pos[i]);
            let left = d.iter().map(|v| v * v).sum::<f32>().sqrt();
            if left > 1e-4 {
                let horizontal = d[0].hypot(d[2]);
                if horizontal > 1e-3 { self.yaw = d[0].atan2(d[2]); }
            }
            if left <= budget {
                self.pos = next;
                budget -= left;
                path.remove(0);
                if path.is_empty() { return true; }
            } else {
                for (position, step) in self.pos.iter_mut().zip(d) { *position += step * budget / left; }
                break;
            }
        }
        false
    }

    /// Where the device is facing now, as an angle around the vertical axis.
    pub fn yaw(&self) -> f32 { self.yaw }

    pub fn remote_script(&self) -> Option<Id> { self.npc.remote_script }

    /// The metadata the deployment graph sets on its NPC in the owner's client.
    pub fn replicated(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        use events::MetaValue;
        let mut frames = self.npc.replicated.map_or_else(Vec::new, |metadata| events::metadata_sync(build, self.entity,
            &[(metadata.deployed, MetaValue::Bool(true)), (metadata.number_in_radius, MetaValue::Int(1))], ids));
        if self.prey.is_some() { frames.extend(self.legion_detected(build, ids)); }
        frames
    }

    /// Legion has locked on: the original server's behavior tree set this, and every client's deploy graph
    /// then shows the detonation warning around the drone.
    pub fn legion_detected(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.legion_detected_state(build, true, ids)
    }

    pub fn legion_detected_state(&self, build: &Build, detected: bool, ids: &IdTable) -> Vec<u8> {
        self.npc.legion.map_or_else(Vec::new, |config| events::metadata_sync(build, self.entity,
            &[(config.detected_metadata, events::MetaValue::Bool(detected))], ids))
    }

    /// Whether a flying turret has ended its flight.
    pub fn hovering(&self) -> bool { self.hover.is_some_and(|hover| hover.corners.is_some()) }

    /// The acquire time every client's alert graph reads before it switches the turret to Combat, or whether a
    /// flying turret is on its way out.
    pub fn turret_metadata(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if let Some(flying) = self.npc.flying_turret {
            return events::metadata_sync(build, self.entity, &[(flying.moving_metadata, events::MetaValue::Bool(!self.hovering()))], ids);
        }
        self.npc.turret.map_or_else(Vec::new, |turret| events::metadata_sync(build, self.entity,
            &[(build.turret_acquire_metadata.expect("checked with the build"), events::MetaValue::Float(turret.acquire_ms as f32 / 1000.))], ids))
    }

    /// How far a shot reached before something stopped it, without the client naming the device.
    pub fn reported_distance(ray: &crate::game::actions::ProjectileRay) -> Option<f32> {
        let origin = ray.origin?;
        Some(std::array::from_fn::<_, 3, _>(|i| ray.end[i] - origin[i]).iter().map(|n| n * n).sum::<f32>().sqrt())
    }

    pub fn hit(&self, ray: &crate::game::actions::ProjectileRay, max_distance: f32) -> Option<(f32, f32)> {
        if self.phase != Phase::Linked || self.health == 0. { return None; }
        let origin = ray.origin?;
        let direction: [f32; 3] = std::array::from_fn(|i| ray.end[i] - origin[i]);
        let length = direction.iter().map(|n| n * n).sum::<f32>().sqrt();
        if !length.is_finite() || length == 0. { return None; }
        // The client stops at its blocking mesh, before the authored server panels.
        // Use its shot direction with the authoritative weapon range for the damage trace.
        let end = std::array::from_fn(|i| origin[i] + direction[i] * (max_distance / length));
        let spawn = crate::content::Spawn { position: self.pos, angle: self.yaw };
        crate::game::practice_targets::intersect_segment(origin, end, spawn, &self.npc.hitboxes).map(|(fraction, distance, _)| (fraction, distance))
    }

    /// Where a segment first meets this device's panels: (fraction of the segment, distance).
    pub fn hit_segment(&self, origin: [f32; 3], end: [f32; 3]) -> Option<(f32, f32)> {
        if self.phase != Phase::Linked || self.health == 0. { return None; }
        let spawn = crate::content::Spawn { position: self.pos, angle: self.yaw };
        crate::game::practice_targets::intersect_segment(origin, end, spawn, &self.npc.hitboxes).map(|(fraction, distance, _)| (fraction, distance))
    }

    pub fn damage(&mut self, damage: f32, now: u64) -> bool {
        self.health = (self.health - damage).max(0.);
        if self.health == 0. { self.expires_at = now; }
        self.health == 0.
    }

    pub fn health(&self, build: &Build, clock: i64, ids: &IdTable) -> Vec<u8> {
        events::health_snapshot(build, self.entity, clock, self.health.ceil() as i32, ids)
    }

    /// Removes the device from another player's client. El Remedio's deploy graph there outlives its NPC and keeps
    /// showing the canister until the server stops it; only the owner's client ends its own copy.
    pub fn remove_remote(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        if self.phase == Phase::Flying { return Vec::new(); }
        let mut frames = if self.npc.remote_script.is_some() { super::stop(build, actor, self.instance, ids) } else { Vec::new() };
        frames.extend(self.remove(build, actor, ids));
        frames
    }

    pub fn remove(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        if self.phase == Phase::Flying { return Vec::new(); }
        let mut frames = Vec::new();
        if let Some(proxy) = self.proxy() {
            let graph = if actor == crate::game::world::LOCAL_PLAYER { self.flame_graph() } else { super::first_child(self.instance) };
            frames.extend(super::stop(build, proxy, graph, ids));
            frames.extend(super::stop(build, actor, self.instance, ids));
            frames.extend(events::remove_entity(build, proxy, ids));
        }
        // The turret's and Spiderbot's deploy graphs wait for a death or lifetime they never see
        // once the NPC is gone and keep the HUD active until they time out; the server's cooldown takes over.
        if self.npc.turret.is_some() || self.npc.spiderbot.is_some() || self.hunter.is_some() || self.npc.flying_turret.is_some() || self.npc.legion.is_some() { frames.extend(super::stop(build, actor, self.instance, ids)); }
        frames.extend(events::remove_entity(build, self.entity, ids));
        frames
    }

    fn start(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let [x, y, z] = self.end.position;
        let [dx, dy, dz] = self.end.direction;
        let [nx, ny, nz] = self.end.normal;
        let [yaw, pitch, roll] = self.landing_rotation;
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let (sr, cr) = roll.sin_cos();
        // The trajectory stores Y-X-Z Euler angles. SpawnNPC reads the resulting matrix.
        let right = [cy * cr + sy * sp * sr, cp * sr, -sy * cr + cy * sp * sr];
        let up = [-cy * sr + sy * sp * cr, cp * cr, sy * sr + cy * sp * cr];
        let forward = [sy * cp, -sp, cy * cp];
        let [rx, ry, rz] = right;
        let [ux, uy, uz] = up;
        let [fx, fy, fz] = forward;
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, \
            HitSurfaceNormal = {nx} {ny} {nz}, ThrowId = {}, TimeLeftMS = -1, \
            TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ {rx} {ux} {fx} {x}, {ry} {uy} {fy} {y}, {rz} {uz} {fz} {z}, 0 0 0 1, }}, Type = \"Ballistic\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = {} 0 0, myOvercooked = false, myTimedOut = false, }}",
            self.counter, self.weapon.to_guid(), self.launch_yaw);
        // Native child graphs inherit their equipment resource for HUD lookup.
        let equip = self.npc.equip_script;
        StartRequest { actor, scripts: [self.npc.deploy_script, equip, equip], instance: self.instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: 0, reused_instance: false }.message(ids, build)
    }

    /// The device as its former owner's client must see it after a Hijack: the same entity, created
    /// again under another owner with no link to the former owner's deploy graph, so the HUD treats it as hostile.
    pub fn recreated(&self, owner: Id, clock: i64, build: &Build, ids: &IdTable) -> Vec<u8> {
        let [x, y, z] = self.pos;
        let mut frames = crate::game::npc::Npc {
            entity: self.entity, template: self.npc.npc_template,
            spawn: crate::content::Spawn { position: [x, y + if self.drone.is_some() || self.npc.flying_turret.is_some() { 0. } else { self.npc.spawn_height }, z], angle: self.yaw },
            owner, instance: Id::NULL,
        }.create(build, ids);
        frames.extend(events::npc_health_snapshot(build, self.entity, clock, self.health.ceil() as i32, &self.npc, ids));
        frames.extend(self.replicated(build, ids));
        frames.extend(self.turret_metadata(build, ids));
        if let Some(weapon_type) = self.npc.turret.and_then(|turret| turret.weapon_item) {
            frames.extend(crate::game::npc::turret_weapon_setup(build, ids, self.entity, self.instance, weapon_type));
        }
        frames
    }

    /// Original common-agent factory defaults followed by NPC ownership.
    fn spawn(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let [x, y, z] = self.pos;
        let mut frames = crate::game::npc::Npc { entity: self.entity, template: self.npc.npc_template,
            spawn: crate::content::Spawn { position: [x, y + if self.drone.is_some() || self.npc.flying_turret.is_some() { 0. } else { self.npc.spawn_height }, z], angle: self.yaw },
            owner: actor, instance: self.spawn_instance() }.create(build, ids);
        if let Some(drone) = self.npc.incinerator {
            frames.extend(crate::game::npc::Npc { entity: self.proxy().expect("drone proxy"), template: drone.proxy_template,
                spawn: crate::content::Spawn { position: [x, y, z], angle: self.yaw },
                owner: actor, instance: self.spawn_instance() }.create(build, ids));
        }
        frames
    }

    fn spawn_result(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(1); w.id(actor); w.id(self.spawn_instance()); w.int(self.npc.spawn_node); w.boolean(false);
        w.id(self.entity);
        w.into_message(build.events.spawn_result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::content::items::{self, MAG_BARRIER};
    use crate::game::{input, world::LOCAL_PLAYER};
    use crate::wire::Message;


    #[test]
    fn ads_hands_over_after_the_thrown_model_expires_without_stretching_its_flight() {
        let weapon = Id::from_guid("93D30865621F870E0002BAC0D7BDD89E").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(weapon).unwrap().mechanic else { panic!("ADS") };
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.origin = [0., 1., 0.];
        request.end.position = [4., 0., 0.];
        request.end.elapsed_ms = 400;
        let mut ads = Deployment::accepted(&request, npc, weapon, request.input_clock + 100, 1000,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x202, ..LOCAL_PLAYER });
        assert_eq!(ads.deploy_at, 1650);
        assert_eq!(ads.expires_at, 31650);
        let (_, end) = ads.flight_segment(1200, 1300);
        assert_eq!(end, request.end.position, "the 350 ms handoff does not slow the projectile");
        assert!(ads.update(LOCAL_PLAYER, 1649, 0, season3(), &IdTable::default()).is_empty());
        assert!(ads.flying());
    }

    fn incinerator() -> Deployment {
        let frame = Message::parse(&fixture!("season3-incinerator-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0.; 3];
        let weapon = Id::from_guid("2736EF8C5DA75D6200032CAD1A5EE460").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(weapon).unwrap().mechanic else { panic!("Incinerator"); };
        assert!(Deployment::matches(&request, &npc));
        let mut deployment = Deployment::accepted(&request, npc, weapon, request.input_clock, 1000,
            Id { low: 0x400, ..LOCAL_PLAYER }, Id { low: 0x401, ..LOCAL_PLAYER });
        deployment.phase = Phase::Linked;
        deployment.linked_at = 1000;
        deployment
    }

    #[test]
    fn a_reported_hit_ends_the_flight_only_near_the_drones_path() {
        let mut drone = incinerator();
        let origin = drone.position();
        let goal = drone.drone.unwrap().goal;
        let ahead = |metres: f32, side: f32| {
            let length = (goal[0] - origin[0]).hypot(goal[2] - origin[2]);
            let (x, z) = ((goal[0] - origin[0]) / length, (goal[2] - origin[2]) / length);
            [origin[0] + x * metres + z * side, origin[1], origin[2] + z * metres - x * side]
        };
        for far in [ahead(15., 0.), ahead(1., 3.)] {
            drone.drone.as_mut().unwrap().reported_hit = Some(far);
            assert!(!drone.fly(1100, None).unwrap().2, "{far:?} is off the path");
        }
        let near = ahead(3., 0.5);
        drone.drone.as_mut().unwrap().reported_hit = Some(near);
        assert!(drone.fly(1500, None).unwrap().2);
        assert!((super::super::ballistic::distance(drone.position(), near) - DRONE_STANDOFF).abs() < 0.001);
    }

    #[test]
    fn a_drone_stopped_right_after_linking_waits_for_its_client_before_it_detonates() {
        let mut drone = incinerator();
        let origin = drone.position();
        let yaw = drone.yaw();
        let wall = [origin[0] + yaw.sin(), origin[1], origin[2] + yaw.cos()];
        drone.drone.as_mut().unwrap().reported_hit = Some(wall);
        assert!(!drone.fly(1100, None).unwrap().2);
        assert!((super::super::ballistic::distance(origin, drone.position()) - 0.75).abs() < 0.001, "short of the wall");
        assert!(!drone.fly(1400, None).unwrap().2);
        assert!(drone.fly(1500, None).unwrap().2);
        assert!((super::super::ballistic::distance(origin, drone.position()) - 0.75).abs() < 0.001);
    }

    #[test]
    fn incinerator_accelerates_to_its_range_and_hijack_reverses_without_renewing_lifetime() {
        let mut drone = incinerator();
        let origin = drone.position();
        assert_eq!(origin[1], 2.);
        assert_eq!(drone.proxy().unwrap().low, drone.entity.low + 1);
        let (_, patch, finished) = drone.fly(1100, None).unwrap();
        assert!(patch.is_some());
        assert!(!finished);
        let travelled = |at: [f32; 3]| (at[0] - origin[0]).hypot(at[2] - origin[2]);
        assert!((travelled(drone.position()) - 0.125).abs() < 0.001);
        let lifetime = drone.expires_at;
        drone.take_over(2, Some(crate::game::team::Team::Bravo));
        assert_eq!(drone.expires_at, lifetime);
        assert_eq!(drone.taken_by().unwrap().0, 2);
        assert!(drone.fly(1500, None).unwrap().2, "the hijacked route returns to its initial point");
        assert!(travelled(drone.position()) < 0.001);
        assert_eq!(drone.refill_at(30_000), 31_500);
        let mut drone = incinerator();
        assert!(drone.fly(2400, None).unwrap().2);
        assert!((travelled(drone.position()) - 20.).abs() < 0.001);
        assert!(drone.fly(2401, None).is_none(), "expiry cannot explode again");
    }

    #[test]
    fn a_captured_blocking_hit_uses_the_weapon_range_to_reach_the_server_panels() {
        use crate::game::{inventory::Inventory, gameplay::Gameplay, practice_targets};

        let throw = Message::parse(&fixture!("season3-barrier-damage-throw-input")).unwrap();
        let request = input::decode(season3(), &throw.body, LOCAL_PLAYER,
            Some(input::Checkpoint { sequence: 15683, clock: 329776 })).unwrap().throws.remove(0);
        let frame = Message::parse(&fixture!("season3-barrier-shot-input")).unwrap();
        let checkpoint = Some(input::Checkpoint { sequence: 13424, clock: 318464 });
        let action = input::decode(season3(), &frame.body, LOCAL_PLAYER, checkpoint).unwrap().weapon_actions.remove(0);
        let npc = items::deployed_npc();
        let entity = Id { low: 0x8000_0001, ..LOCAL_PLAYER };
        let mut barrier = Deployment::accepted(&request, npc, MAG_BARRIER, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, entity);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity, barrier.instance]);
        ids.add(&barrier.npc_resources());
        barrier.update(LOCAL_PLAYER, barrier.deploy_at, 0, season3(), &ids);
        barrier.update(LOCAL_PLAYER, barrier.deploy_at + 1, 0, season3(), &ids);
        assert_eq!(action.hits[0].entity, entity);
        let ray = &action.rays[0];
        assert!(ray.agents.contains(&entity));
        let spawn = crate::content::Spawn { position: barrier.end.position, angle: barrier.yaw };
        assert!(practice_targets::intersect_boxes(ray, spawn, &npc.hitboxes).is_none(),
            "the client stops on the blocking mesh before the server's authored panels");

        let loadout = crate::content::get().loadouts.iter().find(|loadout| loadout.primary.item_type == action.item_type).unwrap();
        let mut practice = Gameplay::default();
        practice.player.inventory = Inventory::starting_at(action.item.low);
        ids.add(&crate::game::match_info::practice_ids());
        practice.on_player_ready(season3(), &ids, 0).unwrap();
        practice.on_loadout(season3(), loadout.id.into(), &mut ids).unwrap();
        practice.player.input = checkpoint;
        practice.on_input(season3(), &frame.body, &mut ids, 100).unwrap();
        let accepted = practice.take_shots();
        assert_eq!(accepted.len(), 1, "the captured shot consumes authoritative ammunition");
        practice.on_input(season3(), &frame.body, &mut ids, 101).unwrap();
        assert!(practice.take_shots().is_empty(), "a retransmitted shot cannot damage the wall twice");

        for build in [season2(), season3()] {
            let weapon = &build.combat.weapons[&action.item_type];
            let max_distance = weapon.ranges[2] * (1. + accepted[0].bonus.ranges[2]);
            let (_, distance) = barrier.hit(ray, max_distance).unwrap();
            assert!(barrier.hit(ray, distance - 0.01).is_none(), "the server limits the trace distance");
            let mut missed = ray.clone();
            missed.origin.as_mut().unwrap()[1] += 10.; missed.end[1] += 10.;
            assert!(barrier.hit(&missed, max_distance).is_none(), "a claimed candidate alone cannot deal damage");
            assert!(practice_targets::damage(weapon, accepted[0].bonus, distance, crate::content::TargetPart::Body) > 0.);
        }
    }

    #[test]
    fn the_authored_shield_panels_reject_misses_and_damage_shortens_the_lifetime() {
        use crate::game::actions::ProjectileRay;
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0.; 3]; request.direction = [0., 0., 1.];
        let mut barrier = Deployment::accepted(&request, items::deployed_npc(), MAG_BARRIER, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        let ray = ProjectileRay { origin: Some([0., 1., -5.]), end: [0., 1., 5.], agents: vec![barrier.entity], shot: Some((1, 0)), hits: Vec::new() };
        assert!(barrier.hit(&ray, 10.).is_none(), "a flying wall has no blocking surface");
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.entity, barrier.instance]);
        ids.add(&barrier.npc_resources());
        barrier.update(LOCAL_PLAYER, 10_000, 0, season3(), &ids);
        barrier.update(LOCAL_PLAYER, 10_001, 0, season3(), &ids);
        assert!(barrier.hit(&ray, 10.).is_some());
        assert!(barrier.hit(&ProjectileRay { origin: Some([0., 6., -5.]), end: [0., 6., 5.], ..ray.clone() }, 10.).is_none());
        barrier.damage(18., 2000); assert_eq!(barrier.health, 382.);
        barrier.damage(1000., 2001); assert_eq!(barrier.health, 0.);
        assert!(barrier.expired(2001) && barrier.hit(&ray, 10.).is_none());
    }

    #[test]
    fn mag_barrier_faces_the_throw_direction_even_with_zero_landing_rotation() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.direction = [1., 0., 0.];
        request.landing_rotation = [0., 0., 0.];
        let barrier = Deployment::accepted(&request, items::deployed_npc(), MAG_BARRIER, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        let expected = std::f32::consts::FRAC_PI_2;
        assert!((barrier.yaw - expected).abs() < 1e-4, "expected yaw {expected}, got {}", barrier.yaw);
        assert!((barrier.landing_rotation[0] - expected).abs() < 1e-4);
    }

    #[test]
    fn a_turret_round_meets_a_linked_barrier_before_the_soldier_behind_it() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0.; 3]; request.direction = [0., 0., 1.];
        let mut barrier = Deployment::accepted(&request, items::deployed_npc(), MAG_BARRIER, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        assert!(barrier.hit_segment([0., 1., -5.], [0., 1., 5.]).is_none(), "a flying wall has no blocking surface");
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.entity, barrier.instance]);
        ids.add(&barrier.npc_resources());
        barrier.update(LOCAL_PLAYER, 10_000, 0, season3(), &ids);
        barrier.update(LOCAL_PLAYER, 10_001, 0, season3(), &ids);
        let (fraction, distance) = barrier.hit_segment([0., 1., -5.], [0., 1., 5.]).expect("through the wall");
        assert!(fraction < 0.9 && distance < 9., "the wall stops the round well before a soldier 10 m away: {fraction} {distance}");
        assert!(barrier.hit_segment([0., 6., -5.], [0., 6., 5.]).is_none(), "above the wall");
    }

    #[test]
    fn npc_creation_spawn_result_and_removal_match_the_original_codecs() {
        let npc = items::deployed_npc();
        let mut ids = IdTable::default();
        let mut barrier = Deployment { instance: Id { low: 0x201, high: 0x100000000 },
            entity: Id { low: 0x200, high: 0x100000000 }, deploy_at: 0, expires_at: npc.lifetime_ms.unwrap(),
            phase: Phase::Spawning, launch_yaw: 0.25, landing_rotation: [0.25, 0., 0.], counter: 1, health: 400., npc, weapon: MAG_BARRIER, taken_by: None,
            end: TrajectoryEnd { position: [1., 2., 3.], direction: [0., 0., 1.], normal: [0., 1., 0.], elapsed_ms: 0 },
            pos: [1., 2., 3.], stepped_at: 0, linked_at: 0, animated: false, yaw: 0.25, drone: None,
            next_shot: 0, turret_firing: false, tracking: super::super::turret::Tracking::new(0.25), hunter: None, prey: None, pop_up: None, hover: None, origin: [0.; 3], catches: 0, disrupted_until: 0, paused_at: None };
        ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.entity, barrier.instance, npc.npc_template]);
        assert_eq!(barrier.spawn(season3(), LOCAL_PLAYER, &ids), fixture!("season3-barrier-npc-create"));
        assert_eq!(barrier.remove(season3(), LOCAL_PLAYER, &ids), fixture!("season3-barrier-npc-remove"));
        assert_eq!(barrier.spawn(season2(), LOCAL_PLAYER, &ids), fixture!("season2-barrier-npc-create"));
        assert_eq!(barrier.remove(season2(), LOCAL_PLAYER, &ids), fixture!("season2-barrier-npc-remove"));
        barrier.instance.low = 0xF0000040;
        barrier.entity.low = 0xF0010001;
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.instance, barrier.entity]);
        assert_eq!(barrier.spawn_result(season3(), LOCAL_PLAYER, &ids), fixture!("season3-barrier-spawn-result"));
        assert_eq!(barrier.spawn_result(season2(), LOCAL_PLAYER, &ids), fixture!("season2-barrier-spawn-result"));
    }

    #[test]
    fn stolas_uses_body_clearance_in_a_narrow_corridor() {
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        let collision = crate::game::collision::Collision::new([
            ([[-1., 0., 2.], [-1., 4., 2.], [-1., 4., 30.]], solid),
            ([[-1., 0., 2.], [-1., 4., 30.], [-1., 0., 30.]], solid),
            ([[1., 0., 2.], [1., 4., 2.], [1., 4., 30.]], solid),
            ([[1., 0., 2.], [1., 4., 30.], [1., 0., 30.]], solid),
        ]);
        let ability = crate::content::get().ability(Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Stolas") };
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        request.end.position = [0.; 3];
        request.direction = [0., 0., 1.];
        let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        device.phase = Phase::Linked;
        device.linked_at = 1;
        let origin = device.position();
        for now in (100..2100).step_by(33) { device.fly_turret(now, Some(&collision)); }
        assert!(super::super::ballistic::distance(device.position(), origin) > 5.);
    }

    #[test]
    fn stolas_hovers_where_its_flight_ends_and_darts_between_corners_while_it_has_a_target() {
        use super::super::ballistic::distance;
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        // A wall ahead stops the flight at z = 18; one beside it cuts the triangle short at x = 3.
        let collision = crate::game::collision::Collision::new([
            ([[-40., -40., 20.], [40., -40., 20.], [0., 90., 20.]], solid),
            ([[3., -40., -40.], [3., -40., 60.], [3., 90., 10.]], solid),
        ]);
        let ability = crate::content::get().ability(Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Stolas") };
        let evasion = npc.flying_turret.unwrap().evasion;
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        request.end.position = [0.; 3];
        request.direction = [0., 0., 1.];
        let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        device.phase = Phase::Linked;
        device.linked_at = 1;
        let mut now = 0;
        while !device.hovering() { now += 33; device.fly_turret(now, Some(&collision)); assert!(now < 5000); }
        let anchor = device.hover.unwrap().anchor;
        assert!((anchor[2] - 18.).abs() < 0.01, "{anchor:?}");
        let mut fastest = |device: &mut Deployment, target: bool, until: u64| {
            let mut fastest = 0f32;
            while now < until {
                now += 33;
                let from = device.position();
                if target { device.track_target(npc.turret.unwrap(), Some((2, [-10., 2., 0.])), now); }
                device.fly_turret(now, Some(&collision));
                let at = device.position();
                fastest = fastest.max(distance(from, at) / 0.033);
                assert!(distance(at, anchor) <= evasion.reach + 0.01, "it stays around the end of its flight: {at:?}");
                assert!(at[0] < 2.5 && at[1] == anchor[1], "it keeps off the wall beside it: {at:?}");
            }
            fastest
        };
        let drifting = fastest(&mut device, false, 9000);
        assert!((drifting - evasion.drift_speed).abs() < 0.05, "{drifting}");
        let darting = fastest(&mut device, true, 15_000);
        assert!((8. ..20.).contains(&darting), "{darting}");
        assert!((device.yaw - (-10f32 - device.pos[0]).atan2(-device.pos[2])).abs() < 0.2, "it faces its target");
        fastest(&mut device, false, 15_000 + evasion.lose_target_ms + 100);
        assert!((fastest(&mut device, false, 20_000) - evasion.drift_speed).abs() < 0.05, "it calms down after losing its target");
    }

    #[test]
    fn stolas_keeps_a_heading_a_late_viewer_accepts_while_its_target_circles_it() {
        use std::f32::consts::PI;
        let ability = crate::content::get().ability(Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Stolas") };
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        request.end.position = [0.; 3];
        for side in [1., -1.] {
            let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
                Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
            device.phase = Phase::Linked;
            device.linked_at = 1;
            let mut now = 0;
            while !device.hovering() { now += 33; device.fly_turret(now, None); }
            let [x, y, z] = device.hover.unwrap().anchor;
            for step in 0..300 {
                now += 33;
                let angle = side * step as f32 * 0.05;
                device.track_target(npc.turret.unwrap(), Some((2, [x + 20. * angle.sin(), y, z + 20. * angle.cos()])), now);
                device.fly_turret(now, None);
                assert!(device.yaw().abs() <= PI, "heading {} after {step} steps", device.yaw());
            }
        }
    }

    #[test]
    fn legion_clears_floor_seams_but_not_solid_walls() {
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        // A floor seam just above the predicted root, as in the captured Arena deployment.
        let collision = crate::game::collision::Collision::new([
            ([[-20., 0.002, -20.], [20., 0.002, -20.], [20., 0.002, 20.]], solid),
            ([[-20., 0.002, -20.], [20., 0.002, 20.], [-20., 0.002, 20.]], solid),
        ]);
        let ability = crate::content::get().ability(Id::from_guid("2705146762F33EE90002FC1610ACC35B").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Legion") };
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        request.end.position = [0.; 3];
        let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        device.phase = Phase::Linked;
        device.linked_at = 1;
        let goal = [0., 0.7, 10.];
        let mut blocked = device;
        let wall = crate::game::collision::Collision::new([
            ([[-10., -10., 1.], [-10., 10., 1.], [10., 10., 1.]], solid),
            ([[-10., -10., 1.], [10., 10., 1.], [10., -10., 1.]], solid),
        ]);
        for now in (1500..4500).step_by(33) { device.fly_legion(2, goal, now, Some(&collision)); }
        assert!(super::super::ballistic::distance(device.position(), goal) < 1.5);
        for now in (1500..4500).step_by(33) { blocked.fly_legion(2, goal, now, Some(&wall)); }
        assert!(blocked.position()[2] < 1., "the body-centre trace still stops at solid walls");
    }

    #[test]
    fn legion_pops_up_before_it_chases_at_flight_height() {
        let ability = crate::content::get().ability(Id::from_guid("2705146762F33EE90002FC1610ACC35B").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Legion") };
        let config = npc.legion.unwrap();
        assert_eq!((config.flight_height, config.pop_up_height, config.ceiling_drop, config.detected_metadata), (1.4, 1.5, 1.2, 72));
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        request.end.position = [0.; 3];
        let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        device.phase = Phase::Linked;
        device.linked_at = 1;
        let mut low = device;
        let goal = [0., config.flight_height, 10.];
        let mut now = 1500;
        while device.pop_up.is_some() || now == 1500 {
            device.fly_legion(2, goal, now, None);
            let [x, _, z] = device.position();
            if device.pop_up.is_some() { assert_eq!((x, z), (0., 0.), "the pop-up is a straight climb"); }
            now += 33;
            assert!(now < 3000, "the climb ends");
        }
        assert!(device.position()[1] > config.pop_up_height - POP_UP_TOLERANCE - 0.01);
        for tick in (now..now + 3000).step_by(33) { device.fly_legion(2, goal, tick, None); }
        assert!(super::super::ballistic::distance(device.position(), goal) < 0.5, "it closes on the target at flight height");
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        let ceiling = crate::game::collision::Collision::new([
            ([[-5., 1., -5.], [5., 1., -5.], [5., 1., 5.]], solid),
            ([[-5., 1., -5.], [5., 1., 5.], [-5., 1., 5.]], solid),
        ]);
        low.fly_legion(2, goal, 1500, Some(&ceiling));
        let top = low.pop_up.unwrap();
        assert!((top[1] - (config.pop_up_height - config.ceiling_drop)).abs() < 1e-5, "a low ceiling lowers the pop-up");
    }

    #[test]
    fn wolves_drones_pause_for_emp_without_losing_health_or_catching_up() {
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.elapsed_ms = 0;
        for guid in ["3AB3094D62EC7C86000492DBA7C3C2B2", "2705146762F33EE90002FC1610ACC35B"] {
            let ability = crate::content::get().ability(Id::from_guid(guid).unwrap()).unwrap();
            let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("drone") };
            assert!(npc.emp_stun);
            let mut device = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
                Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
            device.phase = Phase::Linked;
            device.linked_at = 1;
            device.prey = Some((2, 1500));
            let mut expected = device;
            device.disrupt(2000, 6000);
            assert!(device.fly_turret(4000, None).is_none());
            assert!(device.fly_legion(2, [10.; 3], 4000, None).is_none());
            assert!(device.standing_turret(4000).is_none());
            assert!(!device.take_turret_shot(4000));
            assert!(!device.legion_detonates(4000, Some(device.position())));
            assert_eq!(device.health, f32::from(npc.max_health));
            device.resume_movement(8000);
            assert_eq!(device.prey, Some((2, 7500)));
            assert_eq!(device.linked_at, 6001);
            assert_eq!(device.expires_at, expected.expires_at, "EMP does not extend a device's lifetime");
            let caught = device.position();
            device.fly_turret(8100, None);
            expected.fly_turret(2100, None);
            if npc.flying_turret.is_some() {
                assert_eq!(device.position(), caught, "the stun ended its flight");
                device.fly_turret(9100, None);
                assert!((super::super::ballistic::distance(device.position(), caught) - 1.5).abs() < 0.01, "and it hovers there");
                assert!(super::super::ballistic::distance(expected.position(), caught) > 10.);
            } else {
                assert_eq!(device.position(), expected.position(), "no movement jump after the stun");
            }
            assert_eq!(device.standing_turret(8100).is_some(), npc.turret.is_some());
            assert_eq!(device.legion(8100).is_some(), npc.legion.is_some());
            assert!(device.damage(100., 8100), "ordinary damage still destroys both drones");
        }
    }

    #[test]
    fn a_turret_keeps_its_rate_of_fire_between_world_ticks() {
        let ability = crate::content::get().ability(Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap()).unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Stolas mechanic") };
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut stolas = Deployment::accepted(&request, npc, ability.item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        // 30 Hz world ticks over 5.97 s at 550 RPM (109 ms): 55 rounds, not one per four ticks (45).
        let shots = (0..180u64).filter(|tick| stolas.take_turret_shot(10_000 + tick * 100 / 3)).count();
        assert_eq!(shots, 55);
    }

    #[test]
    fn a_device_spawns_at_its_graph_offset_and_heals_from_the_impact_point_while_linked() {
        let npc = crate::content::get().ability(Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap()).unwrap().mechanic;
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = npc else { panic!("El Remedio mechanic") };
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [1., 2., 3.];
        let mut remedio = Deployment::accepted(&request, npc, MAG_BARRIER, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x200, ..LOCAL_PLAYER });
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, remedio.entity, remedio.instance]);
        ids.add(&remedio.npc_resources());
        assert_eq!(npc.spawn_height, -0.5);
        assert_eq!(remedio.deploy_at, request.end.elapsed_ms as u64, "El Remedio deploys at impact");
        assert!(remedio.area_heal(remedio.deploy_at).is_none(), "a flying device heals nobody");
        remedio.update(LOCAL_PLAYER, remedio.deploy_at, 0, season3(), &ids);
        remedio.update(LOCAL_PLAYER, remedio.deploy_at + 1, 0, season3(), &ids);
        let (heal, remaining, at) = remedio.area_heal(remedio.deploy_at + 1).unwrap();
        assert_eq!((heal.radius, remaining, at), (6., npc.lifetime_ms.unwrap() - 1, [1., 2., 3.]));
        assert!(remedio.area_heal(remedio.expires_at).is_none());
    }

    #[test]
    fn a_device_created_again_for_its_former_owner_keeps_its_health_and_lifetime() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let entity = Id { low: 0x8000_0001, ..LOCAL_PLAYER };
        let mut barrier = Deployment::accepted(&request, items::deployed_npc(), MAG_BARRIER, request.input_clock, 0, Id { low: 0x201, ..LOCAL_PLAYER }, entity);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity, barrier.instance]);
        ids.add(&barrier.npc_resources());
        barrier.update(LOCAL_PLAYER, barrier.deploy_at, 0, season3(), &ids);
        barrier.update(LOCAL_PLAYER, barrier.deploy_at + 1, 0, season3(), &ids);
        barrier.damage(123., barrier.deploy_at + 2);
        let (expires, health) = (barrier.expires_at, barrier.health);
        let hijacker = Id { low: 0x30001, ..LOCAL_PLAYER };
        ids.add(&[hijacker]);
        let frames = barrier.recreated(hijacker, 777, season3(), &ids);
        let snapshot = events::npc_health_snapshot(season3(), entity, 777, health.ceil() as i32, &barrier.npc, &ids);
        assert!(frames.windows(snapshot.len()).any(|window| window == snapshot), "the damaged health, not a full one");
        assert!(health < f32::from(barrier.npc.max_health));
        assert_eq!((barrier.expires_at, barrier.health), (expires, health), "the lifetime and health stay the server's");
    }

    #[test]
    fn a_standing_spiderbot_steps_along_its_path_at_its_speed() {
        let spiderbot = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(spiderbot).unwrap().mechanic else { panic!("Spiderbot mechanic") };
        let frame = Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0., 0., 0.];
        let entity = Id { low: 0x8000_0001, ..LOCAL_PLAYER };
        let mut spider = Deployment::accepted(&request, npc, items::MAG_BARRIER, request.input_clock, 0, Id { low: 0x201, ..LOCAL_PLAYER }, entity);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&spider.npc_resources());
        ids.add(&spider.graph_ids());
        let mut path = vec![[3.5, 0., 0.], [3.5, 0., 7.]];
        assert!(!spider.advance(&mut path, 7., spider.deploy_at), "a flying device does not run");
        assert_eq!(spider.position(), [0.; 3]);
        spider.update(LOCAL_PLAYER, spider.deploy_at, 0, season3(), &ids);
        spider.update(LOCAL_PLAYER, spider.deploy_at + 1, 0, season3(), &ids);
        let start = spider.deploy_at;
        assert!(!spider.advance(&mut path, 7., start + 100));
        assert!((spider.position()[0] - 0.7).abs() < 1e-3, "7 m/s for 0.1 s: {:?}", spider.position());
        // 0.5 s covers the rest of the first leg and turns into the second.
        for step in 1..=5 { assert!(!spider.advance(&mut path, 7., start + 100 + 100 * step)); }
        assert_eq!(path.len(), 1);
        assert!((spider.position()[2] - 0.7).abs() < 0.8 && (spider.position()[0] - 3.5).abs() < 1e-3, "{:?}", spider.position());
        assert!((spider.yaw() - 0.).abs() < 1e-3, "now heading along +z");
        let mut arrived = false;
        for step in 6..=20 { arrived |= spider.advance(&mut path, 7., start + 100 + 100 * step); }
        assert!(arrived && path.is_empty());
        assert_eq!(spider.position(), [3.5, 0., 7.]);
    }

    #[test]
    fn spiderbot_throws_carry_the_trajectory_graph_and_spawn_in_its_child_graph() {
        let spiderbot = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(spiderbot).unwrap().mechanic else { panic!("Spiderbot mechanic") };
        let frame = Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert_eq!((request.fuse_ms, request.variant, request.end.elapsed_ms), (-1, 0, 286));
        assert!(request.object_ids.iter().all(|&id| id != Id::NULL));
        assert!(Deployment::matches(&request, &npc));
        assert!(!Deployment::matches(&request, &items::deployed_npc()), "a plain throw has no trajectory graph");
        let barrier = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let barrier = input::decode(season3(), &barrier.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert!(!Deployment::matches(&barrier, &npc));

        let instance = Id { low: 0x201, high: 0x0000_0001_0000_0005 };
        let entity = Id { low: 0x8000_0001, ..LOCAL_PLAYER };
        let mut spider = Deployment::accepted(&request, npc, items::MAG_BARRIER, request.input_clock, 0, instance, entity);
        let child = super::super::first_child(instance);
        assert_eq!(child, Id { low: 0x201, high: 0x0000_0001_0000_01f5 });
        assert_eq!(spider.graph_ids(), [instance, entity, child]);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&spider.npc_resources());
        ids.add(&spider.graph_ids());
        assert!(!spider.update(LOCAL_PLAYER, spider.deploy_at, 0, season3(), &ids).is_empty());
        let linked = spider.update(LOCAL_PLAYER, spider.deploy_at + 1, 0, season3(), &ids);
        let expected = spider.spawn_result(season3(), LOCAL_PLAYER, &ids);
        let at = linked.windows(expected.len()).position(|window| window == expected).expect("the result is sent");
        let result = Message::parse(&linked[at..at + expected.len()]).unwrap();
        let waits: Vec<u8> = [2231, 3909].into_iter().flat_map(|node| events::wait_for_source(season3(), LOCAL_PLAYER, child, node, &ids)).collect();
        assert_eq!(linked[at + expected.len()..], waits, "only the graph's link waits follow; the animation commands wait for the client");
        assert!(!spider.animations_due(spider.linked_at + ANIMATION_DELAY_MS - 1));
        assert!(spider.animations_due(spider.linked_at + ANIMATION_DELAY_MS));
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&spider.animations(season3(), &ids));
        let commands: Vec<_> = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect();
        assert_eq!(commands.len(), 2, "the spawn state and the movement animation");
        assert_eq!(commands[0].opcode, season3().events.npc_motion_plan.unwrap());
        assert_eq!(commands[1].opcode, season3().events.ai_anim.unwrap());
        spider.mark_animated();
        assert!(!spider.animations_due(u64::MAX), "once");
        assert_eq!(result.opcode, season3().events.spawn_result);
        let mut reader = crate::wire::Reader::new(&result.body);
        assert_eq!(reader.int().unwrap(), 1);
        assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
        assert_eq!(reader.uint().unwrap(), ids.index(child).unwrap(), "the result goes to the graph that runs SpawnNPC");
        assert_eq!(reader.int().unwrap(), 22);
    }

    #[test]
    fn a_throw_deploys_once_then_links_and_expires() {
        let npc = items::deployed_npc();
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert!(Deployment::matches(&request, &npc));
        let mut barrier = Deployment::accepted(&request, npc, MAG_BARRIER, request.input_clock, 1000,
            Id { low: 0x201, high: 0x100000000 }, Id { low: 0x200, high: 0x100000000 });
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&Deployment::resources(&npc));
        ids.add(&[barrier.instance, barrier.entity]);
        for build in [season2(), season3()] {
            let start = Message::parse(&barrier.start(build, LOCAL_PLAYER, &ids)).unwrap();
            // Original start header: actor, deployment, HUD source, instance, parent resource.
            assert_eq!(&start.body[..5], &[1, 2, 3, 6, 3]);
        }
        assert!(barrier.update(LOCAL_PLAYER, 1000, 52105, season3(), &ids).is_empty());
        assert!(barrier.remove(season3(), LOCAL_PLAYER, &ids).is_empty());
        assert!(!barrier.update(LOCAL_PLAYER, barrier.deploy_at, 52105, season3(), &ids).is_empty());
        let linked = barrier.update(LOCAL_PLAYER, barrier.deploy_at + 1, 52105, season3(), &ids);
        let health = events::npc_health_snapshot(season3(), barrier.entity, 52105, 400, &barrier.npc, &ids);
        assert!(linked.starts_with(&health));
        assert_eq!(Message::parse(&linked[health.len()..]).unwrap().opcode, season3().events.spawn_result);
        assert!(barrier.update(LOCAL_PLAYER, barrier.deploy_at + 2, 52105, season3(), &ids).is_empty());
        assert!(!barrier.expired(barrier.expires_at - 1));
        assert!(barrier.expired(barrier.expires_at));
    }

    #[test]
    fn scrap_turret_survives_time_and_hijack_then_starts_cooldown_when_destroyed() {
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let turret = Id::from_guid("657B1595593EA9AC000034C46FE37752").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(turret).unwrap().mechanic else { panic!("turret") };
        assert!(Deployment::matches(&request, &npc));
        assert_eq!(npc.lifetime_ms, None);
        let mut device = Deployment::accepted(&request, npc, turret, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x8000_0001, ..LOCAL_PLAYER });
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&device.graph_ids());
        ids.add(&device.npc_resources());
        let landed = device.deploy_at;
        assert!(device.standing_turret(landed.saturating_sub(1)).is_none(), "a flying turret cannot aim or fire");
        device.update(LOCAL_PLAYER, landed, 0, season3(), &ids);
        assert!(device.standing_turret(landed).is_none(), "creation must precede linking");
        let linked = device.update(LOCAL_PLAYER, landed + 1, 0, season3(), &ids);
        let acquire = events::metadata_sync(season3(), device.entity, &[(78, events::MetaValue::Float(0.25))], &ids);
        assert!(linked.windows(acquire.len()).any(|frame| frame == acquire), "linking sets the alert graph's acquire time");
        assert!(!device.expired(86_400_000));
        assert_eq!(device.refill_at(40_000), u64::MAX);
        assert!(device.standing_turret(0).is_some());
        assert!(device.take_turret_shot(0));
        assert!(!device.take_turret_shot(199));
        assert!(device.take_turret_shot(200));
        assert!(device.take_turret_shot(10_000));
        assert!(!device.take_turret_shot(10_000), "a delayed tick cannot replay missed rounds as a burst");
        device.take_over(2, Some(crate::game::team::Team::Bravo));
        assert_eq!(device.taken_by(), Some((2, Some(crate::game::team::Team::Bravo))));
        assert!(!device.take_turret_shot(10_199), "hijack preserves the firing cadence");
        assert!(device.take_turret_shot(10_200));
        assert!(!device.expired(86_400_000));
        assert!(!device.damage(249., 86_400_000));
        assert!(device.damage(1., 86_400_001));
        assert!(device.expired(86_400_001));
        assert_eq!(device.refill_at(40_000), 86_440_001);
        assert!(device.standing_turret(86_400_001).is_none(), "a destroyed turret stops tracking");
    }
}
