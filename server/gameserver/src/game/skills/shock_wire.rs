//! GS-Kommando's Shock Wire (`skill016`): ground-placed electric barrier with spool charges,
//! max-3 active instance eviction, Hijack ownership transfer, and bullet immunity.

use crate::build::Build;
use crate::content::ShockWire;
use crate::game::abilities::Refill;
use crate::game::collision::Collision;
use crate::game::events;
use crate::game::navigation::Navigation;
use crate::game::object_state::{self, WorldSkillObject};
use crate::game::remote_player::Shown;
use crate::game::world::LOCAL_PLAYER;
use crate::wire::{Id, IdTable};

use super::{ObjectRequest, StartRequest};

/// How far from its owner a client-placed wire may land; aimed placement reaches a few metres.
const MAX_PLACEMENT_DISTANCE: f32 = 15.;

/// Shock Wire's collision radius (`SkillObjectSphericalExplosionDetectorComponent::myRadius`).
const HIT_RADIUS: f32 = 2.0;

/// Distance from `point` to a vertical cylinder of radius `radius` centered at `base` (flat bottom).
pub(super) fn cylinder_surface_distance(point: [f32; 3], base: [f32; 3], radius: f32, height: f32) -> f32 {
    let flat = ((point[0] - base[0]).hypot(point[2] - base[2]) - radius).max(0.);
    let dy = if point[1] < base[1] {
        base[1] - point[1]
    } else if point[1] > base[1] + height {
        point[1] - (base[1] + height)
    } else {
        0.
    };
    flat.hypot(dy)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireObject {
    pub object: Id,
    pub source: Id,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub health: f32,
    pub order: u64,
    pub config: ShockWire,
    pub weapon: Id,
}

impl WireObject {
    pub fn world(&self, owner: Id) -> WorldSkillObject {
        WorldSkillObject {
            object: self.object,
            owner,
            source: self.source,
            kind: crate::content::PredictedObject {
                type_id: self.config.object.type_id,
                spawn_node: self.config.object.spawn_node,
                health: Some(self.config.object.health),
                emp_damage: None,
            },
            position: self.position,
            rotation: self.rotation,
        }
    }

    /// Whether a soldier at `pos` stands inside the Shock Wire hazard cylinder.
    pub fn covers(&self, pos: [f32; 3]) -> bool {
        let flat = (pos[0] - self.position[0]).hypot(pos[2] - self.position[2]);
        flat <= self.config.radius
            && pos[1] >= self.position[1] - 0.75
            && pos[1] <= self.position[1] + self.config.height
    }

    /// Distance from `origin` (melee swing or explosion center) to this wire's destructible volume.
    pub fn hit_distance(&self, origin: [f32; 3]) -> f32 {
        cylinder_surface_distance(origin, self.position, HIT_RADIUS, self.config.height)
    }

    /// Stops the wire's instance graph, then destroys its object: the client keeps an object whose
    /// source graph still runs.
    pub fn removal(&self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut frames = super::stop(build, actor, self.source, ids);
        frames.extend(object_state::remove_skill_object(build, self.object, ids));
        frames
    }

    pub fn damage(&mut self, amount: f32) -> bool {
        self.health = (self.health - amount).max(0.);
        self.health == 0.
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ShockWireState {
    config: Option<(Id, ShockWire)>,
    spools: u32,
    next_deploy_at: u64,
    next_spool_at: Option<u64>,
    next_order: u64,
    pending_deploy: Option<(Id, [f32; 3], u64)>,
    pending_raycast: Vec<(Id, ShockWire, Id, [f32; 3])>,
    pending_objects: Vec<(Id, ShockWire, Id, [f32; 3])>,
    wires: Vec<WireObject>,
}

impl ShockWireState {
    pub fn active_wires(&self) -> &[WireObject] { &self.wires }

    #[cfg(test)]
    pub fn spools(&self) -> u32 { self.spools }

    #[cfg(test)]
    pub fn config(&self) -> Option<(Id, ShockWire)> { self.config }

    pub fn cooldown_remaining_ms(&self, now: u64) -> u64 {
        self.next_deploy_at.saturating_sub(now)
    }

    pub fn is_cooldown_script(&self, script: Id) -> bool {
        self.config.is_some_and(|(_, cfg)| script == cfg.equip_script || script == cfg.deploy_script)
    }

    #[cfg(test)]
    pub fn effective_cooldown_ms(&self, refill: Option<Refill>) -> Option<u64> {
        self.config.map(|(_, cfg)| refill.map_or(cfg.cooldown_ms, |r| r.ability_ms))
    }

    /// Syncs configuration when the player's equipped ability changes; keeps state intact if unchanged.
    pub fn sync_config(&mut self, config: Option<(Id, ShockWire)>) {
        if self.config == config { return; }
        self.config = config;
        self.spools = config.map_or(0, |(_, cfg)| cfg.max_spools);
        self.next_deploy_at = 0;
        self.next_spool_at = None;
        self.pending_deploy = None;
    }

    pub fn replenish(&mut self) {
        if let Some((_, cfg)) = self.config {
            self.spools = cfg.max_spools;
        }
        self.next_deploy_at = 0;
        self.next_spool_at = None;
    }

    pub fn can_deploy(&self, now: u64) -> bool {
        self.spools > 0 && now >= self.next_deploy_at
    }

    fn schedule_regen(&mut self, now: u64, max_spools: u32, cooldown_ms: u64) {
        if self.spools < max_spools && self.next_spool_at.is_none() {
            self.next_spool_at = Some(now + cooldown_ms);
        }
    }

    /// Consumes a spool and arms the per-spool cooldown on a `QuickDeploy` throw or `deploy_script` start.
    pub fn begin_deploy(&mut self, weapon: Id, config: ShockWire, refill: Option<Refill>, position: [f32; 3], now: u64) -> bool {
        self.sync_config(Some((weapon, config)));
        if !self.can_deploy(now) { return false; }
        let cooldown = refill.map_or(config.cooldown_ms, |r| r.ability_ms);
        self.spools -= 1;
        self.next_deploy_at = now + cooldown;
        self.schedule_regen(now, config.max_spools, cooldown);
        self.pending_deploy = Some((weapon, position, now + 2000));
        true
    }

    /// Queues the ground raycast for a `QuickDeploy` throw whose `deploy_script` (`skill_player_skill016_instance`
    /// at `child_instance`) was started directly by the server.
    pub fn queue_throw_deploy(&mut self, weapon: Id, config: ShockWire, position: [f32; 3], child_instance: Id) {
        self.pending_deploy = None;
        self.pending_raycast.push((child_instance, config, weapon, position));
    }

    /// Server-initiated `StartRequest` for `skill_player_skill016_deploy`, which launches `skill_player_skill016_instance`
    /// as its `first_child` (`StartIndependentlyOnServerAndClient`).
    #[allow(clippy::too_many_arguments)]
    pub fn deploy_start_message(build: &Build, actor: Id, deploy_script: Id, equip_script: Id, instance: Id,
        weapon: Id, counter: u8, position: [f32; 3], direction: [f32; 3], normal: [f32; 3], ids: &IdTable) -> Vec<u8>
    {
        let [x, y, z] = position;
        let [dx, dy, dz] = direction;
        let [nx, ny, nz] = normal;
        let text = format!(
            "{{ BodyPartUID = #{null}, HitEntity = #{null}, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, \
            HitSurfaceNormal = {nx} {ny} {nz}, ThrowId = {counter}, TimeLeftMS = 0, \
            TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Quick\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, \
            myFireEventIndex = 0, myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}",
            weapon.to_guid(), null = Id::NULL.to_guid(),
        );
        StartRequest {
            actor,
            scripts: [deploy_script, equip_script, equip_script],
            instance,
            arguments: vec![super::Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: 0,
            reused_instance: false,
        }.message(ids, build)
    }

    /// Accepts `deploy_script` or `instance_script` (`WaitForSource` raycast) skill starts for Shock Wire.
    /// Returns `Ok(Some((cooldown_script, cooldown_ms)))` when an `instance_script` start is queued.
    pub fn on_skill_start(&mut self, weapon: Id, config: ShockWire, refill: Option<Refill>,
        request: &StartRequest, player_pos: [f32; 3], now: u64) -> Result<Option<(Id, u64)>, ()>
    {
        self.sync_config(Some((weapon, config)));
        let head = request.scripts[0];
        let cooldown = refill.map_or(config.cooldown_ms, |r| r.ability_ms);
        if head == config.deploy_script {
            if self.pending_deploy.is_none() && !self.begin_deploy(weapon, config, refill, player_pos, now) {
                return Err(());
            }
            // A client-placed wire (S2 "AimedQuick") carries its spot in the deploy start; the child
            // instance graph then waits at `WaitForSource("Server")` without starting on the server.
            let placed = request.arguments.iter().find(|arg| arg.type_name == "SkillScriptDeployInfoDataType")
                .and_then(|arg| super::ballistic::launch(&arg.text))
                .map(|(origin, _)| origin)
                .filter(|&origin| super::ballistic::distance(origin, player_pos) <= MAX_PLACEMENT_DISTANCE);
            let Some(placed) = placed else { return Ok(None) };
            self.queue_throw_deploy(weapon, config, placed, super::first_child(request.instance));
            return Ok(Some((config.equip_script, cooldown)));
        }
        if head != config.object.script { return Err(()); }
        if self.pending_raycast.iter().any(|(inst, ..)| *inst == request.instance)
            || self.pending_objects.iter().any(|(inst, ..)| *inst == request.instance)
            || self.wires.iter().any(|wire| wire.source == request.instance)
        {
            // Already queued from its deploy start.
            return Ok(None);
        }
        let paired = self.pending_deploy.take().filter(|&(w, _, until)| w == weapon && now < until);
        let raw_pos = parse_vec3_argument(&request.arguments)
            .or(paired.map(|(_, pos, _)| pos))
            .unwrap_or(player_pos);
        if paired.is_none() && !self.begin_deploy(weapon, config, refill, raw_pos, now) {
            return Err(());
        }
        self.pending_raycast.push((request.instance, config, weapon, raw_pos));
        Ok(Some((config.equip_script, cooldown)))
    }

    pub fn has_pending_raycasts(&self) -> bool {
        !self.pending_raycast.is_empty()
    }

    /// Resolves queued `WaitForSource("Server")` ground raycasts (`player_pos + (0,1,0)` down to `player_pos - (0,100,0)`).
    /// Where there is no collision to hit, as in Practice, the wire falls to the navigation's `floor`.
    pub fn resolve_raycasts(&mut self, build: &Build, collision: Option<&Collision>, floor: Option<&Navigation>, ids: &IdTable) -> Vec<u8> {
        /// The navigation's heights are this rough; a position closer to the floor stands on it.
        const STANDING: f32 = 0.3;
        let mut frames = Vec::new();
        for (instance, config, weapon, pos) in std::mem::take(&mut self.pending_raycast) {
            let from = [pos[0], pos[1] + 1., pos[2]];
            let to = [pos[0], pos[1] - 100., pos[2]];
            // Some floors block sight but let shots through; the wire still lands on them.
            let ground = collision.and_then(|map| map.contact(from, to, crate::game::collision::Query::Sight)).map(|(hit, _)| hit)
                .or_else(|| floor?.floor_below(pos).filter(|at| pos[1] - at[1] > STANDING))
                .unwrap_or(pos);
            self.pending_objects.push((instance, config, weapon, ground));
            frames.extend(events::wait_for_source_vec3(build, LOCAL_PLAYER, instance, config.wait_node, ground, ids));
        }
        frames
    }

    /// Confirms the client's `RequestSpawnSkillObject` (`node 47252`, `typeId 1559365224`) and enforces `max_active`.
    pub fn on_object(&mut self, build: &Build, request: &ObjectRequest, ids: &mut IdTable, refill: Option<Refill>, now: u64)
        -> anyhow::Result<Option<(Vec<u8>, Vec<Shown>)>>
    {
        let Some(index) = self.pending_objects.iter().position(|&(inst, cfg, _, _)|
            inst == request.source && cfg.object.spawn_node == request.node && cfg.object.type_id == request.type_id)
        else {
            return Ok(None);
        };
        anyhow::ensure!(!request.bound, "Shock Wire object must be unbound");
        anyhow::ensure!(ids.index(request.object).is_none(), "Shock Wire object ID already exists");
        let (source, config, weapon, _) = self.pending_objects.remove(index);
        self.next_order += 1;
        let wire = WireObject {
            object: request.object,
            source,
            position: request.position,
            rotation: request.rotation,
            health: f32::from(config.object.health),
            order: self.next_order,
            config,
            weapon,
        };
        let mut frames = events::announce(build, ids, &[wire.object, wire.source]);
        frames.extend(wire.world(LOCAL_PLAYER).message(build, ids));
        let mut shown = vec![Shown::ShockWire { wire, owner: LOCAL_PLAYER }];
        self.wires.push(wire);
        let cooldown = refill.map_or(config.cooldown_ms, |r| r.ability_ms);
        while self.wires.len() > config.max_active {
            let evicted = self.wires.remove(0);
            frames.extend(evicted.removal(build, LOCAL_PLAYER, ids));
            shown.push(Shown::ShockWireRemoved { object: evicted.object });
            self.schedule_regen(now, config.max_spools, cooldown);
        }
        Ok(Some((frames, shown)))
    }

    /// Bots have no client graph runtime to send `ObjectRequest` after a ground raycast; spawn pending wires directly.
    pub fn spawn_bot_objects(&mut self, build: &Build, ids: &mut IdTable, alloc: &mut impl FnMut() -> Id,
        refill: Option<Refill>, now: u64) -> Vec<Shown>
    {
        let mut shown = Vec::new();
        for (source, config, weapon, position) in std::mem::take(&mut self.pending_objects) {
            self.next_order += 1;
            let wire = WireObject {
                object: alloc(),
                source,
                position,
                rotation: [0., 0., 1.],
                health: f32::from(config.object.health),
                order: self.next_order,
                config,
                weapon,
            };
            events::announce(build, ids, &[wire.object, wire.source]);
            shown.push(Shown::ShockWire { wire, owner: LOCAL_PLAYER });
            self.wires.push(wire);
            let cooldown = refill.map_or(config.cooldown_ms, |r| r.ability_ms);
            while self.wires.len() > config.max_active {
                let evicted = self.wires.remove(0);
                shown.push(Shown::ShockWireRemoved { object: evicted.object });
                self.schedule_regen(now, config.max_spools, cooldown);
            }
        }
        shown
    }

    /// Advances spool regeneration; returns `true` when a spool regenerated.
    pub fn tick(&mut self, now: u64, refill: Option<Refill>) -> bool {
        if self.pending_deploy.is_some_and(|(_, _, until)| now >= until) {
            self.pending_deploy = None;
        }
        let Some(( _, cfg)) = self.config else { return false; };
        let Some(at) = self.next_spool_at else { return false; };
        if now < at { return false; }
        self.spools = (self.spools + 1).min(cfg.max_spools);
        let cooldown = refill.map_or(cfg.cooldown_ms, |r| r.ability_ms);
        self.next_spool_at = (self.spools < cfg.max_spools).then_some(now + cooldown);
        true
    }

    /// Damages a specific active wire; destroys and triggers spool regen if health reaches zero.
    pub fn damage_wire(&mut self, build: &Build, object: Id, amount: f32, ids: &IdTable, refill: Option<Refill>, now: u64)
        -> (bool, Vec<u8>, Vec<Shown>)
    {
        let Some(index) = self.wires.iter().position(|w| w.object == object) else {
            return (false, Vec::new(), Vec::new());
        };
        if !self.wires[index].damage(amount) {
            return (false, Vec::new(), Vec::new());
        }
        let destroyed = self.wires.remove(index);
        let frames = destroyed.removal(build, LOCAL_PLAYER, ids);
        let shown = vec![Shown::ShockWireRemoved { object: destroyed.object }];
        let cooldown = refill.map_or(destroyed.config.cooldown_ms, |r| r.ability_ms);
        self.schedule_regen(now, destroyed.config.max_spools, cooldown);
        (true, frames, shown)
    }

    /// Removes a hijacked wire from its former owner; returns the wire along with removal frames/shown.
    pub fn take_wire(&mut self, build: &Build, object: Id, ids: &IdTable, refill: Option<Refill>, now: u64)
        -> Option<(WireObject, Vec<u8>, Vec<Shown>)>
    {
        let index = self.wires.iter().position(|w| w.object == object)?;
        let wire = self.wires.remove(index);
        let frames = wire.removal(build, LOCAL_PLAYER, ids);
        let shown = vec![Shown::ShockWireRemoved { object: wire.object }];
        let cooldown = refill.map_or(wire.config.cooldown_ms, |r| r.ability_ms);
        self.schedule_regen(now, wire.config.max_spools, cooldown);
        Some((wire, frames, shown))
    }

    /// Adds a hijacked wire under the new owner, enforcing `max_active` (evicts oldest if > max).
    pub fn insert_hijacked(&mut self, build: &Build, mut wire: WireObject, new_object: Id, new_source: Id, ids: &mut IdTable)
        -> (Vec<u8>, Vec<Shown>)
    {
        self.next_order += 1;
        wire.object = new_object;
        wire.source = new_source;
        wire.order = self.next_order;
        let mut frames = events::announce(build, ids, &[wire.object, wire.source]);
        frames.extend(wire.world(LOCAL_PLAYER).message(build, ids));
        let mut shown = vec![Shown::ShockWire { wire, owner: LOCAL_PLAYER }];
        self.wires.push(wire);
        while self.wires.len() > wire.config.max_active {
            let evicted = self.wires.remove(0);
            frames.extend(evicted.removal(build, LOCAL_PLAYER, ids));
            shown.push(Shown::ShockWireRemoved { object: evicted.object });
        }
        (frames, shown)
    }

    pub fn clear(&mut self, build: &Build, ids: &IdTable) -> (Vec<u8>, Vec<Shown>) {
        let mut frames = Vec::new();
        let mut shown = Vec::new();
        for wire in self.wires.drain(..) {
            frames.extend(wire.removal(build, LOCAL_PLAYER, ids));
            shown.push(Shown::ShockWireRemoved { object: wire.object });
        }
        self.pending_deploy = None;
        self.pending_raycast.clear();
        self.pending_objects.clear();
        self.next_deploy_at = 0;
        self.next_spool_at = None;
        if let Some((_, cfg)) = self.config {
            self.spools = cfg.max_spools;
        }
        (frames, shown)
    }
}

fn parse_vec3_argument(arguments: &[super::Argument]) -> Option<[f32; 3]> {
    for arg in arguments.iter().filter(|arg| arg.type_name == "float3") {
        let mut parts = arg.text.split_whitespace().map(str::parse::<f32>);
        if let (Some(Ok(x)), Some(Ok(y)), Some(Ok(z)), None) = (parts.next(), parts.next(), parts.next(), parts.next())
            && x.is_finite() && y.is_finite() && z.is_finite()
        {
            return Some([x, y, z]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use crate::content::{self, Mechanic};
    use crate::game::collision::{Blocks, Collision};
    use crate::wire::FrameReader;

    fn shock_wire_config() -> (Id, ShockWire) {
        let item = Id::from_guid("93D30865621F74B10002FA441E95E62A").unwrap();
        let Some(Mechanic::ShockWire(wire)) = content::get().ability(item).unwrap().mechanic else {
            panic!("missing shock wire");
        };
        (item, wire)
    }

    fn spawn_wire(state: &mut ShockWireState, build: &Build, weapon: Id, cfg: ShockWire, ids: &mut IdTable,
        collision: Option<&Collision>, pos: [f32; 3], seq: u64, now: u64) -> Id
    {
        let instance = Id { low: 0x100 + seq, high: 0x1_0000_0000 };
        let object = Id { low: 0x200 + seq, high: 0x1_0000_0000 };
        ids.add(&[instance]);
        let start = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [cfg.object.script, cfg.equip_script, cfg.equip_script],
            instance,
            arguments: vec![super::super::Argument { type_name: "float3".into(), text: format!("{} {} {}", pos[0], pos[1], pos[2]) }],
            flags: 0,
            reused_instance: false,
        };
        assert!(state.on_skill_start(weapon, cfg, None, &start, pos, now).is_ok());
        assert!(!state.resolve_raycasts(build, collision, None, ids).is_empty());
        let obj_req = ObjectRequest {
            source: instance,
            node: cfg.object.spawn_node,
            object,
            type_id: cfg.object.type_id,
            bound: false,
            position: pos,
            rotation: [0., 0., 1.],
        };
        state.on_object(build, &obj_req, ids, None, now).unwrap().unwrap();
        object
    }

    #[test]
    fn spools_cooldown_raycast_and_fourth_wire_evicts_oldest() {
        let (weapon, cfg) = shock_wire_config();
        let build = season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut state = ShockWireState::default();
        state.sync_config(Some((weapon, cfg)));
        assert_eq!(state.config(), Some((weapon, cfg)));
        assert_eq!(state.effective_cooldown_ms(None), Some(cfg.cooldown_ms));
        assert_eq!(state.spools(), 3);

        // Floor at y = 2.0
        let floor = Collision::new([
            ([[-20., 2., -20.], [20., 2., -20.], [20., 2., 20.]], Blocks { sight: true, shots: true }),
            ([[-20., 2., -20.], [20., 2., 20.], [-20., 2., 20.]], Blocks { sight: true, shots: true }),
        ]);

        // Place first wire at t = 1000 -> raycast snaps to y = 2.0
        let o1 = spawn_wire(&mut state, build, weapon, cfg, &mut ids, Some(&floor), [1., 3., 1.], 1, 1000);
        assert_eq!(state.spools(), 2);
        // Cooldown blocks immediate second placement before 3000ms elapses
        assert!(!state.can_deploy(3999));

        // After 3s spool regenerated and cooldown clears
        assert!(state.tick(4000, None));
        assert_eq!(state.spools(), 3);
        let o2 = spawn_wire(&mut state, build, weapon, cfg, &mut ids, Some(&floor), [5., 3., 1.], 2, 4000);
        assert!(state.tick(7000, None));
        let o3 = spawn_wire(&mut state, build, weapon, cfg, &mut ids, Some(&floor), [9., 3., 1.], 3, 7000);
        assert_eq!(state.active_wires().len(), 3);

        // 4th wire evicts o1 (oldest)
        assert!(state.tick(10000, None));
        let o4 = spawn_wire(&mut state, build, weapon, cfg, &mut ids, Some(&floor), [13., 3., 1.], 4, 10000);
        let active: Vec<_> = state.active_wires().iter().map(|w| w.object).collect();
        assert_eq!(active, [o2, o3, o4]);
        assert!(!active.contains(&o1));

        // Raycast message encoded wait_for_source with y = 2.0
        let instance = Id { low: 0x999, high: 0x1_0000_0000 };
        ids.add(&[instance]);
        let start = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [cfg.object.script, cfg.equip_script, cfg.equip_script],
            instance,
            arguments: vec![super::super::Argument { type_name: "float3".into(), text: "0 4 0".into() }],
            flags: 0,
            reused_instance: false,
        };
        assert!(state.on_skill_start(weapon, cfg, None, &start, [0., 4., 0.], 15000).is_ok());
        let raycast_msg = state.resolve_raycasts(build, Some(&floor), None, &ids);
        let mut reader = FrameReader::default();
        reader.push(&raycast_msg);
        let parsed = crate::wire::Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!(parsed.opcode, build.events.graph_outputs.unwrap());
        let text = String::from_utf8_lossy(&parsed.body);
        assert!(text.contains("float3") && text.contains("0 2 0"), "raycast body: {text}");

        // Practice has no collision: a wire thrown during a jump falls to the navigation's floor, and one thrown
        // from the floor stays where the client put it.
        let floor = Navigation::new(vec![[-5., 0., -5.], [5., 0., -5.], [5., 0., 5.], [-5., 0., 5.]], vec![[0, 1, 2], [0, 2, 3]], Vec::new()).unwrap();
        for (height, landed) in [(1.05, 0.), (0.03, 0.03)] {
            state.pending_objects.clear();
            state.queue_throw_deploy(weapon, cfg, [1., height, 1.], instance);
            state.resolve_raycasts(build, None, Some(&floor), &ids);
            assert_eq!(state.pending_objects[0].3, [1., landed, 1.]);
        }
    }

    #[test]
    fn destruction_regenerates_spool_and_hijack_enforces_max_three() {
        let (weapon, cfg) = shock_wire_config();
        let build = season3();
        let mut ids_a = IdTable::default(); ids_a.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut ids_b = IdTable::default(); ids_b.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut a = ShockWireState::default();
        let mut b = ShockWireState::default();
        a.sync_config(Some((weapon, cfg)));
        b.sync_config(Some((weapon, cfg)));

        let oa1 = spawn_wire(&mut a, build, weapon, cfg, &mut ids_a, None, [0., 0., 0.], 1, 1000);
        let ob1 = spawn_wire(&mut b, build, weapon, cfg, &mut ids_b, None, [10., 0., 0.], 1, 1000);
        assert!(b.tick(4000, None));
        let ob2 = spawn_wire(&mut b, build, weapon, cfg, &mut ids_b, None, [14., 0., 0.], 2, 4000);
        assert!(b.tick(7000, None));
        let ob3 = spawn_wire(&mut b, build, weapon, cfg, &mut ids_b, None, [18., 0., 0.], 3, 7000);
        assert_eq!(b.active_wires().len(), 3);

        // Hijack transfers oa1 from a to b -> b evicts oldest (ob1) leaving [ob2, ob3, new_hijacked]
        let (taken, _, _) = a.take_wire(build, oa1, &ids_a, None, 8000).unwrap();
        assert!(a.active_wires().is_empty());
        let new_obj = Id { low: 0x555, high: 0x1_0000_0000 };
        let new_src = Id { low: 0x556, high: 0x1_0000_0000 };
        let (frames, shown) = b.insert_hijacked(build, taken, new_obj, new_src, &mut ids_b);
        assert!(!frames.is_empty());
        assert_eq!(shown.len(), 2); // ShockWire + ShockWireRemoved(ob1)
        let b_ids: Vec<_> = b.active_wires().iter().map(|w| w.object).collect();
        assert_eq!(b_ids, [ob2, ob3, new_obj]);
        assert!(!b_ids.contains(&ob1));

        // Destroying new_obj via melee (70 >= 1) clears it and schedules regen on b
        assert!(b.tick(10000, None));
        assert_eq!(b.spools(), 3);
        b.spools = 0;
        let (destroyed, _, _) = b.damage_wire(build, new_obj, 70., &ids_b, None, 10500);
        assert!(destroyed);
        assert!(!b.tick(13499, None));
        assert!(b.tick(13500, None));
        assert_eq!(b.spools(), 1);
    }
}
