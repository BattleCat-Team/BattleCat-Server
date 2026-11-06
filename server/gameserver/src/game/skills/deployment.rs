//! Deployable devices: native graph, owned NPC, shield health and timed removal.

use super::{Argument, StartRequest};
use crate::build::Build;
use crate::content::{AreaHeal, DeployedNpc};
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
    health: f32,
    /// The player (connection) and team that took the device over with Hijack. It stays in its
    /// original owner's slot, which keeps the lifetime, cooldown and cleanup.
    taken_by: Option<(usize, Option<crate::game::team::Team>)>,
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
        Self { instance, entity, deploy_at: now + flight, expires_at: now + flight + npc.lifetime_ms,
            phase: Phase::Flying, end: request.end,
            heading: request.direction[0].atan2(request.direction[2]), counter: request.counter, health: f32::from(npc.max_health), npc, weapon, taken_by: None }
    }

    /// Resources the deployment's events reference, in announcement order.
    pub fn resources(npc: &DeployedNpc) -> [Id; 4] {
        [npc.deploy_script, npc.equip_script, npc.npc_template, npc.health_attribute]
    }

    /// Scripts and template of this deployment's NPC.
    pub fn npc_resources(&self) -> [Id; 4] {
        Self::resources(&self.npc)
    }

    pub fn expired(&self, now: u64) -> bool { now >= self.expires_at }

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
        ids
    }

    /// The area the device applies while it stands, how long it still does and where.
    pub fn area_heal(&self, now: u64) -> Option<(AreaHeal, u64, [f32; 3])> {
        if self.phase != Phase::Linked || self.expired(now) { return None; }
        Some((self.npc.area_heal?, self.expires_at - now, self.end.position))
    }

    /// Native cooldown starts when the deployed skill ends, not while it is being thrown.
    pub fn refill_at(&self, delay_ms: u64) -> u64 { self.expires_at + delay_ms }

    /// The game mode's refill delay, or the native cooldown without one.
    pub fn refill_delay(&self, refill: Option<crate::game::abilities::Refill>) -> u64 {
        refill.map_or(self.npc.cooldown_ms, |refill| refill.ability_ms)
    }

    /// Advances to the next phase when it is due and returns what the owner's client receives.
    /// Creation is delivered before the spawn result, in separate input replies.
    /// The native result resolves the object once; it must not precede creation.
    pub fn update(&mut self, actor: Id, now: u64, clock: i64, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.phase = match self.phase {
            Phase::Flying if now >= self.deploy_at => Phase::Spawning,
            Phase::Spawning => Phase::Linked,
            _ => return Vec::new(),
        };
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
                frames
            }
        }
    }

    /// The deployment as it was created, once it left its flight.
    pub fn created(&self) -> Option<Self> {
        (self.phase != Phase::Flying).then_some(Self { phase: Phase::Spawning, ..*self })
    }

    /// The same deployment under another client's graph instance and entity.
    pub fn with_ids(&self, instance: Id, entity: Id) -> Self {
        Self { instance, entity, ..*self }
    }

    pub fn linked(&self) -> bool { self.phase == Phase::Linked }

    /// Hijack: the device serves `team` and its player from now on.
    pub fn take_over(&mut self, by: usize, team: Option<crate::game::team::Team>) {
        self.taken_by = Some((by, team));
    }

    /// The player and team that took the device over, if anyone did.
    pub fn taken_by(&self) -> Option<(usize, Option<crate::game::team::Team>)> { self.taken_by }

    /// The device's team: the hijacker's once taken, otherwise its owner's.
    pub fn team(&self, owner_team: Option<crate::game::team::Team>) -> Option<crate::game::team::Team> {
        self.taken_by.map_or(owner_team, |(_, team)| team)
    }

    pub fn alive(&self) -> bool { self.health > 0. }

    pub fn position(&self) -> [f32; 3] { self.end.position }

    pub fn remote_script(&self) -> Option<Id> { self.npc.remote_script }

    /// The metadata the deployment graph sets on its NPC in the owner's client.
    pub fn replicated(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        use events::MetaValue;
        self.npc.replicated.map_or_else(Vec::new, |metadata| events::metadata_sync(build, self.entity,
            &[(metadata.deployed, MetaValue::Bool(true)), (metadata.number_in_radius, MetaValue::Int(1))], ids))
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
        let spawn = crate::content::Spawn { position: self.end.position, angle: self.heading };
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

    pub fn remove(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if self.phase == Phase::Flying { return Vec::new(); }
        events::remove_entity(build, self.entity, ids)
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
        let [x, y, z] = self.end.position;
        crate::game::npc::Npc { entity: self.entity, template: self.npc.npc_template,
            spawn: crate::content::Spawn { position: [x, y + self.npc.spawn_height, z], angle: self.heading },
            owner: actor, instance: self.spawn_instance() }.create(build, ids)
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
        let spawn = crate::content::Spawn { position: barrier.end.position, angle: barrier.heading };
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
    fn npc_creation_spawn_result_and_removal_match_the_original_codecs() {
        let npc = items::deployed_npc();
        let mut ids = IdTable::default();
        let mut barrier = Deployment { instance: Id { low: 0x201, high: 0x100000000 },
            entity: Id { low: 0x200, high: 0x100000000 }, deploy_at: 0, expires_at: npc.lifetime_ms,
            phase: Phase::Spawning, heading: 0.25, counter: 1, health: 400., npc, weapon: MAG_BARRIER, taken_by: None,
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
        assert!(remedio.area_heal(remedio.deploy_at).is_none(), "a flying device heals nobody");
        remedio.update(LOCAL_PLAYER, remedio.deploy_at, 0, season3(), &ids);
        remedio.update(LOCAL_PLAYER, remedio.deploy_at + 1, 0, season3(), &ids);
        let (heal, remaining, at) = remedio.area_heal(remedio.deploy_at + 1).unwrap();
        assert_eq!((heal.radius, remaining, at), (6., npc.lifetime_ms - 1, [1., 2., 3.]));
        assert!(remedio.area_heal(remedio.expires_at).is_none());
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
        let result = &linked[linked.len() - spider.spawn_result(season3(), LOCAL_PLAYER, &ids).len()..];
        let result = Message::parse(result).unwrap();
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
        assert!(barrier.remove(season3(), &ids).is_empty());
        assert!(!barrier.update(LOCAL_PLAYER, barrier.deploy_at, 52105, season3(), &ids).is_empty());
        let linked = barrier.update(LOCAL_PLAYER, barrier.deploy_at + 1, 52105, season3(), &ids);
        let health = events::npc_health_snapshot(season3(), barrier.entity, 52105, 400, &barrier.npc, &ids);
        assert!(linked.starts_with(&health));
        assert_eq!(Message::parse(&linked[health.len()..]).unwrap().opcode, season3().events.spawn_result);
        assert!(barrier.update(LOCAL_PLAYER, barrier.deploy_at + 2, 52105, season3(), &ids).is_empty());
        assert!(!barrier.expired(barrier.expires_at - 1));
        assert!(barrier.expired(barrier.expires_at));
    }
}
