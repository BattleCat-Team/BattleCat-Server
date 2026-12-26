//! Original NPC creation message shared by training targets and deployed devices, and the
//! creation base it shares with other players' agents.

use anyhow::Context;

use crate::{build::{Build, Codec}, content::Spawn, wire::{Id, IdTable, Writer}};

/// Dynamic NPC handles in one recipient's world, clear of local equipment, range targets,
/// soldiers and admin stand-ins. Unlike item/graph IDs these must fit in 32 bits.
pub struct Handles {
    available: std::ops::RangeInclusive<u32>,
}

impl Default for Handles {
    fn default() -> Self { Self { available: 0x8000_0000..=u32::MAX } }
}

impl Handles {
    pub fn allocate(&mut self) -> anyhow::Result<Id> {
        let handle = self.available.next().context("NPC network handles exhausted")?;
        Ok(Id { low: u64::from(handle), ..super::world::LOCAL_PLAYER })
    }
}

pub struct Npc {
    pub entity: Id,
    pub template: Id,
    pub spawn: Spawn,
    pub owner: Id,
    pub instance: Id,
}

/// The agent kind at creation base +752 (S3 109b150): 1 builds a full soldier, 2 looks up an NPC
/// template; 4 builds a lighter agent that crashes a gameplay world.
pub const PLAYER_ROLE: i32 = 1;
const NPC_ROLE: i32 = 2;

impl Npc {
    pub fn create(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        write_base(&mut w, build, self.spawn, self.entity, NPC_ROLE, None, None, -1, Levels::default());
        w.id(self.owner); w.uint(u32::MAX); w.boolean(false);
        w.id(Id::NULL); w.id(self.template);
        w.byte(0); w.int(58);
        w.id(Id::NULL); w.id(self.instance); w.id(Id::NULL);
        w.boolean(false); w.boolean(false); w.boolean(false);
        w.string("");
        w.into_message(build.events.create_npc)
    }
}

/// One waypoint in an `RShared_NPCMotionPlanNetworkEvent` (S3 `1a73ac0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionPoint {
    pub position: [f32; 3],
    pub start_facing: [f32; 3],
    pub end_facing: [f32; 3],
    pub time_ms: u64,
    pub speed: f32,
    pub distance: f32,
    /// An animated segment (type 1) names the animation the NPC plays along the segment that starts here.
    pub animation: Option<&'static str>,
}

/// An NPC path update (`RShared_NPCMotionPlanNetworkEvent`, S3 event 28, serializer `1a72fc0`).
/// The client queues it on the NPC's movement controller with its receive time (`1193900`); what the
/// follower uses relative point times and the event's elapsed playhead offset.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionPlan {
    pub entity: Id,
    pub plan_id: u64,
    pub facing: [f32; 3],
    pub duration_ms: u64,
    pub distance: f32,
    /// Index in the NPC's compiled motion-pattern profile; the native controller starts at 1.
    pub motion_group: i32,
    pub points: Vec<MotionPoint>,
}

/// `RShared_AIAnimNetworkEvent`: kind 1 creates a named animation layer, using the global command registry;
/// kind 3 sets the movement state's name. Named NPC states use type-1 motion segments instead.
pub fn ai_anim(build: &Build, ids: &IdTable, entity: Id, name: &str, kind: i32) -> Vec<u8> {
    let Some(opcode) = build.events.ai_anim else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.string(name);
    w.int(kind);
    w.into_message(opcode)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponAim {
    pub target: Id,
    /// Target-relative point, resolved to world space by the native snapshot consumer.
    pub offset: [f32; 3],
}

/// The template's default Player faction (`6994C4B6534699A60000001372FEB686`), required on a firing
/// turret NPC so the client's weapon HUD update does not dereference a missing player faction component.
pub const PLAYER_FACTION: Id = Id { low: 0x6994_C4B6_5346_99A6, high: 0x0000_0013_72FE_B686 };

/// Deterministic per-view weapon item instance for a deployed turret NPC.
pub fn turret_weapon_id(instance: Id) -> Id {
    super::skills::nth_child(instance, 50)
}

/// Binds the turret's weapon item after link: faction snapshot (`0x200`), inventory add/equip,
/// and the agent-state draw impulse (`0x10000000`) so the AI weapon usage is ready to fire.
/// The turret weapon definition has `myHasUnlimitedAmmo`, so no ammo snapshot is needed.
pub fn turret_weapon_setup(build: &Build, ids: &IdTable, entity: Id, instance: Id, weapon_type: Id) -> Vec<u8> {
    let mut frames = Vec::new();
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(2);
    w.u64(0x200);
    w.id(PLAYER_FACTION);
    frames.extend(w.into_message(build.events.health_snapshot));
    frames.extend(super::inventory::grant_npc_weapon(build, entity, turret_weapon_id(instance), weapon_type, ids));
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(2);
    w.u64(1);
    w.uint(0x1000_0000);
    w.uint(0x1000_0000);
    frames.extend(w.into_message(build.events.health_snapshot));
    frames
}

/// Sets or clears the AI fire trigger (agent state bit 2) on a standing turret NPC.
pub fn turret_firing(build: &Build, ids: &IdTable, entity: Id, firing: bool) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(2);
    w.u64(1);
    w.uint(2);
    w.uint(if firing { 2 } else { 0 });
    w.into_message(build.events.health_snapshot)
}

/// The graph reads the detection component's alert enum, independently of the weapon target.
/// Event 49 also carries the controlling agent, which must remain the NPC's creation owner.
pub fn turret_aim(build: &Build, ids: &IdTable, entity: Id, owner: Id, aim: Option<WeaponAim>) -> Vec<u8> {
    let Some(event) = build.events.ai_component else { return Vec::new(); };
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.id(owner);
    w.byte(if aim.is_some() { 11 } else { 2 }); // AI_AlertLevel: Combat / Idle.
    let mut frames = w.into_message(event);
    // Agent snapshot mask 2 updates the weapon target reference and world-space aim point.
    // The visual updater leaves AimTargetPositionLocal unchanged without that reference.
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(2);
    w.u64(2);
    for axis in aim.map_or([0.; 3], |aim| aim.offset) { w.float(axis); }
    w.id(aim.map_or(Id::NULL, |aim| aim.target));
    frames.extend(w.into_message(build.events.health_snapshot));
    frames
}

#[cfg(test)]
mod aim_tests {
    use super::*;
    #[test]
    fn turret_alert_precedes_weapon_aim_and_returns_to_idle_without_changing_controller() {
        use crate::{build, game::world::LOCAL_PLAYER, wire::{Message, FrameReader}};
        let entity = Id { low: 0x8000_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        for (point, expected) in [(Some(WeaponAim { target: LOCAL_PLAYER, offset: [1., 2., 3.] }), fixture!("season3-turret-alert-combat-raw")),
            (None, fixture!("season3-turret-alert-idle-raw")),
            (Some(WeaponAim { target: LOCAL_PLAYER, offset: [1., 2., 3.] }), fixture!("season3-turret-alert-combat-raw"))] {
            let bytes = turret_aim(build::season3(), &ids, entity, LOCAL_PLAYER, point);
            let mut r = FrameReader::default();
            r.push(&bytes);
            let alert = Message::parse(&r.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!(alert.opcode, 49);
            assert_eq!(alert.body, expected);
            let focus = Message::parse(&r.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!(focus.opcode, build::season3().events.health_snapshot);
            if point.is_some() {
                assert_eq!(focus.body, fixture!("season3-turret-weapon-aim-raw"));
            } else {
                let mut fields = crate::wire::Reader::new(&focus.body);
                assert_eq!(fields.uint().unwrap(), 2);
                assert_eq!(fields.byte().unwrap(), 2);
                assert_eq!(fields.u64().unwrap(), 2);
                assert_eq!(fields.finite_vec3().unwrap(), [0.; 3]);
                assert_eq!(fields.uint().unwrap(), 0);
                fields.finish().unwrap();
            }
            assert!(r.next_frame().unwrap().is_none());
        }
        // S2 event 46 (`1a65950`, handler `2ac48f0`) is S3 49; both native snapshot codecs read the aim body.
        let aim = Some(WeaponAim { target: LOCAL_PLAYER, offset: [1., 2., 3.] });
        let mut r = FrameReader::default();
        r.push(&turret_aim(build::season2(), &ids, entity, LOCAL_PLAYER, aim));
        let alert = Message::parse(&r.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((alert.opcode, alert.body), (46, fixture!("season3-turret-alert-combat-raw")));
        let focus = Message::parse(&r.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((focus.opcode, focus.body), (build::season2().events.health_snapshot, fixture!("season3-turret-weapon-aim-raw")));
    }


}

impl MotionPlan {
    /// The smallest playhead offset that starts a plan on an idle controller.
    pub const MIN_ELAPSED_MS: u64 = 1;

    /// Replaces an unfinished client path with a stationary segment at the authoritative position.
    pub fn stop(entity: Id, plan_id: u64, position: [f32; 3], heading: f32) -> Self {
        let mut plan = Self::segment(entity, plan_id, position, position, 0., heading);
        plan.duration_ms = 1;
        plan.points[1].time_ms = 1;
        plan
    }

    pub fn animation(entity: Id, plan_id: u64, position: [f32; 3], heading: f32, name: &'static str, duration_ms: u64) -> Self {
        let mut plan = Self::through(entity, plan_id, position, &[position], 0., heading, Some(name));
        plan.duration_ms = duration_ms;
        plan.points[1].time_ms = duration_ms;
        plan
    }

    /// A single linear segment from `from` to `to` at `speed` m/s.
    pub fn segment(entity: Id, plan_id: u64, from: [f32; 3], to: [f32; 3], speed: f32, heading: f32) -> Self {
        Self::through(entity, plan_id, from, &[to], speed, heading, None)
    }

    /// The same path while looking one way instead of along it.
    pub fn facing(mut self, heading: f32) -> Self {
        self.facing = [heading.sin(), 0., heading.cos()];
        for point in &mut self.points { (point.start_facing, point.end_facing) = (self.facing, self.facing); }
        self
    }

    /// A path from `from` through `waypoints` at `speed` m/s; a point's time and distance count from `from`.
    pub fn through(entity: Id, plan_id: u64, from: [f32; 3], waypoints: &[[f32; 3]], speed: f32, heading: f32, run_animation: Option<&'static str>) -> Self {
        let mut points = vec![MotionPoint { position: from, start_facing: [0.; 3], end_facing: [0.; 3], time_ms: 0, speed, distance: 0., animation: None }];
        let (mut previous, mut total) = (from, 0.);
        let mut facing = [heading.sin(), 0., heading.cos()];
        let first = facing;
        for &to in waypoints {
            let d: [f32; 3] = std::array::from_fn(|i| to[i] - previous[i]);
            let leg = d.iter().map(|v| v * v).sum::<f32>().sqrt();
            let horizontal = d[0].hypot(d[2]);
            if horizontal > 1e-4 { facing = [d[0] / horizontal, 0., d[2] / horizontal]; }
            let start = points.last_mut().expect("path starts with its origin");
            start.start_facing = facing;
            start.end_facing = facing;
            total += leg;
            let time_ms = if speed > 0. { ((total / speed) * 1000.).round().max(1.) as u64 } else { 0 };
            points.push(MotionPoint { position: to, start_facing: facing, end_facing: facing, time_ms, speed, distance: total, animation: None });
            previous = to;
        }
        if points.len() == 1 { points[0].start_facing = first; points[0].end_facing = first; }
        if let Some(animation) = run_animation {
            let last = points.len() - 1;
            for point in &mut points[..last] { point.animation = Some(animation); }
        }
        let duration_ms = points.last().map_or(0, |point| point.time_ms);
        Self { entity, plan_id, facing, duration_ms, distance: total, motion_group: 1, points }
    }

    /// The plan's signed clock at event +96 is how far into the plan the follower already is (Xbox `1425b9e50`/`1425b9f60`
    /// advance its playhead by it before the first frame). A plan with 0 there starts only while the controller is already
    /// following one, so a new plan carries at least 1 ms.
    pub fn encode(&self, build: &Build, ids: &IdTable, elapsed_ms: u64) -> Vec<u8> {
        let Some(opcode) = build.events.npc_motion_plan else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(self.entity);
        w.byte(0);
        // Native writer 1d4bd0 encodes signed 64-bit values with ZigZag,
        // including the nonnegative plan number and relative clocks.
        w.i64(self.plan_id as i64);
        for coordinate in self.facing { w.float(coordinate); }
        w.i64(self.duration_ms as i64);
        w.float(self.distance);
        w.i64(elapsed_ms as i64);
        w.int(-1);
        // S2 1a6e220 has no int between +104 and the flags.
        if build.codec == Codec::Season3 { w.int(0); }
        w.u16(0);
        w.int(self.motion_group);
        w.uint(self.points.len() as u32);
        for point in &self.points {
            w.int(i32::from(point.animation.is_some()));
            w.int(0);
            for coordinate in point.position { w.float(coordinate); }
            for coordinate in point.start_facing { w.float(coordinate); }
            for coordinate in point.end_facing { w.float(coordinate); }
            w.i64(point.time_ms as i64);
            w.float(point.speed);
            w.float(point.distance);
            if let Some(animation) = point.animation {
                // Type 1 adds: a float (+76), an int (+72), three floats (+104..112), two table indices
                // (+116, +120; -1 is none) and two strings (+128 the animation, +144).
                w.float(0.);
                w.int(0);
                for _ in 0..3 { w.float(0.); }
                w.int(-1);
                w.int(-1);
                w.string(animation);
                w.string("");
            }
            w.u16(1);
        }
        w.into_message(opcode)
    }
}

/// A soldier's levels in the creation base; an NPC has none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Levels {
    pub player: i32,
    pub prestige: i32,
}

/// The XP type of the creation base's first level (S3 109b150).
const FIRST_LEVEL_TYPE: usize = 8;

/// The creation base that NPC and player creation share (S3 232b370).
/// `input_sequence` (+888) seeds a remote soldier's input playback (S3 fdfde0): it plays relayed
/// records that build on it, or a stream starting at sequence 0. -1 waits for that start.
/// A player's `name` fills both name texts (S3 109b150): +32 becomes the agent's name (+1440, the
/// match roster's), +312 its player name (+1120), which the player profile of another player's
/// soldier shows in the kill feed, death screen and team bars. Line -1 marks literal text.
pub fn write_base(w: &mut Writer, build: &Build, spawn: Spawn, entity: Id, role: i32, name: Option<&str>,
    initial_health: Option<i32>, input_sequence: i32, levels: Levels) {
    for coordinate in spawn.position { w.float(coordinate); }
    w.float(spawn.angle);
    let (text_id, text, line) = name.map_or((Id::NULL, "", 0), |name| (super::match_roster::LITERAL_NAME, name, -1));
    for _ in 0..2 {
        w.id(text_id);
        w.string(text);
        w.int(line);
    }
    w.boolean(false);
    // +592: the agent's level per XP type. The scoreboard, death screen and player cards take another
    // player's level from their agent once it exists, not from the profile cache (S3 `1c89e40`).
    let xp = &super::progression::config().player_xp;
    for xp_type in (FIRST_LEVEL_TYPE..).take(build.layout.agent_levels) {
        w.int(if xp_type == xp.xp_type_index { levels.player }
            else if xp_type == xp.prestige_xp_type_index { levels.prestige } else { 0 });
    }
    w.empty();
    w.id(entity);
    w.uint(u32::try_from(entity.low).expect("server agent handle"));
    w.int(input_sequence);
    if build.codec == Codec::Season3 { w.uint(0); }
    w.boolean(true);
    w.int(role);
    for _ in 0..3 { w.int(0); }
    w.id(Id::NULL); w.float(0.); w.int(0);
    w.empties(8);
    match initial_health {
        Some(health) => {
            w.u64(0x10); // Initial agent snapshot: health, before the agent's first update.
            w.i64(0);
            w.int(health);
            w.int(0);
        }
        None => w.u64(0), // NPC templates provide their initial resources.
    }
    w.int(-2); w.boolean(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn a_remote_wall_keeps_its_network_handle_32_bit_and_its_graph_id_64_bit() {
        let actor = Id { low: 0x30001, ..LOCAL_PLAYER };
        let mut handles = Handles::default();
        let entity = handles.allocate().unwrap();
        let instance = crate::game::inventory::Inventory::for_agent(actor).instance();
        assert!(entity.low <= u64::from(u32::MAX));
        assert!(instance.low > u64::from(u32::MAX));
        let npc = Npc { entity, instance, owner: actor, template: crate::content::items::deployed_npc().npc_template,
            spawn: Spawn { position: [1., 2., 3.], angle: 0.25 } };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, actor, entity, instance, npc.template]);
        for (build, expected) in [(season2(), fixture!("season2-remote-barrier-create-raw")),
            (season3(), fixture!("season3-remote-barrier-create-raw"))] {
            let message = Message::parse(&npc.create(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.create_npc);
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn exhausted_network_handles_fail_without_wrapping_into_another_namespace() {
        let mut handles = Handles { available: u32::MAX..=u32::MAX };
        assert_eq!(handles.allocate().unwrap().low, u64::from(u32::MAX));
        assert!(handles.allocate().is_err());
    }

    #[test]
    fn range_target_creation_matches_both_original_codecs_and_validators() {
        let npc = Npc {
            entity: Id { low: 0x10000, high: 0x100000000 },
            template: Id::from_guid("93D8B0CA618A38C50005FABB666876C5").unwrap(),
            spawn: Spawn { position: [-784.78674, 25.0017, 279.47513], angle: std::f32::consts::FRAC_PI_2 },
            owner: Id::NULL, instance: Id::NULL,
        };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, npc.entity, npc.template]);
        for (build, raw) in [(season2(), fixture!("season2-range-target-create-raw")),
                             (season3(), fixture!("season3-range-target-create-raw"))] {
            let event = Message::parse(&npc.create(build, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.create_npc);
            assert_eq!(event.body, raw);
        }
    }

    #[test]
    fn npc_motion_plan_matches_the_native_serializers_and_validators() {
        let mut handles = Handles::default();
        let entity = handles.allocate().unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let plan = MotionPlan::segment(entity, 1, [1., 2., 3.], [1., 2., 6.5], 7., 0.);
        for (build, opcode, raw) in [(season3(), 28, fixture!("season3-npc-motion-signed")),
                                     (season2(), 25, fixture!("season2-npc-motion-signed"))] {
            let event = Message::parse(&plan.encode(build, &ids, 1)).unwrap();
            assert_eq!(event.opcode, opcode);
            assert_eq!(event.body, raw);
        }
    }

    #[test]
    fn stopping_replaces_the_plan_with_a_zero_speed_segment() {
        let entity = Handles::default().allocate().unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let plan = MotionPlan::stop(entity, 2, [1., 2., 3.], 0.);
        let event = Message::parse(&plan.encode(season3(), &ids, MotionPlan::MIN_ELAPSED_MS)).unwrap();
        assert_eq!(event.body, fixture!("season3-npc-motion-stop"));
        assert_eq!(plan.points[0].position, plan.points[1].position);
        assert!(plan.points.iter().all(|point| point.speed == 0.));
    }

    #[test]
    fn spawn_uses_a_named_state_segment_and_the_loaded_motion_pattern() {
        let entity = Handles::default().allocate().unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let plan = MotionPlan::animation(entity, 0, [1., 2., 3.], 0., "Spawn", 180);
        assert_eq!(Message::parse(&plan.encode(season3(), &ids, 1)).unwrap().body,
            fixture!("season3-spiderbot-spawn-plan"));
        assert_eq!(plan.motion_group, 1);
    }
}
