//! Deployed devices (mechanic "deployed-npc"), such as Mag Barrier: a thrown device starts
//! its native deployment graph, becomes an owned NPC and is removed after its lifetime.
//! Combat damage is not simulated here.

use super::{Argument, StartRequest};
use crate::build::{Build, Codec};
use crate::content::DeployedNpc;
use crate::game::actions::{ThrowRequest, TrajectoryEnd};
use crate::game::events;
use crate::wire::{Id, IdTable, Writer};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase { Flying, Spawning, Linked }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Deployment {
    pub instance: Id,
    pub entity: Id,
    deploy_at: u64,
    expires_at: u64,
    phase: Phase,
    end: TrajectoryEnd,
    heading: f32,
    counter: u8,
    npc: DeployedNpc,
    weapon: Id,
}

impl Deployment {
    /// Syntax alone does not authorize a use: Practice also checks the granted item,
    /// cooldown, sequence and fresh projectile IDs.
    pub fn matches(request: &ThrowRequest, npc: &DeployedNpc) -> bool {
        request.object_ids[0] == Id::NULL && request.fuse_ms == -1
            && request.variant == 0 && (0..=npc.max_flight_ms).contains(&request.end.elapsed_ms)
    }

    pub fn accepted(request: &ThrowRequest, npc: DeployedNpc, weapon: Id, input_clock: i64, now: u64, instance: Id, entity: Id) -> Self {
        let elapsed = input_clock.saturating_sub(request.input_clock).max(0);
        let flight = request.end.elapsed_ms.saturating_sub(elapsed).max(0) as u64;
        Self { instance, entity, deploy_at: now + flight, expires_at: now + flight + npc.lifetime_ms,
            phase: Phase::Flying, end: request.end,
            heading: request.direction[0].atan2(request.direction[2]), counter: request.counter, npc, weapon }
    }

    /// Resources the deployment's events reference, in announcement order.
    pub fn resources(npc: &DeployedNpc) -> [Id; 3] {
        [npc.deploy_script, npc.equip_script, npc.npc_template]
    }

    pub fn expired(&self, now: u64) -> bool { now >= self.expires_at }

    /// Native cooldown starts when the deployed skill ends, not while it is being thrown.
    pub fn refill_at(&self, delay_ms: u64) -> u64 { self.expires_at + delay_ms }

    /// Creation is delivered before the spawn result, in separate input replies.
    /// The native result resolves the object once; it must not precede creation.
    pub fn update(&mut self, actor: Id, now: u64, clock: i64, build: &Build, ids: &IdTable) -> Vec<u8> {
        match self.phase {
            Phase::Flying if now >= self.deploy_at => {
                self.phase = Phase::Spawning;
                let mut frames = self.start(build, actor, ids);
                frames.extend(self.spawn(build, actor, ids));
                frames
            }
            Phase::Spawning => {
                self.phase = Phase::Linked;
                // NPC creation does not initialize health. The native HUD reads its 0..100 resource.
                let mut frames = events::health_snapshot(build, self.entity, clock, 100, ids);
                frames.extend(self.spawn_result(build, actor, ids));
                frames
            }
            _ => Vec::new(),
        }
    }

    pub fn remove(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if self.phase == Phase::Flying { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        w.uint(1);
        w.id(self.entity);
        w.into_message(build.events.remove_entity)
    }

    fn start(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let [x, y, z] = self.end.position;
        let [dx, dy, dz] = self.end.direction;
        let [nx, ny, nz] = self.end.normal;
        let (s, c) = self.heading.sin_cos();
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, \
            HitSurfaceNormal = {nx} {ny} {nz}, ThrowId = {}, TimeLeftMS = -1, \
            TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ {c} 0 {s} {x}, 0 1 0 {y}, {} 0 {c} {z}, 0 0 0 1, }}, Type = \"Ballistic\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = {} 0 0, myOvercooked = false, myTimedOut = false, }}",
            self.counter, -s, self.weapon.to_guid(), self.heading);
        // Native child graphs inherit their equipment resource for HUD lookup.
        let equip = self.npc.equip_script;
        StartRequest { actor, scripts: [self.npc.deploy_script, equip, equip], instance: self.instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: 0, reused_instance: false }.message(ids, build)
    }

    /// Original common-agent factory defaults followed by NPC ownership.
    fn spawn(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        for coordinate in self.end.position { w.float(coordinate); }
        w.float(self.heading);
        w.id(Id::NULL);
        w.empty(); w.int(0); w.id(Id::NULL); w.empty(); w.int(0);
        w.boolean(false);
        // Agent state counters and the initial attribute map, not hit points.
        for _ in 0..build.layout.npc_state_counters { w.int(0); }
        w.empty();
        w.id(self.entity);
        w.uint(u32::try_from(self.entity.low).expect("server NPC handle"));
        w.int(-1);
        if build.codec == Codec::Season3 { w.uint(0); }
        w.boolean(true);
        w.int(2); // NPC agent role; the template supplies the archetype.
        for _ in 0..3 { w.int(0); }
        w.id(Id::NULL); w.float(0.); w.int(0);
        w.empties(9);
        w.int(-2); w.boolean(false);
        w.id(actor); w.uint(u32::MAX); w.boolean(false);
        w.id(Id::NULL); w.id(self.npc.npc_template);
        w.byte(0); w.int(58);
        w.id(Id::NULL); w.id(self.instance); w.id(Id::NULL);
        w.boolean(false); w.boolean(false); w.boolean(false);
        w.string("");
        w.into_message(build.events.create_npc)
    }

    fn spawn_result(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(1); w.id(actor); w.id(self.instance); w.int(self.npc.spawn_node); w.boolean(false);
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
    fn npc_creation_spawn_result_and_removal_match_the_original_codecs() {
        let npc = items::deployed_npc();
        let mut ids = IdTable::default();
        let mut barrier = Deployment { instance: Id { low: 0x201, high: 0x100000000 },
            entity: Id { low: 0x200, high: 0x100000000 }, deploy_at: 0, expires_at: npc.lifetime_ms,
            phase: Phase::Spawning, heading: 0.25, counter: 1, npc, weapon: MAG_BARRIER,
            end: TrajectoryEnd { position: [1., 2., 3.], direction: [0., 0., 1.], normal: [0., 1., 0.], elapsed_ms: 0 } };
        ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.entity, barrier.instance, npc.npc_template]);
        assert_eq!(barrier.spawn(season3(), LOCAL_PLAYER, &ids), fixture!("season3-barrier-npc-create"));
        assert_eq!(barrier.remove(season3(), &ids), fixture!("season3-barrier-npc-remove"));
        assert_eq!(barrier.spawn(season2(), LOCAL_PLAYER, &ids), fixture!("season2-barrier-npc-create"));
        assert_eq!(barrier.remove(season2(), &ids), fixture!("season2-barrier-npc-remove"));
        barrier.instance.low = 0xF0000040;
        barrier.entity.low = 0xF0010001;
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.instance, barrier.entity]);
        assert_eq!(barrier.spawn_result(season3(), LOCAL_PLAYER, &ids), fixture!("season3-barrier-spawn-result"));
        assert_eq!(barrier.spawn_result(season2(), LOCAL_PLAYER, &ids), fixture!("season2-barrier-spawn-result"));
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
            assert_eq!(&start.body[..5], &[1, 2, 3, 5, 3]);
        }
        assert!(barrier.update(LOCAL_PLAYER, 1000, 52105, season3(), &ids).is_empty());
        assert!(barrier.remove(season3(), &ids).is_empty());
        assert!(!barrier.update(LOCAL_PLAYER, barrier.deploy_at, 52105, season3(), &ids).is_empty());
        let linked = barrier.update(LOCAL_PLAYER, barrier.deploy_at + 1, 52105, season3(), &ids);
        let health = events::health_snapshot(season3(), barrier.entity, 52105, 100, &ids);
        assert!(linked.starts_with(&health));
        assert_eq!(Message::parse(&linked[health.len()..]).unwrap().opcode, season3().events.spawn_result);
        assert!(barrier.update(LOCAL_PLAYER, barrier.deploy_at + 2, 52105, season3(), &ids).is_empty());
        assert!(!barrier.expired(barrier.expires_at - 1));
        assert!(barrier.expired(barrier.expires_at));
    }
}
