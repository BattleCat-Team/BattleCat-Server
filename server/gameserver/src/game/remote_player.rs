//! Another player's agent in a client's world (S3 event 32). It shares the NPC creation base;
//! role 1 makes the client build a soldier, which spawns through ExitAfterlife.

use std::collections::HashMap;

use anyhow::Context;

use crate::build::{Build, Codec};
use crate::content::{self, Spawn};
use crate::wire::{Id, IdTable, Writer};

use super::actions::{FactionUpdate, ThrowRequest};
use super::agent_state::AgentState;
use super::events::{self, ExitAfterlife};
use super::input::{Played, Playback};
use super::inventory::Inventory;
use super::npc;
use super::object_state::{self, WorldSkillObject};
use super::player::Appearance;
use super::skills::{Deployment, EquippedSkill, Field, Grenade, ObjectRequest, StartRequest, UserStatus};
use super::world::LOCAL_PLAYER;

/// What other players see of a player beyond the relayed input, in that player's own IDs.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// Changed visual state, including the weapon fields needed to start a reload.
    State(AgentState),
    /// An accepted throw. The throw confirmation flies a remote agent's projectile.
    Thrown { request: ThrowRequest, clock: u64 },
    /// A grenade starts its explosion graph; `server_clock` is the owner's.
    Grenade { grenade: Grenade, instance: Id, server_clock: u64 },
    GrenadeObject(WorldSkillObject),
    /// The server's part of a mine graph.
    Mine { grenade: Grenade, instance: Id, event: super::skills::MineEvent },
    C4Poll { instance: Id, node: i32 },
    C4Detonated { instance: Id, variable: i32, node: i32 },
    GrenadeRemoved { instance: Id },
    GrenadeCancelled { instance: Id },
    /// A deployed ability entered a new phase.
    Deployment(Deployment),
    DeploymentRemoved(Deployment),
    DeploymentHealth(Deployment),
    /// A rival took the device over: its team changed.
    DeploymentTeam(Deployment),
    /// The device's animation commands are due.
    DeploymentAnimated(Deployment),
    /// A moving device follows a new plan; the plan names the owner's entity.
    DeploymentMoved(Deployment, super::npc::MotionPlan),
    /// Legion's detonation graph, started at the device's position with this script.
    LegionDetonated(Deployment, Id),
    /// Legion locked on to a target: the warning metadata.
    LegionDetected(Deployment),
    /// A flying turret has ended its flight.
    DeploymentHovers(Deployment),
    /// The drone's flame graph starts a fire patch at this point.
    DeploymentFire(Deployment, [f32; 3]),
    DeploymentAim(Deployment, Option<npc::WeaponAim>),
    /// A standing turret's fire trigger (agent state bit 2).
    DeploymentFiring(Deployment, bool),
    /// The v1 Spiderbot jumps on this soldier's face.
    DeploymentJump(Deployment, Id),
    /// The leap's hitbox exists: other clients' jump graphs wait for it before they show the leap.
    DeploymentJumpObject(Deployment),
    /// A deployed ultimate; late observers stop it at the owner's deadline too.
    Field(Field),
    /// An active Flash Shield ultimate held by the owner at `position`.
    FlashShield(super::skills::FlashShield, [f32; 3]),
    FieldStopped { instance: Id },
    /// The field's object (Drone Swarm's spike) took hostile fire and has this much health left.
    FieldObjectHealth { instance: Id, health: f32 },
    FieldReady { instance: Id, node: i32 },
    /// The equipped ultimate's graph `instance` gets the server's answer for its wait `node`.
    SkillWait { instance: Id, node: i32 },
    /// The field graph's `WaitForSource` node gets this integer (Shock Punch's holster animation).
    FieldAnswer { instance: Id, node: i32, value: i32 },
    FieldObject(WorldSkillObject),
    GrenadeReady { instance: Id, node: i32, position: [f32; 3] },
    /// A status on the player. Its graph follows the rule by a tick, in each client.
    /// The server created a sonar pulse in a graph.
    Pulse { instance: Id, kind: content::Pulse, pulse: i32 },
    /// A sweep that reveals hostile players in range; the instance picks them.
    Detected { group: Id, detection: content::Detection, duration_ms: u64, pulse: i32 },
    Status(UserStatus),
    StatusGraph { rule: Id },
    StatusRefreshed { rule: Id, remaining_ms: u64 },
    StatusEnded { rule: Id },
    /// A status changed the maximum health, which a client otherwise caps the shown health at.
    HealthBonus { bonus: content::HealthBonus, health: i32 },
    /// An accepted ultimate graph and its child graph.
    SkillStarted { request: StartRequest, skill: EquippedSkill },
    /// The ultimate's object, such as the Aegis dome, joined persistent state.
    SkillObject(EquippedSkill),
    SkillStopped(EquippedSkill),
    SkillObjectRemoved(EquippedSkill),
    /// Hostile fire damaged the ultimate's object.
    SkillObjectHealth { instance: Id, health: f32 },
    ShockWire { wire: super::skills::shock_wire::WireObject, owner: Id },
    ShockWireRemoved { object: Id },
}

impl Shown {
    /// The same use with the owner's client IDs named as one receiver knows them; None when one
    /// has no counterpart there. Objects the server created for the owner get the receiver's own
    /// IDs when they are rendered.
    pub fn translated(&self, translate: impl Fn(Id) -> Option<Id>) -> Option<Shown> {
        Some(match self {
            Shown::Thrown { request, clock } => Shown::Thrown {
                request: ThrowRequest { item: translate(request.item)?, echo: request.echo.translated(translate)?, ..request.clone() }, clock: *clock },
            Shown::DeploymentJump(deployment, target) => Shown::DeploymentJump(*deployment, translate(*target)?),
            Shown::DeploymentAim(deployment, aim) => Shown::DeploymentAim(*deployment, match aim {
                Some(aim) => Some(npc::WeaponAim { target: translate(aim.target)?, ..*aim }),
                None => None,
            }),
            Shown::State(state) => Shown::State(state.translated(translate)?),
            other => other.clone(),
        })
    }
}

/// Another member's soldier in one client.
pub struct Remote {
    pub entity: Id,
    /// Its items as granted in this client.
    pub inventory: Inventory,
    /// The appearance this client was last sent.
    pub appearance: Appearance,
    pub incarnation: u64,
    /// Whether this client saw the owner's first spawn complete.
    pub deployed: bool,
    /// The player level this client was last sent.
    pub level: i32,
    /// When this client was last sent the player's party record, on its server clock.
    pub party_record_at: Option<u64>,
    /// Its deployed abilities by the owner's graph instance, under this client's IDs.
    deployments: HashMap<Id, Deployment>,
    /// The remote script (El Remedio's mist and ring) the server started on a device here, by the owner's graph instance.
    device_scripts: HashMap<Id, Id>,
    /// Its ultimates by graph instance, under this client's child graph, and whether they stopped.
    skills: HashMap<Id, (EquippedSkill, bool)>,
    /// Its deployed fields by graph instance, under this client's IDs, and whether they hold a shield.
    fields: HashMap<Id, (Id, bool, Option<WorldSkillObject>)>,
    grenades: HashMap<Id, GroundGrenade>,
    /// Its flashbangs' impact graphs by the owner's, under this client's IDs, until they detonate.
    flashes: HashMap<Id, Id>,
    /// Its pulsing graphs by the owner's graph instance, under this client's IDs.
    pulses: HashMap<Id, Id>,
    /// Its statuses by the owner's rule instance, under this client's IDs.
    statuses: HashMap<Id, UserStatus>,
    /// Active Shock Wire objects by owner's object ID.
    shock_wires: HashMap<Id, RemoteShockWire>,
    /// How far this client played the owner's relayed input.
    pub playback: Playback,
    /// Uses this client receives with the next tick, in order.
    pending: Vec<Shown>,
}

struct RemoteShockWire {
    deploy: Id,
    object: WorldSkillObject,
    ready: bool,
}

impl RemoteShockWire {
    /// Stops the wire's instance graph (the object's source) and its deploy graph, then destroys the
    /// object: the client keeps an object whose source graph still runs.
    fn removal(&self, build: &Build, entity: Id, ids: &IdTable) -> Vec<u8> {
        let mut frames = super::skills::stop(build, entity, self.object.source, ids);
        frames.extend(super::skills::stop(build, entity, self.deploy, ids));
        frames.extend(object_state::remove_skill_object(build, self.object.object, ids));
        frames
    }
}

struct GroundGrenade {
    instance: Id,
    kind: crate::content::PredictedObject,
    object: Option<WorldSkillObject>,
    /// A mine or charge removed without going off has its graph stopped; one that goes off finishes by itself.
    stop_on_removal: bool,
}

impl Remote {
    pub fn deployment_entity(&self, instance: Id) -> Option<Id> {
        self.deployments.get(&instance).map(|view| view.entity)
    }

    pub fn deployment_instance(&self, instance: Id) -> Option<Id> {
        self.deployments.get(&instance).map(|view| view.instance)
    }

    /// The object of the owner's field graph `instance` (Drone Swarm's spike) as this client knows it.
    pub fn field_object_entity(&self, instance: Id) -> Option<Id> {
        self.fields.get(&instance).and_then(|(_, _, object)| object.map(|object| object.object))
    }

    /// The object of the owner's ultimate graph `instance` (the Aegis dome) as this client knows it.
    pub fn skill_object_entity(&self, instance: Id) -> Option<Id> {
        self.skills.get(&instance).and_then(|(view, _)| view.object())
    }

    pub fn shock_wire_entity(&self, owner_object: Id) -> Option<Id> {
        self.shock_wires.get(&owner_object).map(|view| view.object.object)
    }
    pub fn requested_object(&self, build: &Build, request: &ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        if let Some(frames) = self.deployments.values().find_map(|view| view.jump_object(build, request, self.entity, ids)) {
            return Ok(Some(frames));
        }
        if let Some(grenade) = self.grenades.values().find(|grenade| grenade.instance == request.source) {
            anyhow::ensure!(!request.bound && request.node == grenade.kind.spawn_node
                && request.type_id == grenade.kind.type_id, "skill object does not match the remote grenade");
            return Ok(grenade.object.map(|object| object.message(build, ids)));
        }
        if let Some(wire) = self.shock_wires.values().find(|wire| wire.object.source == request.source) {
            anyhow::ensure!(!request.bound && request.node == wire.object.kind.spawn_node
                && request.type_id == wire.object.kind.type_id, "skill object does not match the remote Shock Wire");
            return Ok(Some(wire.object.message(build, ids)));
        }
        let skill = self.skills.values().find(|(skill, stopped)| !stopped && skill.child() == request.source)
            .context("no active remote graph for the skill object")?;
        skill.0.requested_object(request, self.entity, ids, build)
    }
    /// A soldier whose creation seeded its input playback with `sequence`.
    pub fn new(entity: Id, inventory: Inventory, appearance: Appearance, sequence: i32) -> Self {
        Self { entity, inventory, appearance, incarnation: 0, deployed: false, level: 0, party_record_at: None, deployments: HashMap::new(), device_scripts: HashMap::new(), skills: HashMap::new(), fields: HashMap::new(), grenades: HashMap::new(), flashes: HashMap::new(), pulses: HashMap::new(), statuses: HashMap::new(), shock_wires: HashMap::new(), playback: Playback::after(sequence),
            pending: Vec::new() }
    }

    /// Grants the soldier its loadout again, replacing its items.
    pub fn redress(&mut self, build: &Build, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        self.inventory.grant(build, self.entity, &self.appearance.loadout, ids)
    }

    pub fn sync_team(&self, build: &Build, team: Option<super::team::Team>, ids: &IdTable) -> Vec<u8> {
        let mut frames = super::team::message(build, self.entity, team, ids);
        for deployment in self.deployments.values().filter_map(|deployment| deployment.created()) {
            frames.extend(super::team::message(build, deployment.entity, deployment.team(team), ids));
        }
        frames
    }

    /// Deploy-first ultimates run their deploy graph as the main script, but the observers' voice-over triggers
    /// (`isac_triggers_remote`, `TM_UltraUse*` / `EN_UltraUse*`) name the equip script, as they do for abilities.
    /// A bare start of that trivial graph (Init to Finish) gives them the skill they listen for.
    fn ultimate_cue(&mut self, build: &Build, equip: Id, ids: &mut IdTable) -> Vec<u8> {
        let instance = self.inventory.instance();
        let mut frames = events::announce(build, ids, &[equip, instance]);
        frames.extend(super::skills::start(build, self.entity, equip, instance, ids));
        frames
    }

    /// This client's graph of the owner's detonated flashbang `instance`.
    pub fn take_flash(&mut self, instance: Id) -> Option<Id> { self.flashes.remove(&instance) }

    /// What this client receives of the owner's use, translated for it. `clock` is this client's
    /// snapshot clock.
    pub fn render(&mut self, build: &Build, shown: &Shown, ids: &mut IdTable, handles: &mut npc::Handles, clock: i64)
        -> anyhow::Result<Vec<u8>> {
        Ok(match shown {
            Shown::State(state) => state.snapshot(build, self.entity, ids),
            Shown::Thrown { request, clock } => {
                let mut frames = events::announce(build, ids, &request.echo.ids());
                frames.extend(request.confirmation(ids, build, *clock));
                if self.inventory.ability().is_some_and(|(item, item_type)| item == request.item
                    && content::get().ability(item_type).is_some_and(|ability| matches!(ability.mechanic, Some(content::Mechanic::ThrownScript(_))))) {
                    // Weapon actions ignore idle mode 10; leaving the draw requested replays it.
                    frames.extend(self.inventory.put_away_ability(build, self.entity, ids));
                }
                frames
            }
            Shown::Grenade { grenade, instance, server_clock } => {
                let local = self.inventory.instance();
                let mut frames = events::announce(build, ids, &[grenade.script, grenade.equip, local]);
                frames.extend(grenade.message(self.entity, local, *server_clock, ids, build));
                if let Some(kind) = grenade.object_kind {
                    self.grenades.insert(*instance, GroundGrenade { instance: local, kind, object: None,
                        stop_on_removal: matches!(grenade.effect, content::GrenadeEffect::C4(_) | content::GrenadeEffect::Mine(_)) });
                }
                if matches!(grenade.effect, content::GrenadeEffect::Flash(_)) { self.flashes.insert(*instance, local); }
                if grenade.pulse.is_some() || grenade.area_damage().is_some() { self.pulses.insert(*instance, local); }
                frames
            }
            Shown::GrenadeReady { instance, node, position } => self.pulses.get(instance)
                .map_or_else(Vec::new, |&local| events::wait_for_source_vec3(build, self.entity, local, *node, *position, ids)),
            Shown::Pulse { instance, kind, pulse } => self.pulses.get(instance)
                .map_or_else(Vec::new, |&local| super::skills::pulse_created(build, self.entity, local, kind.node, *pulse, ids)),
            Shown::GrenadeObject(object) => {
                let Some(grenade) = self.grenades.get_mut(&object.source) else { return Ok(Vec::new()); };
                let object = WorldSkillObject { source: grenade.instance, owner: self.entity,
                    object: grenade.object.map_or_else(|| self.inventory.instance(), |current| current.object), ..*object };
                let mut frames = events::announce(build, ids, &[object.object]);
                frames.extend(object.message(build, ids));
                grenade.object = Some(object);
                frames
            }
            Shown::Mine { grenade, instance, event } => {
                let Some(view) = self.grenades.get_mut(instance) else { return Ok(Vec::new()); };
                if *event == super::skills::MineEvent::Triggered { view.stop_on_removal = false; }
                grenade.mine_message(*event, self.entity, view.instance, ids, build)
            }
            Shown::C4Poll { instance, node } => self.grenades.get(instance)
                .map_or_else(Vec::new, |view| events::wait_for_source(build, self.entity, view.instance, *node, ids)),
            Shown::C4Detonated { instance, variable, node } => {
                let Some(view) = self.grenades.get_mut(instance) else { return Ok(Vec::new()); };
                // The detonating graph finishes itself; a stop cancels its queued VFX.
                view.stop_on_removal = false;
                let mut frames = super::skills::sync_bool(build, self.entity, view.instance, *variable, true, ids);
                frames.extend(events::wait_for_source(build, self.entity, view.instance, *node, ids));
                frames
            }
            Shown::SkillWait { instance, node } => self.skills.get(instance)
                .map_or_else(Vec::new, |(view, _)| events::wait_for_source(build, self.entity, view.instance, *node, ids)),
            Shown::Detected { group, pulse, .. } => self.skills.get(group)
                .map_or_else(Vec::new, |(view, _)| view.pulse_created(self.entity, *pulse, ids, build)),
            Shown::GrenadeRemoved { instance } => self.remove_grenade(build, *instance, false, ids),
            Shown::GrenadeCancelled { instance } => self.remove_grenade(build, *instance, true, ids),
            Shown::Deployment(deployment) => self.show_deployment(build, deployment, ids, handles, clock)?,
            Shown::DeploymentRemoved(deployment) => self.remove_deployment(build, deployment, ids),
            Shown::DeploymentHealth(deployment) => {
                self.update_pending(deployment);
                self.updated(deployment).map_or_else(Vec::new, |view| view.health(build, clock, ids))
            }
            Shown::DeploymentTeam(deployment) => {
                self.update_pending(deployment);
                self.updated(deployment).map_or_else(Vec::new, |view|
                    super::team::message(build, view.entity, deployment.taken_by().and_then(|(_, team)| team), ids))
            }
            Shown::DeploymentAnimated(deployment) => self.deployments.get(&deployment.instance)
                .map_or_else(Vec::new, |view| view.animations(build, ids)),
            Shown::DeploymentAim(deployment, point) => self.deployments.get(&deployment.instance)
                .map_or_else(Vec::new, |view| super::npc::turret_aim(build, ids, view.entity, self.entity, *point)),
            Shown::DeploymentFiring(deployment, firing) => self.deployments.get(&deployment.instance)
                .map_or_else(Vec::new, |view| super::npc::turret_firing(build, ids, view.entity, *firing)),
            Shown::DeploymentJump(deployment, target) => self.updated(deployment).map_or_else(Vec::new, |view| view.face_jump(build, *target, ids)),
            Shown::DeploymentJumpObject(deployment) => self.deployments.get(&deployment.instance).map_or_else(Vec::new, |view|
                deployment.with_ids(view.instance, view.entity).remote_jump_object(build, self.inventory.instance(), self.entity, ids)),
            Shown::DeploymentFire(deployment, at) => self.updated(deployment).map_or_else(Vec::new, |view| {
                let patch_script = view.incinerator().expect("a drone").patch_script;
                let mut frames = events::announce(build, ids, &[&[patch_script][..], &view.patch_instances()].concat());
                frames.extend(view.fire_patch(build, *at, ids));
                frames
            }),
            Shown::DeploymentMoved(deployment, plan) => self.updated(deployment).map_or_else(Vec::new, |view|
                super::npc::MotionPlan { entity: view.entity, ..plan.clone() }.encode(build, ids, super::npc::MotionPlan::MIN_ELAPSED_MS)),
            Shown::DeploymentHovers(deployment) => self.updated(deployment).map_or_else(Vec::new, |view| view.turret_metadata(build, ids)),
            Shown::LegionDetected(deployment) => {
                self.update_pending(deployment);
                if self.deployments.get(&deployment.instance).is_some_and(Deployment::linked) {
                    self.updated(deployment).map_or_else(Vec::new, |view| view.legion_detected_state(build, deployment.prey().is_some(), ids))
                } else {
                    Vec::new()
                }
            }
            Shown::LegionDetonated(deployment, script) => self.deployments.get(&deployment.instance).map_or_else(Vec::new, |view| {
                let instance = self.inventory.instance();
                let mut frames = events::announce(build, ids, &[*script, instance]);
                frames.extend(super::skills::start_at(build, view.entity, *script, instance, deployment.position(), ids));
                frames
            }),
            Shown::Field(field) => self.show_field(build, field, ids),
            Shown::FieldAnswer { instance, node, value } => self.fields.get(instance).map_or_else(Vec::new,
                |&(local, _, _)| events::wait_for_source_int(build, self.entity, local, *node, *value, ids)),
            Shown::FieldReady { instance, node } => self.fields.get(instance).map_or_else(Vec::new,
                |&(local, _, _)| events::wait_for_source(build, self.entity, local, *node, ids)),
            Shown::FieldObject(object) => {
                let Some((source, _, current)) = self.fields.get_mut(&object.source) else { return Ok(Vec::new()); };
                let object = WorldSkillObject { source: *source, owner: self.entity,
                    object: current.map_or_else(|| self.inventory.instance(), |object| object.object), ..*object };
                let mut frames = events::announce(build, ids, &[object.object]);
                frames.extend(object.message(build, ids));
                *current = Some(object);
                frames
            }
            Shown::FlashShield(shield, position) => self.show_flash_shield(build, shield, *position, ids),
            Shown::FieldObjectHealth { instance, health } => self.fields.get(instance).and_then(|(_, _, object)| *object)
                .map_or_else(Vec::new, |object| object_state::skill_object_health(build, object.object, *health, ids)),
            Shown::FieldStopped { instance } => self.fields.remove(instance).map_or_else(Vec::new, |(local, shield, object)| {
                let mut frames = super::skills::stop(build, self.entity, local, ids);
                if let Some(object) = object { frames.extend(object_state::remove_skill_object(build, object.object, ids)); }
                if shield {
                    frames.extend(super::skills::shield_lowered(build, self.entity, ids));
                    frames.extend(self.inventory.holster_sidearm(build, self.entity, ids));
                    frames.extend(events::appearance_snapshot(build, self.entity, ids));
                }
                frames
            }),
            Shown::Status(status) => {
                if self.statuses.contains_key(&status.rule) { return Ok(Vec::new()); }
                let view = UserStatus { rule: self.inventory.instance(), graph: None, ..*status };
                self.statuses.insert(status.rule, view);
                if status.kind.status_script.is_some() { self.pending.push(Shown::StatusGraph { rule: status.rule }); }
                view.activate(build, self.entity, ids)
            }
            Shown::StatusGraph { rule } => {
                let graph = self.inventory.instance();
                let Some(view) = self.statuses.get_mut(rule) else { return Ok(Vec::new()) };
                view.start_graph(build, self.entity, graph, ids)
            }
            Shown::StatusRefreshed { rule, remaining_ms } => self.statuses.get(rule).map_or_else(Vec::new, |view|
                events::talent_rule(build, self.entity, view.rule, view.kind.status_action,
                    events::TalentRuleState::Refresh { remaining_ms: *remaining_ms }, ids)),
            Shown::HealthBonus { bonus, health } => {
                let mut frames = events::announce(build, ids, &[bonus.attribute]);
                frames.extend(events::health_bonus_snapshot(build, self.entity, clock, *health, bonus.attribute, bonus.amount as f32, ids));
                frames
            }
            Shown::StatusEnded { rule } => self.statuses.remove(rule)
                .map_or_else(Vec::new, |view| view.end(build, self.entity, ids)),
            Shown::SkillStarted { request, skill } => {
                let view = skill.with_instances(self.inventory.instance(), self.inventory.instance());
                let request = StartRequest { actor: self.entity, instance: view.instance, ..request.clone() };
                let mut wanted = vec![request.scripts[0], request.instance];
                wanted.extend(view.resources());
                let mut frames = events::announce(build, ids, &wanted);
                frames.extend(request.message(ids, build));
                frames.extend(view.spawn(self.entity, ids, build));
                self.skills.insert(skill.instance, (view, false));
                frames
            }
            Shown::SkillObject(skill) => match (self.skills.get_mut(&skill.instance), skill.object()) {
                (Some((view, _)), Some(_)) => {
                    let object = view.object().unwrap_or_else(|| self.inventory.instance());
                    view.attach(object, self.entity, ids, build)
                }
                _ => Vec::new(),
            },
            Shown::SkillObjectHealth { instance, health } => self.skills.get(instance).and_then(|(view, _)| view.object())
                .map_or_else(Vec::new, |object| object_state::skill_object_health(build, object, *health, ids)),
            Shown::SkillStopped(skill) => {
                let Some((view, stopped)) = self.skills.get_mut(&skill.instance) else { return Ok(Vec::new()) };
                *stopped = true;
                let frames = view.stop(self.entity, ids, build);
                if view.object().is_none() {
                    self.skills.remove(&skill.instance);
                }
                frames
            }
            Shown::SkillObjectRemoved(skill) => {
                let Some((view, stopped)) = self.skills.get_mut(&skill.instance) else { return Ok(Vec::new()) };
                let frames = view.remove_object(ids, build);
                if *stopped {
                    self.skills.remove(&skill.instance);
                } else {
                    *view = view.without_object();
                }
                frames
            }
            Shown::ShockWire { wire, .. } => self.show_shock_wire(build, shown, wire, ids),
            Shown::ShockWireRemoved { object } => {
                self.pending.retain(|item| !matches!(item, Shown::ShockWire { wire, .. } if wire.object == *object));
                self.shock_wires.remove(object).map_or_else(Vec::new, |view| view.removal(build, self.entity, ids))
            }
        })
    }

    /// This client's copy of the owner's device, brought up to its state without promoting an unlinked view.
    fn updated(&mut self, deployment: &Deployment) -> Option<Deployment> {
        let view = self.deployments.get_mut(&deployment.instance)?;
        let was_linked = view.linked();
        let next = deployment.with_ids(view.instance, view.entity);
        *view = if was_linked { next } else { next.created().unwrap_or(next) };
        Some(*view)
    }

    /// Brings a creation this client still waits for up to the device's state.
    fn update_pending(&mut self, deployment: &Deployment) {
        if !self.deployments.contains_key(&deployment.instance) { return; }
        for shown in &mut self.pending {
            if matches!(shown, Shown::Deployment(pending) if pending.instance == deployment.instance) {
                *shown = Shown::Deployment(*deployment);
            }
        }
    }

    fn show_deployment(&mut self, build: &Build, deployment: &Deployment, ids: &mut IdTable, handles: &mut npc::Handles, clock: i64)
        -> anyhow::Result<Vec<u8>> {
        let mut frames = Vec::new();
        let was_linked = self.deployments.get(&deployment.instance).is_some_and(Deployment::linked);
        let view = match self.deployments.get(&deployment.instance) {
            Some(view) => deployment.with_ids(view.instance, view.entity),
            None => {
                let entity = handles.allocate()?;
                if deployment.incinerator().is_some() { handles.allocate()?; }
                let view = deployment.with_ids(self.inventory.instance(), entity);
                let mut wanted = deployment.npc_resources().to_vec();
                wanted.extend(view.graph_ids());
                frames.extend(events::announce(build, ids, &wanted));
                // A client that missed the creation gets it first; the later phase follows next tick.
                if let Some(created) = view.created().filter(|created| created != &view) {
                    frames.extend(created.entered(self.entity, clock, build, ids));
                    self.deployments.insert(deployment.instance, created);
                    self.pending.push(Shown::Deployment(*deployment));
                    return Ok(frames);
                }
                view
            }
        };
        frames.extend(view.entered(self.entity, clock, build, ids));
        if view.linked() && !was_linked { frames.extend(view.replicated(build, ids)); }
        if let Some(script) = view.remote_script().filter(|_| view.linked() && !was_linked) {
            let instance = self.inventory.instance();
            frames.extend(events::announce(build, ids, &[script, instance]));
            frames.extend(super::skills::start(build, view.entity, script, instance, ids));
            self.device_scripts.insert(deployment.instance, instance);
        }
        // A device that already ran its animation start gets the commands again in a new client, a tick later.
        if view.linked() && !was_linked && deployment.animated() { self.pending.push(Shown::DeploymentAnimated(*deployment)); }
        self.deployments.insert(deployment.instance, view);
        Ok(frames)
    }

    fn remove_deployment(&mut self, build: &Build, deployment: &Deployment, ids: &mut IdTable) -> Vec<u8> {
        self.pending.retain(|shown| !matches!(shown, Shown::Deployment(pending) if pending.instance == deployment.instance));
        // Only the owner's client ends its device graphs by itself; this client's copies run on the server's word.
        let mut frames = self.device_scripts.remove(&deployment.instance)
            .map_or_else(Vec::new, |script| super::skills::stop(build, self.entity, script, ids));
        frames.extend(self.deployments.remove(&deployment.instance).map_or_else(Vec::new, |view| view.remove_remote(build, self.entity, ids)));
        frames
    }

    fn remove_grenade(&mut self, build: &Build, instance: Id, cancelled: bool, ids: &mut IdTable) -> Vec<u8> {
        if cancelled { self.flashes.remove(&instance); }
        let pulse = self.pulses.remove(&instance);
        let mut frames = pulse.map_or_else(Vec::new, |local| super::skills::stop(build, self.entity, local, ids));
        if let Some(grenade) = self.grenades.remove(&instance) {
            if let Some(object) = grenade.object {
                frames.extend(object_state::remove_skill_object(build, object.object, ids));
            }
            if pulse.is_none() && (grenade.stop_on_removal || cancelled) {
                frames.extend(super::skills::stop(build, self.entity, grenade.instance, ids));
            }
        }
        frames
    }

    fn show_field(&mut self, build: &Build, field: &Field, ids: &mut IdTable) -> Vec<u8> {
        if self.fields.contains_key(&field.instance) { return Vec::new(); }
        let instance = self.inventory.instance();
        let mut frames = events::announce(build, ids, &field.resources());
        frames.extend(events::announce(build, ids, &[instance]));
        frames.extend(field.start(self.entity, instance, ids, build));
        frames.extend(field.shield_raised(self.entity, instance, ids, build));
        if field.charge().is_some() { frames.extend(self.ultimate_cue(build, field.equip_script(), ids)); }
        self.fields.insert(field.instance, (instance, field.holds_shield(), None));
        if field.deployed() && let Some(node) = field.activation_wait_node() {
            self.pending.push(Shown::FieldReady { instance: field.instance, node });
        }
        frames
    }

    fn show_flash_shield(&mut self, build: &Build, shield: &super::skills::FlashShield, position: [f32; 3], ids: &mut IdTable) -> Vec<u8> {
        if self.fields.contains_key(&shield.instance) { return Vec::new(); }
        let instance = self.inventory.instance();
        let mut frames = events::announce(build, ids, &shield.resources());
        frames.extend(events::announce(build, ids, &[instance]));
        frames.extend(shield.start_remote(self.entity, instance, position, ids, build));
        frames.extend(shield.shield_raised_for(self.entity, instance, ids, build));
        frames.extend(self.ultimate_cue(build, shield.config.equip_script, ids));
        // The owner's sidearm draw comes from the server, so no relayed equip shows it. A selection
        // alone leaves the drawn soldier holding its old weapon; the appearance rebuild draws it.
        frames.extend(self.inventory.activate_sidearm(build, self.entity, shield.config.sidearm.item, shield.config.sidearm.ammo(), ids));
        frames.extend(events::appearance_snapshot(build, self.entity, ids));
        self.fields.insert(shield.instance, (instance, true, None));
        frames
    }

    fn show_shock_wire(&mut self, build: &Build, shown: &Shown, wire: &super::skills::shock_wire::WireObject, ids: &mut IdTable) -> Vec<u8> {
        if let Some(entry) = self.shock_wires.get_mut(&wire.object) {
            if entry.ready { return Vec::new(); }
            entry.ready = true;
            let mut frames = events::wait_for_source_vec3(
                build, self.entity, entry.object.source, wire.config.wait_node, wire.position, ids,
            );
            frames.extend(entry.object.message(build, ids));
            return frames;
        }
        let deploy = self.inventory.instance();
        let child = super::skills::first_child(deploy);
        let obj_id = self.inventory.instance();
        let remote_object = WorldSkillObject {
            object: obj_id,
            owner: self.entity,
            source: child,
            ..wire.world(self.entity)
        };
        let mut frames = events::announce(build, ids, &[wire.config.deploy_script, wire.config.equip_script, deploy, child, obj_id]);
        frames.extend(super::skills::shock_wire::ShockWireState::deploy_start_message(
            build, self.entity, wire.config.deploy_script, wire.config.equip_script,
            deploy, wire.weapon, 0, wire.position, [0., 0., 1.], [0., 1., 0.], ids,
        ));
        self.shock_wires.insert(wire.object, RemoteShockWire { deploy, object: remote_object, ready: false });
        self.pending.push(shown.clone());
        frames
    }

    /// Renders the uses held back for this tick.
    pub fn render_pending(&mut self, build: &Build, ids: &mut IdTable, handles: &mut npc::Handles, clock: i64)
        -> anyhow::Result<Vec<u8>> {
        let mut frames = Vec::new();
        for shown in std::mem::take(&mut self.pending) {
            frames.extend(self.render(build, &shown, ids, handles, clock)?);
        }
        Ok(frames)
    }

    /// Removes the soldier and its objects from this client.
    pub fn remove(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames: Vec<u8> = self.device_scripts.values().flat_map(|&script| super::skills::stop(build, self.entity, script, ids)).collect();
        frames.extend(self.deployments.values().flat_map(|view| view.remove_remote(build, self.entity, ids)));
        for (view, stopped) in self.skills.values() {
            if !stopped { frames.extend(view.stop(self.entity, ids, build)); }
            frames.extend(view.remove_object(ids, build));
        }
        for &(instance, _, object) in self.fields.values() {
            frames.extend(super::skills::stop(build, self.entity, instance, ids));
            if let Some(object) = object { frames.extend(object_state::remove_skill_object(build, object.object, ids)); }
        }
        frames.extend(self.pulses.values().flat_map(|&instance| super::skills::stop(build, self.entity, instance, ids)));
        frames.extend(self.statuses.values().flat_map(|view| view.end(build, self.entity, ids)));
        for grenade in self.grenades.values() {
            if !self.pulses.values().any(|&instance| instance == grenade.instance) {
                frames.extend(super::skills::stop(build, self.entity, grenade.instance, ids));
            }
            if let Some(object) = grenade.object {
                frames.extend(object_state::remove_skill_object(build, object.object, ids));
            }
        }
        frames.extend(self.shock_wires.values().flat_map(|view| view.removal(build, self.entity, ids)));
        frames.extend(events::remove_entity(build, self.entity, ids));
        frames
    }
}

pub struct RemotePlayer {
    pub entity: Id,
    /// The agent kind at creation base +752.
    pub role: i32,
    pub spawn: Spawn,
    pub health: i32,
    pub team: Option<super::team::Team>,
    /// The newest input sequence before relayed records start, or -1.
    pub input_sequence: i32,
    /// The player's profile UUID; the client files the player under it.
    pub profile: [u8; 16],
    pub name: String,
    /// The menu pose and player card other players see, for example on their death screen.
    pub pose: Id,
    pub card: Id,
    /// The scoreboard's match score (PvPScore); creation replaces the client's value.
    pub score: i32,
    pub levels: npc::Levels,
}

impl RemotePlayer {
    /// Field comments are S3 event offsets.
    pub fn create(&self, build: &Build, delimiter: u16, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        npc::write_base(&mut w, build, self.spawn, self.entity, self.role, Some(&self.name), Some(self.health), self.input_sequence, self.levels);
        w.boolean(false); // +3564
        w.boolean(false); // +3565
        w.int(0); // +3560
        w.boolean(false); // +3566
        w.boolean(false); // +3567
        w.raw(&self.profile); // +3464
        w.byte(2); // +3480 account identity, matching the match roster.
        w.string(&profile_text(&self.profile));
        w.raw(&[0; 16]); // +3544
        if build.codec == Codec::Season3 { w.byte(0xff); } // S3 +872; absent from the S2 tail.
        w.int(super::team::native(self.team)); // +3584
        w.int(build.layout.faction_none); // +3588 (factory default)
        for _ in 0..4 {
            w.id(Id::NULL); // +3592, +3608, +3624, +3640
        }
        w.int(self.score); // +3984
        w.empty(); // +3992: 48-byte records
        w.string(""); // +3684 would replace the base's agent name with a generated text UID (627bf0).
        w.string(""); // +3752
        w.empty(); // +3568
        w.int(1); // +3768 (factory default)
        w.id(self.pose); // +3776
        w.id(self.card); // +3792
        for _ in 0..12 {
            w.id(Id::NULL); // +3808 (8), +3936 (3), +3656
        }
        w.byte(0); // +3672
        w.uint(0); // +3676
        w.uint(0); // +3680
        w.into_message(delimiter)
    }
}

/// Test stand-ins for other players: handles and item instances clear of the local player's and
/// the range's.
const FIRST_BOT: u64 = 0x2_0000;
/// Cleaners Morgan with the assault preset.
const BOT_CHARACTER: Id = Id { low: 0xC520_FEC0_6039_2FD7, high: 0x0005_0A04_DCC4_2BCE };
const BOT_LOADOUT: Id = Id { low: 0xEC55_6D61_5F73_7E28, high: 0x0003_0008_DA78_AECE };

/// The bot stand-ins' character, outfit and loadout.
pub fn bot_appearance() -> anyhow::Result<Appearance> {
    let content = content::get();
    let character = content.character(BOT_CHARACTER).context("bot character")?;
    let faction = content.faction(character.faction).context("bot faction")?;
    Ok(Appearance { faction: character.faction, ability: faction.ability(Id::NULL).context("bot ability")?,
        character: Some(BOT_CHARACTER), outfit: character.default_outfit, loadout: content.loadout(BOT_LOADOUT).context("bot loadout")?.clone(),
        health: 100 })
}

/// A stand-in for another player in one client. Returns its entity and inventory.
pub fn bot(build: &Build, index: u64, role: i32, spawn: Spawn, input_sequence: i32, ids: &mut IdTable, server_clock: u64)
    -> anyhow::Result<(Id, Vec<u8>, Inventory)> {
    let appearance = bot_appearance()?;
    let entity = Id { low: FIRST_BOT + index, ..LOCAL_PLAYER };
    let mut profile = [0xb0; 16];
    profile[15] = index as u8;
    let player = RemotePlayer { entity, role, spawn, health: appearance.health, input_sequence, profile, name: format!("Bot {index}"), team: None,
        pose: Id::NULL, card: Id::NULL, score: 0, levels: npc::Levels::default() };
    let (frames, inventory) = show(build, &player, &appearance, ids, server_clock)?;
    Ok((entity, frames, inventory))
}

/// Another player's soldier for one client: creation, its appearance, health and spawn.
pub fn show(build: &Build, player: &RemotePlayer, appearance: &Appearance, ids: &mut IdTable, server_clock: u64)
    -> anyhow::Result<(Vec<u8>, Inventory)> {
    let delimiter = build.events.create_player.context("player creation is not reconstructed for this build")?;
    let entity = player.entity;
    let mut frames = events::announce(build, ids, &[entity, player.pose, player.card, super::match_roster::LITERAL_NAME]);
    frames.extend(player.create(build, delimiter, ids));
    let mut inventory = Inventory::for_agent(entity);
    frames.extend(dress(build, entity, &mut inventory, None, appearance, ids)?);
    frames.extend(events::health_snapshot(build, entity, server_clock as i64, player.health, ids));
    frames.extend(ExitAfterlife { health: player.health, kind: 1, ..ExitAfterlife::spawn(entity, player.spawn) }.message(build, ids));
    Ok((frames, inventory))
}

/// Equipment, skills, faction, character and outfit of a soldier, in the order the local player
/// receives them. With the `previous` appearance only the changed parts are sent; a new loadout
/// replaces the old items.
pub fn dress(build: &Build, entity: Id, inventory: &mut Inventory, previous: Option<&Appearance>, appearance: &Appearance,
    ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    let faction = content::get().faction(appearance.faction).context("unknown faction")?;
    let mut frames = Vec::new();
    if previous.is_none_or(|previous| (previous.faction, previous.ability) != (appearance.faction, appearance.ability)) {
        frames.extend(inventory.grant_skills(build, entity, appearance.ability, faction.ultimate, ids));
        let update = FactionUpdate { ability: appearance.ability, skills: inventory.skill_items().expect("granted skills"),
            skill_modules: inventory.skill_modules(), ..FactionUpdate::new(FactionUpdate::FACTION, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
    }
    let changed_character = previous.is_none_or(|previous| previous.character != appearance.character);
    let outfit = appearance.outfit.filter(|&outfit| previous.is_none_or(|previous| previous.outfit != Some(outfit)));
    frames.extend(events::announce(build, ids, &[appearance.character, outfit].into_iter().flatten().collect::<Vec<_>>()));
    if changed_character && let Some(character) = appearance.character {
        let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
    }
    if let Some(outfit) = outfit {
        let update = FactionUpdate { outfit, ..FactionUpdate::new(FactionUpdate::OUTFIT, appearance.faction) };
        frames.extend(update.message(build, entity, inventory.sequence(), ids));
    }
    if let Some(outfit) = outfit {
        frames.extend(inventory.grant_outfit(build, entity, outfit, ids));
    }
    let changed_loadout = previous.is_none_or(|previous| previous.loadout != appearance.loadout);
    if changed_loadout {
        frames.extend(inventory.grant(build, entity, &appearance.loadout, ids)?);
    }
    if changed_character {
        // The native rebuild rebinds equipped items; they must exist before it runs.
        frames.extend(events::appearance_snapshot(build, entity, ids));
        if !changed_loadout {
            frames.extend(inventory.draw_weapons(build, entity, ids));
        }
    }
    Ok(frames)
}

/// The 16 bytes of a profile UUID as the client keys players.
pub fn profile_key(profile: &str) -> anyhow::Result<[u8; 16]> {
    let hex = profile.replace('-', "");
    anyhow::ensure!(hex.len() == 32, "a profile ID is a UUID");
    Ok(crate::wire::hex::decode(&hex)?.try_into().expect("16 bytes"))
}

fn profile_text(profile: &[u8; 16]) -> String {
    let hex = crate::wire::hex::encode(profile);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// A sender's ID as a receiver knows it: the sender is their soldier `entity`, the sender's items
/// are the soldier's items and content IDs are the same everywhere. Other server IDs name entities
/// in the sender's client; `other` resolves those the receiver also knows.
pub fn counterpart(id: Id, entity: Id, sender: &Inventory, soldier: &Inventory, other: impl Fn(Id) -> Option<Id>) -> Option<Id> {
    if id == LOCAL_PLAYER {
        Some(entity)
    } else if id.high != LOCAL_PLAYER.high {
        Some(id)
    } else {
        sender.counterpart(soldier, id).or_else(|| other(id))
    }
}

/// A single complete input record that holds a server-driven soldier standing at `spawn` with `health`. A remote
/// soldier takes position and health only from relayed records; with only its creation and ExitAfterlife it lies
/// on the floor. The field layout follows each build's captured first relayed record: after creation seed -1 it has
/// sequence 0 and playback byte 0x81. S2 records carry no field 16; a bool before the position takes its place.
pub fn standing(build: &Build, entity: Id, spawn: Spawn, health: i32, clock: u64, ids: &IdTable) -> anyhow::Result<Vec<u8>> {
    let delimiter = build.events.relayed_input.context("input relay is not reconstructed for this build")?;
    let clock = i64::try_from(clock)?;
    let heading = (spawn.angle.sin().atan2(spawn.angle.cos()) * 32767. / std::f32::consts::PI).round() as i32;
    let mut w = Writer::with_ids(ids);
    match build.codec {
        Codec::Season2 => {
            w.uint(u32::try_from(entity.low).context("server agent handle")?);
            w.byte(1);
            w.byte(0xef);
            w.int(0); // Sequence 0.
            w.uint(0); // Complete: no delta.
            w.int(0);
            for _ in 0..4 { w.int(0); }
            w.raw(&[0, 0]);
            w.int(heading);
            for _ in 0..3 { w.float(0.); }
            w.boolean(false); // The position below is the regular one.
        }
        Codec::Season3 => {
            w.id(entity);
            w.i64(clock);
            w.byte(1);
            w.byte(0xff);
            w.uint(1); // Sequence 0, absolute.
            w.uint(0); // Complete: no delta.
            w.int(0);
            for _ in 0..4 { w.int(0); }
            w.raw(&[0, 0]);
            w.int(heading);
            w.uint(1000);
        }
    }
    for axis in spawn.position { w.float(axis); }
    if build.codec == Codec::Season3 { for _ in 0..3 { w.float(0.); } }
    w.int(health);
    w.byte(0);
    w.byte(0x7f);
    w.byte(0); // No actions.
    w.byte(0x81);
    if build.codec == Codec::Season2 {
        w.i64(clock); // The batch baseline.
        w.boolean(false); // Event 3's optional pair of control bytes is absent.
    }
    Ok(w.into_message(delimiter))
}

/// Another player's input batch, translated for this client, driving their agent.
pub fn relayed_input(build: &Build, entity: Id, relayed: &Played, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    Ok(relayed_frames(build, entity, relayed, ids, false)?.bytes)
}

/// The same with the movement itself, for a receiver that takes `packets`.
pub fn relayed_frames(build: &Build, entity: Id, relayed: &Played, ids: &mut IdTable, packets: bool) -> anyhow::Result<crate::session::Frames> {
    let delimiter = build.events.relayed_input.context("input relay is not reconstructed for this build")?;
    let mut frames = events::announce(build, ids, &relayed.ids());
    let announced = frames.len();
    let mut w = Writer::with_ids(ids);
    match build.codec {
        Codec::Season2 => w.uint(u32::try_from(entity.low).expect("server agent handle")),
        Codec::Season3 => w.id(entity),
    }
    relayed.write(&mut w);
    frames.extend(w.into_message(delimiter));
    let movement = packets.then(|| relayed.movement(ids.index(entity).context("the soldier has no ID index")?, ids)).transpose()?;
    Ok(crate::session::Frames { bytes: frames, announced, movement: movement.map(Box::new), note: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use crate::wire::Message;

    #[test]
    fn c4_detonation_answers_the_observers_explosion_gate_without_stopping_its_graph() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let request = super::super::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let Some(content::Mechanic::ThrownImpact(thrown)) = content::get().ability(content::C4).unwrap().mechanic
            else { panic!("C4") };
        let grenade = Grenade::accepted(&request, thrown, content::C4, request.input_clock, 0);
        let owner = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let source = Id { low: 0x201, ..LOCAL_PLAYER };
        let appearance = Appearance { faction: 5, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(owner, Inventory::for_agent(owner), appearance, 0);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, owner]);
        let mut handles = npc::Handles::default();
        remote.render(build, &Shown::Grenade { grenade, instance: source, server_clock: 5000 }, &mut ids, &mut handles, 5000).unwrap();
        let local = remote.grenades[&source].instance;
        assert_ne!(local, source);
        let trigger = remote.render(build, &Shown::C4Detonated { instance: source, variable: 1, node: 9826 },
            &mut ids, &mut handles, 6000).unwrap();
        let mut expected = super::super::skills::sync_bool(build, owner, local, 1, true, &ids);
        expected.extend(events::wait_for_source(build, owner, local, 9826, &ids));
        assert_eq!(trigger, expected);
        let removed = remote.render(build, &Shown::GrenadeRemoved { instance: source }, &mut ids, &mut handles, 6100).unwrap();
        assert!(!opcodes(&removed).contains(&build.events.skill_stop), "the explosion graph finishes its own VFX");
        assert!(remote.render(build, &Shown::C4Detonated { instance: source, variable: 1, node: 9826 },
            &mut ids, &mut handles, 6200).unwrap().is_empty(), "removed charges cannot be triggered again");
    }

    #[test]
    fn a_standing_record_is_one_complete_record_at_the_spawn() {
        let entity = Id { low: 0x8000_0000, ..LOCAL_PLAYER };
        let spawn = Spawn { position: [1., -3.5, 2.], angle: std::f32::consts::PI };
        for build in [crate::build::season2(), season3()] {
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
            let message = Message::parse(&standing(build, entity, spawn, 100, 5000, &ids).unwrap()).unwrap();
            assert_eq!(Some(message.opcode), build.events.relayed_input);
            let mut r = crate::wire::Reader::new(&message.body);
            let body = match build.codec {
                // S2 relays address the soldier by handle; its batch decoder reads that place as its header.
                Codec::Season2 => &message.body[..],
                Codec::Season3 => {
                    assert_eq!(r.uint().unwrap(), ids.index(entity).unwrap());
                    &message.body[r.position()..]
                }
            };
            let batch = super::super::input::decode(build, body, entity, None).unwrap();
            assert_eq!(batch.positions, [(0, spawn.position)]);
            assert_eq!(batch.records.len(), 1);
            assert_eq!(batch.records[0].sequence, 0);
        }
        // A keyframe after creation seed -1 ends the S3 record; S2 follows it with the batch baseline.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let message = Message::parse(&standing(season3(), entity, spawn, 100, 5000, &ids).unwrap()).unwrap();
        assert_eq!(*message.body.last().unwrap(), 0x81);
    }

    #[test]
    fn character_rebuild_rebinds_the_equipped_loadout_without_a_delayed_regrant() {
        for build in [crate::build::season2(), season3()] {
            let character = content::get().character(BOT_CHARACTER).unwrap();
            let appearance = Appearance { faction: character.faction,
                ability: content::get().faction(character.faction).unwrap().abilities[0], character: Some(BOT_CHARACTER),
                outfit: character.default_outfit, loadout: content::get().loadouts[0].clone(), health: 100 };
            let entity = Id { low: 0x30001, ..LOCAL_PLAYER };
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
            let mut inventory = Inventory::for_agent(entity);
            let frames = dress(build, entity, &mut inventory, None, &appearance, &mut ids).unwrap();
            let init = events::appearance_snapshot(build, entity, &ids);
            assert_eq!(Message::parse(&init).unwrap().body, fixture!("agent-appearance-init-raw"));
            let at = frames.windows(init.len()).position(|bytes| bytes == init).unwrap();
            assert_eq!(opcodes(&frames[..at]).iter().filter(|&&opcode| opcode == build.events.inventory_equip).count(), 6,
                "skills, outfit, gadget and both weapons exist when the native inventory rebind runs");
            assert_eq!(at + init.len(), frames.len());
            let mut remote = Remote::new(entity, inventory, appearance, 0);
            let before = remote.inventory.clone();
            let mut handles = npc::Handles::default();
            assert!(remote.render_pending(build, &mut ids, &mut handles, 100_000).unwrap().is_empty());
            assert_eq!(remote.inventory, before, "no timer replaces the weapon instances or ammunition");
        }
    }

    #[test]
    fn a_senders_ids_name_the_receivers_soldier_and_items() {
        let loadout = &content::get().loadouts[0];
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let (mut own, mut soldier) = (Inventory::default(), Inventory::starting_at(0x5_0000));
        own.grant(season3(), LOCAL_PLAYER, loadout, &mut ids).unwrap();
        soldier.grant(season3(), LOCAL_PLAYER, loadout, &mut ids).unwrap();
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let translate = |id| counterpart(id, entity, &own, &soldier, |_| None);
        assert_eq!(translate(LOCAL_PLAYER), Some(entity));
        assert_eq!(translate(loadout.primary.item_type), Some(loadout.primary.item_type), "content IDs are global");
        assert_eq!(translate(Id { low: 0x100, ..LOCAL_PLAYER }), Some(Id { low: 0x5_0000, ..LOCAL_PLAYER }), "the primary weapon");
        assert_eq!(translate(Id { low: 0x1_0000, ..LOCAL_PLAYER }), None, "the sender's own range target");
    }

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        let mut reader = crate::wire::FrameReader::default();
        reader.push(frames);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect()
    }

    #[test]
    fn an_accepted_biovida_throw_clears_the_observers_requested_draw_with_its_own_item() {
        use crate::{content::items, wire::{FrameReader, Reader}};
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        for build in [crate::build::season2(), season3()] {
            for ability in [items::BIOVIDA_BOOST, items::MAG_BARRIER] {
                let entity = Id { low: 0x30001, ..LOCAL_PLAYER };
                let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
                let mut owner = Inventory::default();
                owner.grant_skills(build, LOCAL_PLAYER, ability, supremo, &mut ids);
                let mut inventory = Inventory::for_agent(entity);
                inventory.grant_skills(build, entity, ability, supremo, &mut ids);
                let frame = Message::parse(&fixture!("season3-biovida-throw-input")).unwrap();
                let mut request = super::super::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
                let captured = request.item;
                request.echo = request.echo.translated(|id| Some(if id == captured { owner.ability().unwrap().0 } else { id })).unwrap();
                request.item = owner.ability().unwrap().0;
                let shown = Shown::Thrown { request, clock: 100 }.translated(|id| counterpart(id, entity, &owner, &inventory, |_| None)).unwrap();
                let Shown::Thrown { request, .. } = &shown else { unreachable!() };
                assert_eq!(request.item, inventory.ability().unwrap().0);
                assert_ne!(request.item, owner.ability().unwrap().0);
                let appearance = Appearance { faction: 1, ability, character: None, outfit: None,
                    loadout: content::get().loadouts[0].clone(), health: 100 };
                let mut remote = Remote::new(entity, inventory, appearance, 0);
                let reply = remote.render(build, &shown, &mut ids, &mut npc::Handles::default(), 100).unwrap();
                let mut reader = FrameReader::default(); reader.push(&reply);
                let frames: Vec<_> = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect();
                assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.throw_confirmation).count(), 1);
                let put_away = frames.iter().find(|frame| frame.opcode == build.events.inventory_equip);
                if ability != items::BIOVIDA_BOOST {
                    assert!(put_away.is_none(), "other throwable mechanics retain their normal presentation");
                    continue;
                }
                let put_away = put_away.expect("QuickDeploy must clear the stale draw before the owner finishes its animation");
                let mut r = Reader::new(&put_away.body);
                assert_eq!(r.uint().unwrap(), ids.index(entity).unwrap());
                if build.codec == Codec::Season2 { assert_eq!(r.i64().unwrap(), 0); }
                assert!(r.uint().unwrap() >= 100_000);
                assert_eq!(r.int().unwrap(), 1); // Inventory equip.
                assert_eq!(r.int().unwrap(), 3); // Put away.
                assert_eq!(r.uint().unwrap(), ids.index(entity).unwrap());
                assert_eq!(r.uint().unwrap(), ids.index(remote.inventory.ability().unwrap().0).unwrap());
                assert_eq!(r.uint().unwrap(), ids.index(ability).unwrap());
                r.bytes(4).unwrap(); r.uint().unwrap(); r.int().unwrap(); r.int().unwrap();
                r.byte().unwrap(); r.byte().unwrap(); r.int().unwrap(); r.boolean().unwrap(); r.boolean().unwrap();
                assert_eq!(r.int().unwrap(), 5, "a stowed skill still belongs to the skill pouch");
                assert_eq!(r.int().unwrap(), 0);
                assert_eq!(r.int().unwrap(), 9, "the native slot-to-mode mapping produces idle 10");
                assert_eq!(r.uint().unwrap(), 1, "retain the granted skill module");
                assert_eq!(&put_away.body[put_away.body.len() - 3..], &[2, 0, 0xff]);
            }
        }
    }

    #[test]
    fn a_late_field_observer_stops_its_own_graph_at_the_owners_deadline() {
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(content::Mechanic::DeployedField(deployed)) = content::get().ability(supremo).unwrap().mechanic else { panic!("Supremo") };
        let instance = Id { low: 7, high: 0x55 };
        let field = Field::accepted(supremo, deployed, instance, [0.; 3], 0);
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 1, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::for_agent(entity), appearance, 0);
        let mut handles = npc::Handles::default();
        let start = remote.render(build, &Shown::Field(field), &mut ids, &mut handles, 9000).unwrap();
        assert!(opcodes(&start).contains(&build.events.skill_start));
        let local = remote.fields[&instance].0;
        assert_ne!(local, instance);
        assert!(remote.render(build, &Shown::Field(field), &mut ids, &mut handles, 9001).unwrap().is_empty());
        let stopped = remote.render(build, &Shown::FieldStopped { instance }, &mut ids, &mut handles, 10_000).unwrap();
        assert_eq!(stopped, super::super::skills::stop(build, entity, local, &ids));
        assert!(remote.fields.is_empty());
        assert!(remote.render(build, &Shown::FieldStopped { instance }, &mut ids, &mut handles, 10_001).unwrap().is_empty());
    }

    #[test]
    fn a_bots_aegis_is_created_and_removed_for_a_human_observer_without_owner_events() {
        let build = season3();
        let timed = content::items::equipped_timed();
        let instance = Id { low: 7, high: 0x55 };
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut owner_inventory = Inventory::for_agent(LOCAL_PLAYER);
        let child = owner_inventory.instance();
        let skill = EquippedSkill::accepted(owner_inventory.instance(), instance, timed, 0, child);
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, instance, child]);
        let mut owner = super::super::abilities::Abilities::new(None);
        owner.equipped = Some(skill);
        owner.show_status(Shown::SkillStarted { request: skill.start_request(LOCAL_PLAYER), skill });
        owner.sync_bot_objects(build, &mut owner_inventory, &mut owner_ids, 0);

        let appearance = Appearance { faction: 8, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::for_agent(entity), appearance, 0);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let mut handles = npc::Handles::default();
        for shown in owner.take_shown() {
            remote.render(build, &shown, &mut ids, &mut handles, 0).unwrap();
        }
        assert!(remote.skills[&instance].0.object().is_some());

        let expired = timed.duration_ms;
        owner.tick(build, &mut owner_inventory, &mut owner_ids, expired, expired);
        owner.sync_bot_objects(build, &mut owner_inventory, &mut owner_ids, 0);
        let frames: Vec<_> = owner.take_shown().iter()
            .flat_map(|shown| remote.render(build, shown, &mut ids, &mut handles, expired as i64).unwrap())
            .collect();
        assert_eq!(opcodes(&frames), [build.events.skill_stop, build.events.object_removal]);
        assert!(remote.skills.is_empty());
    }

    #[test]
    fn an_ultimate_is_shown_under_this_clients_child_graph_and_removed_once() {
        let events = &season3().events;
        let mut handles = npc::Handles::default();
        let timed = content::items::equipped_timed();
        let server_id = |low| Id { low, high: LOCAL_PLAYER.high };
        let instance = Id { low: 7, high: 0x55 };
        let mut skill = EquippedSkill::accepted(server_id(0x10c), instance, timed, 0, server_id(0x120));
        let request = StartRequest { actor: LOCAL_PLAYER, scripts: [timed.equip_script, timed.equip_script, Id::NULL], instance,
            arguments: Vec::new(), flags: 0, reused_instance: false };
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 1, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::for_agent(entity), appearance, 0);
        let started = remote.render(season3(), &Shown::SkillStarted { request, skill }, &mut ids, &mut handles, 0).unwrap();
        assert_eq!(opcodes(&started), [events.id_table, events.skill_start, events.skill_start]);
        // The owner's dome joins this client's persistent state under this client's child graph.
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, server_id(0x120)]);
        skill.attach(Id { low: 9, high: 0x55 }, LOCAL_PLAYER, &mut owner_ids, season3());
        let object = remote.render(season3(), &Shown::SkillObject(skill), &mut ids, &mut handles, 0).unwrap();
        assert_eq!(opcodes(&object), [events.id_table, events.object_state]);
        let view = remote.skills[&skill.instance].0;
        assert_ne!(view.instance, skill.instance);
        assert_ne!(view.child(), skill.child());
        assert_ne!(view.object(), skill.object());
        assert_eq!(opcodes(&remote.render(season3(), &Shown::SkillObject(skill), &mut ids, &mut handles, 0).unwrap()), [events.object_state]);
        assert_eq!(remote.skills[&skill.instance].0.object(), view.object(), "a repeated update keeps the same object");
        let query = ObjectRequest { source: view.child(), node: timed.object.unwrap().spawn_node, type_id: timed.object.unwrap().type_id,
            object: Id { low: 99, high: 0x55 }, bound: false, position: [0.; 3], rotation: [0.; 3] };
        let count = ids.next_index();
        let refreshed = remote.requested_object(season3(), &query, &mut ids).unwrap().unwrap();
        assert_eq!(opcodes(&refreshed), [events.object_state]);
        assert_eq!(ids.next_index(), count, "a remote query cannot adopt a second prediction");
        assert_eq!(opcodes(&remote.render(season3(), &Shown::SkillStopped(skill), &mut ids, &mut handles, 0).unwrap()), [events.skill_stop]);
        assert!(remote.requested_object(season3(), &query, &mut ids).is_err());
        assert_eq!(opcodes(&remote.render(season3(), &Shown::SkillObjectRemoved(skill), &mut ids, &mut handles, 0).unwrap()), [events.object_removal]);
        assert!(remote.skills.is_empty());
        assert!(remote.render(season3(), &Shown::SkillObjectRemoved(skill), &mut ids, &mut handles, 0).unwrap().is_empty(), "removed once");
    }

    #[test]
    fn turret_alert_and_focus_use_the_observers_npc_and_owner_and_stop_after_removal() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let request = super::super::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let item = Id::from_guid("657B1595593EA9AC000034C46FE37752").unwrap();
        let Some(content::Mechanic::DeployedNpc(npc)) = content::get().ability(item).unwrap().mechanic else { panic!("turret") };
        let mut device = Deployment::accepted(&request, npc, item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x8000_0001, ..LOCAL_PLAYER });
        let owner = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let appearance = Appearance { faction: 5, ability: item, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(owner, Inventory::for_agent(owner), appearance, 0);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, owner]);
        let mut handles = npc::Handles::default();
        let weapon_aim = npc::WeaponAim { target: LOCAL_PLAYER, offset: [3., 1., 5.] };
        let aim = Shown::DeploymentAim(device, Some(weapon_aim));
        let enemy = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let source = Shown::DeploymentAim(device, Some(npc::WeaponAim { target: enemy, ..weapon_aim }));
        assert_eq!(source.translated(|id| (id == enemy).then_some(LOCAL_PLAYER)), Some(aim.clone()));
        assert!(source.translated(|_| None).is_none(), "unresolved targets cannot name another entity in the receiver's world");
        assert!(remote.render(build, &aim, &mut ids, &mut handles, 0).unwrap().is_empty());
        let mut own_ids = IdTable::default(); own_ids.add(&[Id::NULL, LOCAL_PLAYER, device.entity, device.instance]);
        own_ids.add(&device.npc_resources());
        device.update(LOCAL_PLAYER, 10_000, 0, build, &own_ids);
        remote.render(build, &Shown::Deployment(device), &mut ids, &mut handles, 0).unwrap();
        remote.render_pending(build, &mut ids, &mut handles, 0).unwrap();
        let view = remote.deployments[&device.instance];
        for point in [None, Some(weapon_aim), None] {
            let bytes = remote.render(build, &Shown::DeploymentAim(device, point), &mut ids, &mut handles, 0).unwrap();
            let mut frames = crate::wire::FrameReader::default(); frames.push(&bytes);
            let alert = Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
            let mut r = crate::wire::Reader::new(&alert.body);
            assert_eq!(alert.opcode, 49);
            assert_eq!(r.uint().unwrap(), ids.index(view.entity).unwrap());
            assert_eq!(r.uint().unwrap(), ids.index(owner).unwrap(), "the observer's local player must not become the controller");
            assert_eq!(r.byte().unwrap(), if point.is_some() { 11 } else { 2 });
            r.finish().unwrap();
            let snapshot = Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!(snapshot.opcode, build.events.health_snapshot);
            let mut r = crate::wire::Reader::new(&snapshot.body);
            assert_eq!(r.uint().unwrap(), ids.index(view.entity).unwrap());
            assert_eq!(r.byte().unwrap(), 2);
            assert_eq!(r.u64().unwrap(), 2);
            assert_eq!(r.finite_vec3().unwrap(), point.map_or([0.; 3], |aim| aim.offset));
            assert_eq!(r.uint().unwrap(), if point.is_some() { ids.index(LOCAL_PLAYER).unwrap() } else { 0 });
            r.finish().unwrap();
        }
        device.damage(250., 11_000);
        remote.render(build, &Shown::DeploymentRemoved(device), &mut ids, &mut handles, 0).unwrap();
        assert!(remote.render(build, &aim, &mut ids, &mut handles, 0).unwrap().is_empty(), "an old aim cannot resurrect a destroyed turret");
    }

    #[test]
    fn an_observers_el_remedio_graphs_stop_with_the_canister() {
        let (build, events) = (season3(), &season3().events);
        let el_remedio = Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap();
        let Some(content::Mechanic::DeployedNpc(npc)) = content::get().ability(el_remedio).unwrap().mechanic else { panic!("a device") };
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = super::super::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let server_id = |low| Id { low, high: LOCAL_PLAYER.high };
        let mut canister = Deployment::accepted(&request, npc, el_remedio, request.input_clock, 0, server_id(0x201), server_id(0x200));
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, canister.instance, canister.entity]);
        owner_ids.add(&canister.npc_resources());
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 7, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::for_agent(entity), appearance, 0);
        let mut handles = npc::Handles::default();
        for _ in 0..2 {
            assert!(!canister.update(LOCAL_PLAYER, u64::MAX / 2, 0, build, &owner_ids).is_empty());
            remote.render(build, &Shown::Deployment(canister), &mut ids, &mut handles, 0).unwrap();
        }
        assert!(canister.linked() && remote.device_scripts.contains_key(&canister.instance), "the mist and ring run here");
        let removed = remote.render(build, &Shown::DeploymentRemoved(canister), &mut ids, &mut handles, 0).unwrap();
        assert_eq!(opcodes(&removed), [events.skill_stop, events.skill_stop, events.remove_entity],
            "the mist script and this client's deploy graph stop, then the NPC goes");
        assert!(remote.device_scripts.is_empty());
    }

    #[test]
    fn a_deployment_is_shown_with_this_clients_ids_and_leaves_with_the_soldier() {
        let events = &season3().events;
        let mut handles = npc::Handles::default();
        let npc = content::items::deployed_npc();
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = super::super::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let server_id = |low| Id { low, high: LOCAL_PLAYER.high };
        let mut barrier = Deployment::accepted(&request, npc, content::items::MAG_BARRIER, request.input_clock, 0, server_id(0x201), server_id(0x200));
        let mut owner_ids = IdTable::default();
        owner_ids.add(&[Id::NULL, LOCAL_PLAYER, barrier.instance, barrier.entity]);
        owner_ids.add(&barrier.npc_resources());
        let entity = Id { low: 0x3_0001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let appearance = Appearance { faction: 1, ability: Id::NULL, character: None, outfit: None,
            loadout: content::get().loadouts[0].clone(), health: 100 };
        let mut remote = Remote::new(entity, Inventory::for_agent(entity), appearance, 0);
        // Creation, then the spawn result in a later step, as the owner receives them.
        assert!(!barrier.update(LOCAL_PLAYER, u64::MAX / 2, 0, season3(), &owner_ids).is_empty());
        let created = remote.render(season3(), &Shown::Deployment(barrier), &mut ids, &mut handles, 0).unwrap();
        assert_eq!(opcodes(&created)[0], events.id_table);
        let view = remote.deployments[&barrier.instance];
        assert!(view.entity != barrier.entity && ids.index(view.entity).is_some(), "this client's own entity");
        assert!(view.entity.low <= u64::from(u32::MAX));
        assert!(view.instance.low > u64::from(u32::MAX));
        assert!(!barrier.update(LOCAL_PLAYER, u64::MAX / 2, 0, season3(), &owner_ids).is_empty());
        let linked = remote.render(season3(), &Shown::Deployment(barrier), &mut ids, &mut handles, 0).unwrap();
        assert_eq!(opcodes(&linked), [events.health_snapshot, events.spawn_result]);
        assert_eq!(opcodes(&remote.remove(season3(), &ids)), [events.remove_entity, events.remove_entity]);
        // A client that starts seeing the soldier while the barrier stands gets its creation, and
        // the spawn result with the next tick.
        let mut late = IdTable::default();
        late.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let mut joined = Remote::new(entity, Inventory::for_agent(entity), remote.appearance.clone(), 0);
        let created = joined.render(season3(), &Shown::Deployment(barrier), &mut late, &mut handles, 0).unwrap();
        assert!(opcodes(&created).contains(&events.create_npc) && !opcodes(&created).contains(&events.spawn_result));
        assert_eq!(opcodes(&joined.render_pending(season3(), &mut late, &mut handles, 0).unwrap()), [events.health_snapshot, events.spawn_result]);
        assert!(joined.render_pending(season3(), &mut late, &mut handles, 0).unwrap().is_empty());
        assert_eq!(opcodes(&remote.render(season3(), &Shown::DeploymentRemoved(barrier), &mut ids, &mut handles, 0).unwrap()), [events.remove_entity]);
        assert!(remote.render(season3(), &Shown::DeploymentRemoved(barrier), &mut ids, &mut handles, 0).unwrap().is_empty(), "removed once");
        joined.render(season3(), &Shown::DeploymentRemoved(barrier), &mut late, &mut handles, 0).unwrap();
        joined.render(season3(), &Shown::Deployment(barrier), &mut late, &mut handles, 0).unwrap();
        barrier.damage(40., 0);
        joined.render(season3(), &Shown::DeploymentHealth(barrier), &mut late, &mut handles, 0).unwrap();
        let view = joined.deployments[&barrier.instance];
        let pending = joined.render_pending(season3(), &mut late, &mut handles, 0).unwrap();
        assert!(pending.starts_with(&events::npc_health_snapshot(season3(), view.entity, 0, 360, &content::items::deployed_npc(), &late)),
            "a late observer initializes the maximum with the health after damage before linking");
        joined.render(season3(), &Shown::DeploymentRemoved(barrier), &mut late, &mut handles, 0).unwrap();
        joined.render(season3(), &Shown::Deployment(barrier), &mut late, &mut handles, 0).unwrap();
        joined.render(season3(), &Shown::DeploymentRemoved(barrier), &mut late, &mut handles, 0).unwrap();
        assert!(joined.render_pending(season3(), &mut late, &mut handles, 0).unwrap().is_empty(), "expiry before linking cannot resurrect the NPC");
    }

    #[test]
    fn player_creation_and_teams_match_both_native_codecs() {
        // Native encoder, decoder and validator: health at creation.
        let mut player = RemotePlayer { entity: Id { low: 0x2_0001, high: 0x1_0000_0000 }, role: 1,
            spawn: Spawn { position: [-760.0, 25.0, 287.0], angle: 0.5 }, health: 100, input_sequence: -1,
            profile: [0xb1; 16], name: "Bot 1".into(), team: None, pose: Id::NULL, card: Id::NULL, score: 0, levels: npc::Levels::default() };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, player.entity, super::super::match_roster::LITERAL_NAME]);
        for (build, none, alpha, bravo) in [
            (crate::build::season2(), fixture!("season2-identified-player-none"), fixture!("season2-identified-player-alpha"), fixture!("season2-identified-player-bravo")),
            (season3(), fixture!("season3-identified-player-none"), fixture!("season3-identified-player-alpha"), fixture!("season3-identified-player-bravo"))] {
            for (team, expected) in [(None, none), (Some(super::super::team::Team::Alpha), alpha), (Some(super::super::team::Team::Bravo), bravo)] {
                player.team = team;
                let event = Message::parse(&player.create(build, build.events.create_player.unwrap(), &ids)).unwrap();
                assert_eq!(event.opcode, build.events.create_player.unwrap());
                assert_eq!(event.body, expected);
            }
        }
    }

    #[test]
    fn player_creation_carries_the_players_levels() {
        let mut player = RemotePlayer { entity: Id { low: 0x2_0001, high: 0x1_0000_0000 }, role: 1,
            spawn: Spawn { position: [-760.0, 25.0, 287.0], angle: 0.5 }, health: 100, input_sequence: -1,
            profile: [0xb1; 16], name: "Bot 1".into(), team: None, pose: Id::NULL, card: Id::NULL, score: 0, levels: npc::Levels::default() };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, player.entity, super::super::match_roster::LITERAL_NAME]);
        for build in [crate::build::season2(), season3()] {
            let mut levels = |levels| {
                player.levels = levels;
                let event = Message::parse(&player.create(build, build.events.create_player.unwrap(), &ids)).unwrap();
                let mut r = crate::wire::Reader::new(&event.body);
                for _ in 0..4 { r.f32().unwrap(); }
                for _ in 0..2 { r.uint().unwrap(); r.string(64).unwrap(); r.int().unwrap(); }
                r.boolean().unwrap();
                (0..build.layout.agent_levels).map(|_| r.int().unwrap()).collect::<Vec<_>>()
            };
            let mut expected = vec![0; build.layout.agent_levels];
            assert_eq!(levels(npc::Levels::default()), expected);
            // The first entry is XP type 8 (the player level), so the prestige level's type 11 is the fourth.
            (expected[0], expected[3]) = (57, 12);
            assert_eq!(levels(npc::Levels { player: 57, prestige: 12 }), expected);
        }
    }

}
